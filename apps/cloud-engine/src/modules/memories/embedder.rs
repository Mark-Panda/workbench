use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;
use tracing::{debug, warn};

use crate::config::AppConfig;
use crate::infra::crypto::SecretCipher;
use crate::infra::db::{run_in_tenant_tx, TenantScope};
use crate::modules::memories::domain::{
    lexical_fallback_embedding, normalize_module, project_to_halfvec_1536, redact_memory_secrets,
    sanitize_tags, MemoryType, LEXICAL_FALLBACK_SPACE_ID,
};
use crate::modules::models::domain::RouteEntry;

#[derive(Debug, Clone, Serialize)]
pub struct ActiveEmbeddingStatusDto {
    pub live_enabled: bool,
    pub model_name: String,
    pub embedding_space_id: String,
    pub original_dimensions: i32,
    pub stored_dimensions: i32,
    pub provider_name: Option<String>,
}

#[derive(Debug, Clone)]
pub struct EmbeddingOutput {
    pub vector_1536: Vec<f32>,
    pub model_name: String,
    pub embedding_space_id: String,
    pub original_dimensions: i32,
    pub provider_kind: String, // "live_model" | "lexical_fallback"
}

#[derive(Debug, Clone)]
struct ResolvedUpstreamModel {
    base_url: String,
    api_key: Option<String>,
    upstream_model_id: String,
    embedding_space_id: String,
    embedding_dimensions: i32,
    provider_name: String,
}

#[derive(Debug, Clone)]
pub struct ExtractedMemoryCandidate {
    pub title: String,
    pub memory_type: MemoryType,
    pub module: String,
    pub content: String,
    pub importance_score: f32,
    pub tags: Vec<String>,
}

/// 长期记忆云端向量化与异步提炼执行器：
/// - 优先从租户 `llm_routing`（`embedding` / `summary` / `chat`）及 `llm_models` 解析已验证模型与加密凭据；
/// - 凭据仅在内存中解密调用上游接口，绝不输出到日志或数据库；
/// - 若当前租户未配置 Embedding 模型或上游暂不可达，退化为独立隔离空间的确定性特征向量（绝不与真实模型空间混算）。
#[derive(Clone)]
pub struct MemoryEmbedder {
    pool: PgPool,
    config: AppConfig,
    cipher: SecretCipher,
    http: reqwest::Client,
}

impl MemoryEmbedder {
    pub fn new(pool: PgPool, config: AppConfig) -> Self {
        let cipher = SecretCipher::from_master_material(&config.jwt_secret);
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(30))
            .build()
            .expect("build memory embedder http client");
        Self {
            pool,
            config,
            cipher,
            http,
        }
    }

    pub async fn active_embedding_status(&self, tenant_id: &str) -> ActiveEmbeddingStatusDto {
        match self.resolve_tenant_embedding_model(tenant_id).await {
            Some(m) => ActiveEmbeddingStatusDto {
                live_enabled: true,
                model_name: m.upstream_model_id,
                embedding_space_id: m.embedding_space_id,
                original_dimensions: m.embedding_dimensions,
                stored_dimensions: 1536,
                provider_name: Some(m.provider_name),
            },
            None => ActiveEmbeddingStatusDto {
                live_enabled: false,
                model_name: "lexical-hash-fallback".to_string(),
                embedding_space_id: LEXICAL_FALLBACK_SPACE_ID.to_string(),
                original_dimensions: 1536,
                stored_dimensions: 1536,
                provider_name: None,
            },
        }
    }

    pub async fn embed_text(&self, tenant_id: &str, text: &str) -> EmbeddingOutput {
        if let Some(model) = self.resolve_tenant_embedding_model(tenant_id).await {
            let base = model.base_url.trim_end_matches('/');
            let url = if base.ends_with("/v1") {
                format!("{base}/embeddings")
            } else {
                format!("{base}/v1/embeddings")
            };
            let clipped: String = text.chars().take(4000).collect();
            let mut req = self.http.post(&url).json(&json!({
                "model": model.upstream_model_id,
                "input": clipped
            }));
            if let Some(ref key) = model.api_key {
                if !key.is_empty() {
                    req = req.bearer_auth(key);
                }
            }
            match req.send().await {
                Ok(resp) if resp.status().is_success() => {
                    if let Ok(parsed) = resp.json::<EmbeddingApiResponse>().await {
                        if let Some(first) = parsed.data.into_iter().next() {
                            if !first.embedding.is_empty() {
                                let orig_dims = first.embedding.len() as i32;
                                let projected = project_to_halfvec_1536(&first.embedding);
                                debug!(
                                    model = %model.upstream_model_id,
                                    space = %model.embedding_space_id,
                                    orig_dims,
                                    "computed live cloud embedding for long-term memory"
                                );
                                return EmbeddingOutput {
                                    vector_1536: projected,
                                    model_name: model.upstream_model_id,
                                    embedding_space_id: model.embedding_space_id,
                                    original_dimensions: orig_dims,
                                    provider_kind: "live_model".to_string(),
                                };
                            }
                        }
                    }
                }
                Ok(resp) => {
                    warn!(
                        http_status = resp.status().as_u16(),
                        model = %model.upstream_model_id,
                        "upstream embedding endpoint returned non-2xx; falling back to lexical hash space"
                    );
                }
                Err(err) => {
                    warn!(
                        error = %err,
                        model = %model.upstream_model_id,
                        "upstream embedding request failed; falling back to lexical hash space"
                    );
                }
            }
        }

        EmbeddingOutput {
            vector_1536: lexical_fallback_embedding(text),
            model_name: "lexical-hash-fallback".to_string(),
            embedding_space_id: LEXICAL_FALLBACK_SPACE_ID.to_string(),
            original_dimensions: 1536,
            provider_kind: "lexical_fallback".to_string(),
        }
    }

    /// 运行结束后异步提炼 1~3 条高价值、可复用的原子长期记忆（严格过滤一次性噪音与敏感凭据）。
    pub async fn extract_memories_from_transcript(
        &self,
        tenant_id: &str,
        module: &str,
        run_summary: &str,
    ) -> Vec<ExtractedMemoryCandidate> {
        let clean_module = normalize_module(Some(module));
        let (safe_transcript, _) = redact_memory_secrets(run_summary);
        let clipped: String = safe_transcript.chars().take(6000).collect();

        if let Some((completions_url, api_key, model_id)) =
            self.resolve_tenant_summary_llm(tenant_id).await
        {
            let system_prompt = concat!(
                "你是 AI Workbench 云端长期记忆提炼器（Memory Extractor）。\n",
                "请从 <run_transcript> 中提炼 1 到 3 条高价值、可跨会话复用的原子工程/测试/排障经验，过滤一次性临时状态、时间戳、单次 ID 与无意义日志。\n",
                "严禁输出任何密钥、Token、密码、手机号或真实用户隐私。\n",
                "请仅输出合法 JSON 对象：\n",
                "{\n",
                "  \"memories\": [\n",
                "    {\n",
                "      \"title\": \"简明中文标题（10~32字）\",\n",
                "      \"memory_type\": \"episodic 或 semantic 或 procedural\",\n",
                "      \"content\": \"可复用的具体规范、根因或操作技巧（40~220字）\",\n",
                "      \"importance_score\": 0.75,\n",
                "      \"tags\": [\"标签1\", \"标签2\"]\n",
                "    }\n",
                "  ]\n",
                "}\n",
                "其中 episodic=排障根因与测试教训，semantic=业务规则与系统结构，procedural=设备与工具操作技巧。"
            );
            let mut req = self.http.post(&completions_url).json(&json!({
                "model": model_id,
                "temperature": 0.1,
                "max_tokens": 1200,
                "messages": [
                    { "role": "system", "content": system_prompt },
                    { "role": "user", "content": format!("<run_transcript>\n{clipped}\n</run_transcript>") }
                ]
            }));
            if let Some(ref k) = api_key {
                if !k.is_empty() {
                    req = req.bearer_auth(k);
                }
            }
            if let Ok(resp) = req.send().await {
                if resp.status().is_success() {
                    if let Ok(env) = resp.json::<ChatExtractResponse>().await {
                        if let Some(raw) = env
                            .choices
                            .first()
                            .and_then(|c| c.message.content.as_deref())
                        {
                            let parsed = parse_extracted_memories(raw, &clean_module);
                            if !parsed.is_empty() {
                                return parsed;
                            }
                        }
                    }
                }
            }
        }

        // 确定性兜底提炼（当外部模型不可用或处于离线单测模式时仍保证闭环可验证）
        let fallback_line = clipped
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(4)
            .collect::<Vec<_>>()
            .join("；");
        if fallback_line.is_empty() {
            return Vec::new();
        }
        vec![ExtractedMemoryCandidate {
            title: fallback_line.chars().take(36).collect(),
            memory_type: MemoryType::Episodic,
            module: clean_module,
            content: fallback_line.chars().take(260).collect(),
            importance_score: 0.65,
            tags: vec!["自动提炼".to_string()],
        }]
    }

    async fn resolve_tenant_embedding_model(&self, tenant_id: &str) -> Option<ResolvedUpstreamModel> {
        let scope = TenantScope::tenant_only(tenant_id.to_string());
        let tid = tenant_id.to_string();
        #[derive(sqlx::FromRow)]
        struct ModelRow {
            id: String,
            upstream_model_id: String,
            embedding_dimensions: Option<i32>,
            embedding_space_id: Option<String>,
            base_url: String,
            api_key_encrypted: Option<String>,
            provider_name: String,
        }

        let resolved: Option<(Option<String>, Vec<ModelRow>)> =
            run_in_tenant_tx(&self.pool, &scope, move |tx| {
                Box::pin(async move {
                    let route_val: Option<(Value,)> = sqlx::query_as(
                        "SELECT routes FROM llm_routing WHERE tenant_id = $1",
                    )
                    .bind(&tid)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let primary_id = route_val
                        .and_then(|(v,)| serde_json::from_value::<Vec<RouteEntry>>(v).ok())
                        .and_then(|entries| {
                            entries
                                .into_iter()
                                .find(|e| e.profile == "embedding")
                                .and_then(|e| e.primary_model_id)
                        });

                    let rows: Vec<ModelRow> = sqlx::query_as(
                        "SELECT m.id, m.upstream_model_id, m.embedding_dimensions, m.embedding_space_id,
                                p.base_url, p.api_key_encrypted, p.name AS provider_name
                         FROM llm_models m
                         JOIN llm_provider_configs p
                           ON p.tenant_id = m.tenant_id AND p.id = m.provider_id
                         WHERE m.tenant_id = $1
                           AND m.enabled = TRUE
                           AND p.enabled = TRUE
                           AND p.revoked_at IS NULL
                           AND m.capabilities @> '[\"embedding\"]'::jsonb
                         ORDER BY (m.verified_version = m.config_version) DESC, m.updated_at DESC",
                    )
                    .bind(&tid)
                    .fetch_all(&mut **tx)
                    .await?;
                    Ok((primary_id, rows))
                })
            })
            .await
            .ok();

        let (primary_id, rows) = resolved?;
        let chosen = primary_id
            .as_deref()
            .and_then(|pid| rows.iter().find(|r| r.id == pid))
            .or_else(|| rows.first())?;
        let api_key = chosen
            .api_key_encrypted
            .as_deref()
            .and_then(|enc| self.cipher.decrypt(enc).ok());

        Some(ResolvedUpstreamModel {
            base_url: chosen.base_url.clone(),
            api_key,
            upstream_model_id: chosen.upstream_model_id.clone(),
            embedding_space_id: chosen
                .embedding_space_id
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "default_v1".to_string()),
            embedding_dimensions: chosen.embedding_dimensions.unwrap_or(1536),
            provider_name: chosen.provider_name.clone(),
        })
    }

    async fn resolve_tenant_summary_llm(
        &self,
        tenant_id: &str,
    ) -> Option<(String, Option<String>, String)> {
        let scope = TenantScope::tenant_only(tenant_id.to_string());
        let tid = tenant_id.to_string();
        #[derive(sqlx::FromRow)]
        struct ChatModelRow {
            id: String,
            upstream_model_id: String,
            base_url: String,
            api_key_encrypted: Option<String>,
        }
        let db_res: Option<(Option<String>, Option<String>, Vec<ChatModelRow>)> =
            run_in_tenant_tx(&self.pool, &scope, move |tx| {
                Box::pin(async move {
                    let route_val: Option<(Value,)> = sqlx::query_as(
                        "SELECT routes FROM llm_routing WHERE tenant_id = $1",
                    )
                    .bind(&tid)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let routes = route_val
                        .and_then(|(v,)| serde_json::from_value::<Vec<RouteEntry>>(v).ok())
                        .unwrap_or_default();
                    let summary_id = routes
                        .iter()
                        .find(|e| e.profile == "summary")
                        .and_then(|e| e.primary_model_id.clone());
                    let chat_id = routes
                        .iter()
                        .find(|e| e.profile == "chat")
                        .and_then(|e| e.primary_model_id.clone());
                    let rows: Vec<ChatModelRow> = sqlx::query_as(
                        "SELECT m.id, m.upstream_model_id, p.base_url, p.api_key_encrypted
                         FROM llm_models m
                         JOIN llm_provider_configs p
                           ON p.tenant_id = m.tenant_id AND p.id = m.provider_id
                         WHERE m.tenant_id = $1
                           AND m.enabled = TRUE
                           AND p.enabled = TRUE
                           AND p.revoked_at IS NULL
                           AND m.capabilities @> '[\"chat\"]'::jsonb
                         ORDER BY (m.verified_version = m.config_version) DESC, m.updated_at DESC",
                    )
                    .bind(&tid)
                    .fetch_all(&mut **tx)
                    .await?;
                    Ok((summary_id, chat_id, rows))
                })
            })
            .await
            .ok();

        if let Some((summary_id, chat_id, rows)) = db_res {
            let chosen = summary_id
                .as_deref()
                .and_then(|id| rows.iter().find(|r| r.id == id))
                .or_else(|| {
                    chat_id
                        .as_deref()
                        .and_then(|id| rows.iter().find(|r| r.id == id))
                })
                .or_else(|| rows.first());
            if let Some(m) = chosen {
                let base = m.base_url.trim_end_matches('/');
                let url = if base.ends_with("/v1") {
                    format!("{base}/chat/completions")
                } else {
                    format!("{base}/v1/chat/completions")
                };
                let key = m
                    .api_key_encrypted
                    .as_deref()
                    .and_then(|enc| self.cipher.decrypt(enc).ok());
                return Some((url, key, m.upstream_model_id.clone()));
            }
        }

        if let Ok(Some(live)) = self.config.resolve_llm_live() {
            let base = live.base_url.trim_end_matches('/');
            let url = if base.ends_with("/v1") {
                format!("{base}/chat/completions")
            } else {
                format!("{base}/v1/chat/completions")
            };
            return Some((url, Some(live.api_key), live.model));
        }
        None
    }
}

fn parse_extracted_memories(raw: &str, module: &str) -> Vec<ExtractedMemoryCandidate> {
    let trimmed = raw.trim();
    let json_slice = match (trimmed.find('{'), trimmed.rfind('}')) {
        (Some(s), Some(e)) if e > s => &trimmed[s..=e],
        _ => return Vec::new(),
    };
    let Ok(val) = serde_json::from_str::<Value>(json_slice) else {
        return Vec::new();
    };
    let Some(arr) = val.get("memories").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr.iter().take(3) {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let raw_content = obj
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if raw_content.len() < 8 {
            continue;
        }
        let (safe_content, _) = redact_memory_secrets(raw_content);
        let raw_title = obj
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let (safe_title, _) = redact_memory_secrets(raw_title);
        let mtype = obj
            .get("memory_type")
            .and_then(Value::as_str)
            .and_then(MemoryType::parse)
            .unwrap_or(MemoryType::Episodic);
        let importance = obj
            .get("importance_score")
            .and_then(Value::as_f64)
            .map(|v| (v as f32).clamp(0.1, 1.0))
            .unwrap_or(0.7);
        let raw_tags: Vec<String> = obj
            .get("tags")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        out.push(ExtractedMemoryCandidate {
            title: if safe_title.is_empty() {
                safe_content.chars().take(36).collect()
            } else {
                safe_title.chars().take(120).collect()
            },
            memory_type: mtype,
            module: module.to_string(),
            content: safe_content.chars().take(1000).collect(),
            importance_score: importance,
            tags: sanitize_tags(&raw_tags),
        });
    }
    out
}

#[derive(Debug, Deserialize)]
struct EmbeddingApiResponse {
    #[serde(default)]
    data: Vec<EmbeddingApiItem>,
}

#[derive(Debug, Deserialize)]
struct EmbeddingApiItem {
    #[serde(default)]
    embedding: Vec<f32>,
}

#[derive(Debug, Deserialize)]
struct ChatExtractResponse {
    #[serde(default)]
    choices: Vec<ChatExtractChoice>,
}

#[derive(Debug, Deserialize)]
struct ChatExtractChoice {
    message: ChatExtractMessage,
}

#[derive(Debug, Deserialize)]
struct ChatExtractMessage {
    content: Option<String>,
}
