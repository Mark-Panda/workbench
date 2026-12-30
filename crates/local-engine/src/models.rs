use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tracing::warn;

use crate::adk_runtime::{
    build_adk_llm_for_provider, probe_model_with_adk, run_model_benchmark_with_adk,
    ModelBenchmarkResultDto,
};
use crate::crypto::SecretCipher;
use crate::error::{EngineError, EngineResult};

pub const VALID_PROVIDERS: &[&str] = &[
    "openai_compatible",
    "deepseek",
    "anthropic",
    "gemini",
    "ollama",
    "openrouter",
    "typesafe_jev",
];

pub const VALID_CAPABILITIES: &[&str] = &[
    "chat",
    "vision",
    "realtime",
    "code",
    "embedding",
    "decision",
];

/// 判断模型配置是否具备 System 1 决策能力（如 TypeSafe Jev 系列或显式勾选 `decision` 标签）。
pub fn is_decision_model_spec(provider: &str, model_name: &str, capabilities: &[String]) -> bool {
    provider.eq_ignore_ascii_case("typesafe_jev")
        || model_name.trim().to_ascii_lowercase().starts_with("jev")
        || capabilities
            .iter()
            .any(|c| c.eq_ignore_ascii_case("decision"))
}

/// 判断模型是否为纯决策模型（不能用于 System 2 生成式 `/v1/chat/completions` 调用）。
pub fn is_pure_decision_model_spec(
    provider: &str,
    model_name: &str,
    capabilities: &[String],
) -> bool {
    provider.eq_ignore_ascii_case("typesafe_jev")
        || model_name.trim().to_ascii_lowercase().starts_with("jev")
        || (capabilities
            .iter()
            .any(|c| c.eq_ignore_ascii_case("decision"))
            && !capabilities.iter().any(|c| c.eq_ignore_ascii_case("chat")))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmModelDto {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub base_url: String,
    pub model_name: String,
    pub api_key_present: bool,
    pub supports_vision: bool,
    pub capabilities: Vec<String>,
    pub embedding_dimensions: Option<i32>,
    pub embedding_space_key: Option<String>,
    pub is_default: bool,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertLlmModelRequest {
    pub name: String,
    pub provider: String,
    pub base_url: String,
    pub model_name: String,
    /// 只写不读，更新时留空表示保留原密钥
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub supports_vision: bool,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub embedding_dimensions: Option<i32>,
    #[serde(default)]
    pub embedding_space_key: Option<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DiscoverRemoteModelsRequest {
    pub provider: String,
    pub base_url: String,
    #[serde(default)]
    pub api_key: Option<String>,
    /// 若编辑已有模型且未重新输入密钥，可传已保存模型的 id 复用其加密密钥
    #[serde(default)]
    pub saved_model_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredModelItemDto {
    pub upstream_model_id: String,
    pub display_name: String,
    pub owned_by: Option<String>,
    pub supported_endpoint_types: Vec<String>,
    pub capabilities: Vec<String>,
    pub capability_reason: String,
    pub embedding_dimensions: Option<i32>,
    pub embedding_space_key: Option<String>,
    pub already_added: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverRemoteModelsResultDto {
    pub provider: String,
    pub base_url: String,
    pub fetched_count: usize,
    pub latency_ms: u64,
    pub items: Vec<DiscoveredModelItemDto>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelProbeResultDto {
    pub ok: bool,
    pub latency_ms: u64,
    pub response_model: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct ResolvedLlmConfig {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub base_url: String,
    pub model_name: String,
    pub api_key: Option<String>,
    pub supports_vision: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone)]
pub struct LlmTurnResponse {
    pub content: String,
    pub tool_calls: Vec<LlmToolCall>,
    pub response_model: Option<String>,
}

#[derive(sqlx::FromRow)]
struct ModelRow {
    id: String,
    name: String,
    provider: String,
    base_url: String,
    model_name: String,
    api_key_enc: Option<String>,
    supports_vision: i64,
    capabilities: String,
    embedding_dimensions: Option<i64>,
    embedding_space_key: Option<String>,
    is_default: i64,
    enabled: i64,
    created_at: String,
    updated_at: String,
}

impl ModelRow {
    fn clone_meta_only(&self) -> Self {
        Self {
            id: self.id.clone(),
            name: self.name.clone(),
            provider: self.provider.clone(),
            base_url: self.base_url.clone(),
            model_name: self.model_name.clone(),
            api_key_enc: None,
            supports_vision: self.supports_vision,
            capabilities: self.capabilities.clone(),
            embedding_dimensions: self.embedding_dimensions,
            embedding_space_key: self.embedding_space_key.clone(),
            is_default: self.is_default,
            enabled: self.enabled,
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
        }
    }
}

impl From<ModelRow> for LlmModelDto {
    fn from(r: ModelRow) -> Self {
        let mut caps: Vec<String> = serde_json::from_str(&r.capabilities).unwrap_or_default();
        if caps.is_empty() {
            caps.push("chat".to_string());
        }
        if r.supports_vision != 0 && !caps.iter().any(|c| c == "vision") {
            caps.push("vision".to_string());
        }
        Self {
            id: r.id,
            name: r.name,
            provider: r.provider,
            base_url: r.base_url,
            model_name: r.model_name,
            api_key_present: r
                .api_key_enc
                .as_deref()
                .map(|s| !s.is_empty())
                .unwrap_or(false),
            supports_vision: r.supports_vision != 0 || caps.iter().any(|c| c == "vision"),
            capabilities: caps,
            embedding_dimensions: r.embedding_dimensions.map(|v| v as i32),
            embedding_space_key: r.embedding_space_key,
            is_default: r.is_default != 0,
            enabled: r.enabled != 0,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

#[derive(Clone)]
pub struct ModelService {
    pool: SqlitePool,
    cipher: SecretCipher,
    http: reqwest::Client,
}

impl ModelService {
    pub fn new(pool: SqlitePool, cipher: SecretCipher) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(12))
            .timeout(Duration::from_secs(120))
            .build()
            .expect("build local llm http client");
        Self { pool, cipher, http }
    }

    pub async fn list_models(&self) -> EngineResult<Vec<LlmModelDto>> {
        let rows: Vec<ModelRow> = sqlx::query_as(
            "SELECT id, name, provider, base_url, model_name, api_key_enc, supports_vision,
                    capabilities, embedding_dimensions, embedding_space_key,
                    is_default, enabled, created_at, updated_at
             FROM llm_models
             ORDER BY is_default DESC, updated_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn create_model(&self, req: UpsertLlmModelRequest) -> EngineResult<LlmModelDto> {
        validate_model_req(&req)?;
        let now = Utc::now().to_rfc3339();
        let id = format!("mdl_{}", ulid::Ulid::generate());
        let api_key_enc = req
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|k| self.cipher.encrypt(k))
            .transpose()
            .map_err(|e| EngineError::Internal(e.to_string()))?;

        let (caps, supports_vision) = normalize_capabilities(&req.capabilities, req.supports_vision, &req.model_name);
        let caps_json = json!(caps).to_string();

        let existing_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM llm_models")
            .fetch_one(&self.pool)
            .await?;
        let is_default = req.is_default || existing_count == 0;

        let mut tx = self.pool.begin().await?;
        if is_default {
            sqlx::query("UPDATE llm_models SET is_default = 0")
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(
            "INSERT INTO llm_models
             (id, name, provider, base_url, model_name, api_key_enc, supports_vision,
              capabilities, embedding_dimensions, embedding_space_key,
              is_default, enabled, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(req.name.trim())
        .bind(req.provider.trim())
        .bind(req.base_url.trim().trim_end_matches('/'))
        .bind(req.model_name.trim())
        .bind(&api_key_enc)
        .bind(if supports_vision { 1 } else { 0 })
        .bind(&caps_json)
        .bind(req.embedding_dimensions.map(i64::from))
        .bind(req.embedding_space_key.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .bind(if is_default { 1 } else { 0 })
        .bind(if req.enabled { 1 } else { 0 })
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .map_err(map_unique_model_err)?;
        tx.commit().await?;

        self.get_model(&id).await
    }

    pub async fn update_model(
        &self,
        id: &str,
        req: UpsertLlmModelRequest,
    ) -> EngineResult<LlmModelDto> {
        validate_model_req(&req)?;
        let current: Option<ModelRow> = sqlx::query_as(
            "SELECT id, name, provider, base_url, model_name, api_key_enc, supports_vision,
                    capabilities, embedding_dimensions, embedding_space_key,
                    is_default, enabled, created_at, updated_at
             FROM llm_models WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(existing) = current else {
            return Err(EngineError::NotFound("未找到指定的模型配置".to_string()));
        };

        let next_key_enc = match req.api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(new_key) => Some(
                self.cipher
                    .encrypt(new_key)
                    .map_err(|e| EngineError::Internal(e.to_string()))?,
            ),
            None => existing.api_key_enc,
        };
        let (caps, supports_vision) = normalize_capabilities(&req.capabilities, req.supports_vision, &req.model_name);
        let caps_json = json!(caps).to_string();
        let now = Utc::now().to_rfc3339();

        let mut tx = self.pool.begin().await?;
        if req.is_default {
            sqlx::query("UPDATE llm_models SET is_default = 0")
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(
            "UPDATE llm_models
             SET name = ?, provider = ?, base_url = ?, model_name = ?, api_key_enc = ?,
                 supports_vision = ?, capabilities = ?, embedding_dimensions = ?, embedding_space_key = ?,
                 is_default = ?, enabled = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(req.name.trim())
        .bind(req.provider.trim())
        .bind(req.base_url.trim().trim_end_matches('/'))
        .bind(req.model_name.trim())
        .bind(&next_key_enc)
        .bind(if supports_vision { 1 } else { 0 })
        .bind(&caps_json)
        .bind(req.embedding_dimensions.map(i64::from))
        .bind(req.embedding_space_key.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .bind(if req.is_default { 1 } else { 0 })
        .bind(if req.enabled { 1 } else { 0 })
        .bind(&now)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(map_unique_model_err)?;
        tx.commit().await?;

        self.get_model(id).await
    }

    pub async fn set_default_model(&self, id: &str) -> EngineResult<LlmModelDto> {
        let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM llm_models WHERE id = ?")
            .bind(id)
            .fetch_one(&self.pool)
            .await?;
        if exists == 0 {
            return Err(EngineError::NotFound("未找到指定的模型配置".to_string()));
        }
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin().await?;
        sqlx::query("UPDATE llm_models SET is_default = 0")
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE llm_models SET is_default = 1, enabled = 1, updated_at = ? WHERE id = ?")
            .bind(&now)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.get_model(id).await
    }

    pub async fn delete_model(&self, id: &str) -> EngineResult<()> {
        let res = sqlx::query("DELETE FROM llm_models WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(EngineError::NotFound("未找到指定的模型配置".to_string()));
        }
        Ok(())
    }

    pub async fn get_model(&self, id: &str) -> EngineResult<LlmModelDto> {
        let row: Option<ModelRow> = sqlx::query_as(
            "SELECT id, name, provider, base_url, model_name, api_key_enc, supports_vision,
                    capabilities, embedding_dimensions, embedding_space_key,
                    is_default, enabled, created_at, updated_at
             FROM llm_models WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(Into::into)
            .ok_or_else(|| EngineError::NotFound("未找到指定的模型配置".to_string()))
    }

    pub async fn resolve_model(&self, preferred_model_id: Option<&str>) -> EngineResult<Option<ResolvedLlmConfig>> {
        let mut chosen: Option<ModelRow> = None;
        if let Some(mid) = preferred_model_id.filter(|s| !s.trim().is_empty()) {
            let candidate: Option<ModelRow> = sqlx::query_as(
                "SELECT id, name, provider, base_url, model_name, api_key_enc, supports_vision,
                        capabilities, embedding_dimensions, embedding_space_key,
                        is_default, enabled, created_at, updated_at
                 FROM llm_models WHERE id = ? AND enabled = 1",
            )
            .bind(mid)
            .fetch_optional(&self.pool)
            .await?;
            if let Some(r) = candidate {
                let dto = LlmModelDto::from(r.clone_meta_only());
                if !is_pure_decision_model_spec(&dto.provider, &dto.model_name, &dto.capabilities) {
                    chosen = Some(r);
                }
            }
        }

        let row = match chosen {
            Some(r) => Some(r),
            None => {
                let enabled_rows: Vec<ModelRow> = sqlx::query_as(
                    "SELECT id, name, provider, base_url, model_name, api_key_enc, supports_vision,
                            capabilities, embedding_dimensions, embedding_space_key,
                            is_default, enabled, created_at, updated_at
                     FROM llm_models WHERE enabled = 1
                     ORDER BY is_default DESC, updated_at DESC",
                )
                .fetch_all(&self.pool)
                .await?;
                enabled_rows.into_iter().find(|r| {
                    let caps: Vec<String> = serde_json::from_str(&r.capabilities).unwrap_or_default();
                    !is_pure_decision_model_spec(&r.provider, &r.model_name, &caps)
                })
            }
        };

        let Some(r) = row else {
            return Ok(None);
        };
        let api_key = r
            .api_key_enc
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|enc| self.cipher.decrypt(enc))
            .transpose()
            .map_err(|_| EngineError::Internal("无法解密模型 API Key，请重新保存凭据".to_string()))?;

        let dto = LlmModelDto::from(r);
        Ok(Some(ResolvedLlmConfig {
            id: dto.id,
            name: dto.name,
            provider: dto.provider,
            base_url: dto.base_url,
            model_name: dto.model_name,
            api_key,
            supports_vision: dto.supports_vision,
        }))
    }

    /// 解析当前已启用的 System 1 决策模型（支持 `decision` 能力标签、`typesafe_jev` 供应商或 `jev-*` 模型名）。
    pub async fn resolve_decision_model(&self) -> EngineResult<Option<ResolvedLlmConfig>> {
        let enabled_rows: Vec<ModelRow> = sqlx::query_as(
            "SELECT id, name, provider, base_url, model_name, api_key_enc, supports_vision,
                    capabilities, embedding_dimensions, embedding_space_key,
                    is_default, enabled, created_at, updated_at
             FROM llm_models WHERE enabled = 1
             ORDER BY is_default DESC, updated_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        let Some(r) = enabled_rows.into_iter().find(|r| {
            let caps: Vec<String> = serde_json::from_str(&r.capabilities).unwrap_or_default();
            is_decision_model_spec(&r.provider, &r.model_name, &caps)
        }) else {
            return Ok(None);
        };
        let api_key = r
            .api_key_enc
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|enc| self.cipher.decrypt(enc))
            .transpose()
            .map_err(|_| EngineError::Internal("无法解密决策模型 API Key，请重新保存凭据".to_string()))?;

        let dto = LlmModelDto::from(r);
        Ok(Some(ResolvedLlmConfig {
            id: dto.id,
            name: dto.name,
            provider: dto.provider,
            base_url: dto.base_url,
            model_name: dto.model_name,
            api_key,
            supports_vision: dto.supports_vision,
        }))
    }

    /// 构造基于 `adk-rust 3.1` 的原生 `Arc<dyn adk_rust::Llm>` 实例，供所有 Agent 与 Agent-Loop 使用。
    pub async fn resolve_adk_llm(
        &self,
        preferred_model_id: Option<&str>,
    ) -> EngineResult<Option<(ResolvedLlmConfig, Arc<dyn adk_rust::Llm>)>> {
        let Some(cfg) = self.resolve_model(preferred_model_id).await? else {
            return Ok(None);
        };
        let llm = build_adk_llm_for_provider(
            Some(&cfg.provider),
            &cfg.base_url,
            cfg.api_key.as_deref(),
            &cfg.model_name,
        )
        .map_err(EngineError::Unavailable)?;
        Ok(Some((cfg, llm)))
    }

    /// 自动从远端供应商接口拉取可用模型清单，并基于模型名与网关声明自动推断能力标签与向量参数。
    pub async fn discover_remote_models(
        &self,
        req: DiscoverRemoteModelsRequest,
    ) -> EngineResult<DiscoverRemoteModelsResultDto> {
        let base_url = req.base_url.trim().trim_end_matches('/');
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err(EngineError::BadRequest(
                "API Base URL 必须以 http:// 或 https:// 开头".to_string(),
            ));
        }

        // 若未传入明文 key 但传了 saved_model_id，则安全复用已加密保存的 API Key
        let effective_key = match req.api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(k) => Some(k.to_string()),
            None => {
                if let Some(mid) = req.saved_model_id.as_deref().filter(|s| !s.trim().is_empty()) {
                    let enc: Option<Option<String>> =
                        sqlx::query_scalar("SELECT api_key_enc FROM llm_models WHERE id = ?")
                            .bind(mid)
                            .fetch_optional(&self.pool)
                            .await?;
                    enc.flatten()
                        .filter(|s| !s.is_empty())
                        .map(|e| self.cipher.decrypt(&e))
                        .transpose()
                        .map_err(|_| EngineError::Internal("无法解密已保存的模型 API Key".to_string()))?
                } else {
                    None
                }
            }
        };

        let existing_models: Vec<(String,)> =
            sqlx::query_as("SELECT model_name FROM llm_models")
                .fetch_all(&self.pool)
                .await?;
        let existing_set: BTreeSet<String> = existing_models.into_iter().map(|(m,)| m).collect();

        let provider = req.provider.trim().to_string();
        let started = Instant::now();
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| EngineError::Internal(format!("构造 HTTP 客户端失败: {e}")))?;

        let request_builder = match provider.as_str() {
            "ollama" => http.get(format!("{base_url}/api/tags")),
            "anthropic" => {
                let b = http
                    .get(format!("{}/v1/models", base_url.trim_end_matches("/v1")))
                    .header("anthropic-version", "2023-06-01");
                if let Some(ref k) = effective_key {
                    b.header("x-api-key", k)
                } else {
                    b
                }
            }
            "gemini" | "google_gemini" => {
                let root = if base_url.ends_with("/v1beta") || base_url.ends_with("/v1") {
                    base_url.to_string()
                } else {
                    format!("{base_url}/v1beta")
                };
                let mut parsed = url::Url::parse(&format!("{root}/models"))
                    .map_err(|e| EngineError::BadRequest(format!("Gemini 地址无效: {e}")))?;
                if let Some(ref k) = effective_key {
                    parsed.query_pairs_mut().append_pair("key", k);
                }
                http.get(parsed)
            }
            _ => {
                let norm = crate::adk_runtime::normalize_openai_base_url(base_url);
                let b = http.get(format!("{norm}/models"));
                if let Some(ref k) = effective_key {
                    b.bearer_auth(k)
                } else {
                    b
                }
            }
        };

        let resp = request_builder.send().await.map_err(|e| {
            EngineError::Unavailable(format!(
                "无法连接远端模型列表接口：{}",
                classify_http_err(&e)
            ))
        })?;
        let status = resp.status();
        let latency_ms = started.elapsed().as_millis() as u64;
        if !status.is_success() {
            return Err(EngineError::Unavailable(format!(
                "远端模型列表接口返回 HTTP {}（请检查 API Base URL 与 API Key）",
                status.as_u16()
            )));
        }

        #[derive(Deserialize)]
        struct UpstreamModelList {
            #[serde(default)]
            data: Vec<UpstreamModelRaw>,
            #[serde(default)]
            models: Vec<UpstreamModelRaw>,
        }
        #[derive(Deserialize)]
        struct UpstreamModelRaw {
            #[serde(default)]
            id: String,
            #[serde(default)]
            name: String,
            #[serde(default)]
            owned_by: Option<String>,
            #[serde(default)]
            supported_endpoint_types: Vec<String>,
        }

        let parsed: UpstreamModelList = resp
            .json()
            .await
            .map_err(|_| EngineError::Unavailable("远端返回的模型清单不是合法 JSON".to_string()))?;

        let is_gemini = matches!(provider.as_str(), "gemini" | "google_gemini");
        let mut items: Vec<DiscoveredModelItemDto> = parsed
            .data
            .into_iter()
            .chain(parsed.models)
            .filter_map(|m| {
                let raw_id = if m.id.trim().is_empty() {
                    m.name.trim()
                } else {
                    m.id.trim()
                };
                let id = if is_gemini {
                    raw_id.strip_prefix("models/").unwrap_or(raw_id)
                } else {
                    raw_id
                };
                if id.is_empty() {
                    return None;
                }
                let id_str = id.to_string();
                let already_added = existing_set.contains(&id_str);
                Some(classify_discovered_model(
                    id_str,
                    m.owned_by,
                    m.supported_endpoint_types,
                    already_added,
                ))
            })
            .collect();

        items.sort_by(|a, b| {
            a.already_added
                .cmp(&b.already_added)
                .then_with(|| a.upstream_model_id.cmp(&b.upstream_model_id))
        });

        let fetched_count = items.len();
        Ok(DiscoverRemoteModelsResultDto {
            provider,
            base_url: base_url.to_string(),
            fetched_count,
            latency_ms,
            items,
        })
    }

    pub async fn probe_model(&self, id: &str) -> EngineResult<ModelProbeResultDto> {
        let row: Option<ModelRow> = sqlx::query_as(
            "SELECT id, name, provider, base_url, model_name, api_key_enc, supports_vision,
                    capabilities, embedding_dimensions, embedding_space_key,
                    is_default, enabled, created_at, updated_at
             FROM llm_models WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(r) = row else {
            return Err(EngineError::NotFound("未找到指定的模型配置".to_string()));
        };
        let api_key = r
            .api_key_enc
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|enc| self.cipher.decrypt(enc))
            .transpose()
            .map_err(|_| EngineError::Internal("无法解密模型 API Key".to_string()))?;

        let caps: Vec<String> = serde_json::from_str(&r.capabilities).unwrap_or_default();
        if is_decision_model_spec(&r.provider, &r.model_name, &caps) {
            let cfg = ResolvedLlmConfig {
                id: r.id.clone(),
                name: r.name.clone(),
                provider: r.provider.clone(),
                base_url: r.base_url.clone(),
                model_name: r.model_name.clone(),
                api_key,
                supports_vision: r.supports_vision != 0,
            };
            let dec = crate::decision::DecisionService::new(self.clone());
            return match dec.probe_decision_model(&cfg).await {
                Ok((latency_ms, preview)) => Ok(ModelProbeResultDto {
                    ok: true,
                    latency_ms,
                    response_model: Some(r.model_name),
                    detail: format!(
                        "System One 决策模型探测通过（{latency_ms} ms · {preview}）"
                    ),
                }),
                Err(err) => Ok(ModelProbeResultDto {
                    ok: false,
                    latency_ms: 0,
                    response_model: None,
                    detail: err,
                }),
            };
        }

        match probe_model_with_adk(&r.provider, &r.base_url, api_key.as_deref(), &r.model_name)
            .await
        {
            Ok((latency_ms, preview)) => Ok(ModelProbeResultDto {
                ok: true,
                latency_ms,
                response_model: Some(r.model_name),
                detail: format!("ADK 连通探测通过（{latency_ms} ms · 响应：{preview}）"),
            }),
            Err(err) => Ok(ModelProbeResultDto {
                ok: false,
                latency_ms: 0,
                response_model: None,
                detail: err,
            }),
        }
    }

    /// 运行 3 题合成文本基准评测（信息提取 / 数字排序 / 逻辑判断）并持久化至本地 SQLite。
    pub async fn run_model_benchmark(&self, id: &str) -> EngineResult<ModelBenchmarkResultDto> {
        let row: Option<ModelRow> = sqlx::query_as(
            "SELECT id, name, provider, base_url, model_name, api_key_enc, supports_vision,
                    capabilities, embedding_dimensions, embedding_space_key,
                    is_default, enabled, created_at, updated_at
             FROM llm_models WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(r) = row else {
            return Err(EngineError::NotFound("未找到指定的模型配置".to_string()));
        };
        let api_key = r
            .api_key_enc
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|enc| self.cipher.decrypt(enc))
            .transpose()
            .map_err(|_| EngineError::Internal("无法解密模型 API Key".to_string()))?;

        let caps: Vec<String> = serde_json::from_str(&r.capabilities).unwrap_or_default();
        let result = if is_decision_model_spec(&r.provider, &r.model_name, &caps) {
            let cfg = ResolvedLlmConfig {
                id: r.id.clone(),
                name: r.name.clone(),
                provider: r.provider.clone(),
                base_url: r.base_url.clone(),
                model_name: r.model_name.clone(),
                api_key,
                supports_vision: r.supports_vision != 0,
            };
            let dec = crate::decision::DecisionService::new(self.clone());
            dec.benchmark_decision_model(&cfg)
                .await
                .map_err(EngineError::Unavailable)?
        } else {
            run_model_benchmark_with_adk(
                &r.id,
                &r.provider,
                &r.base_url,
                api_key.as_deref(),
                &r.model_name,
            )
            .await
            .map_err(EngineError::Unavailable)?
        };

        let result_json = serde_json::to_string(&result).unwrap_or_else(|_| "{}".to_string());
        sqlx::query(
            "INSERT INTO model_benchmarks
             (id, model_id, suite_version, passed_cases, total_cases, avg_latency_ms, result_json, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&result.id)
        .bind(&result.model_id)
        .bind(&result.suite_version)
        .bind(result.passed_cases as i64)
        .bind(result.total_cases as i64)
        .bind(result.avg_latency_ms)
        .bind(&result_json)
        .bind(&result.created_at)
        .execute(&self.pool)
        .await?;

        Ok(result)
    }

    pub async fn latest_model_benchmark(
        &self,
        id: &str,
    ) -> EngineResult<Option<ModelBenchmarkResultDto>> {
        let raw: Option<String> = sqlx::query_scalar(
            "SELECT result_json FROM model_benchmarks
             WHERE model_id = ?
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(raw.and_then(|s| serde_json::from_str(&s).ok()))
    }

    /// 统一多供应商单轮模型调用（支持 OpenAI 兼容 / DeepSeek / Ollama / Anthropic / Gemini 与 Function Calling）。
    pub async fn chat_turn(
        &self,
        cfg: &ResolvedLlmConfig,
        messages: Vec<Value>,
        tools: &[LlmToolSpec],
        temperature: f32,
        max_tokens: u32,
    ) -> EngineResult<LlmTurnResponse> {
        match cfg.provider.as_str() {
            "anthropic" => {
                self.chat_anthropic(cfg, messages, tools, temperature, max_tokens)
                    .await
            }
            "gemini" => {
                self.chat_gemini(cfg, messages, tools, temperature, max_tokens)
                    .await
            }
            _ => {
                self.chat_openai_compatible(cfg, messages, tools, temperature, max_tokens)
                    .await
            }
        }
    }

    async fn chat_openai_compatible(
        &self,
        cfg: &ResolvedLlmConfig,
        messages: Vec<Value>,
        tools: &[LlmToolSpec],
        temperature: f32,
        max_tokens: u32,
    ) -> EngineResult<LlmTurnResponse> {
        let base = cfg.base_url.trim_end_matches('/');
        let url = if base.ends_with("/chat/completions") {
            base.to_string()
        } else if base.ends_with("/v1")
            || base.ends_with("/v2")
            || base.ends_with("/v3")
            || base.ends_with("/v4")
        {
            format!("{base}/chat/completions")
        } else {
            format!("{base}/v1/chat/completions")
        };

        let mut body = json!({
            "model": cfg.model_name,
            "messages": messages,
            "temperature": temperature,
            "max_tokens": max_tokens,
        });
        if !tools.is_empty() {
            let openai_tools: Vec<Value> = tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.parameters,
                        }
                    })
                })
                .collect();
            body["tools"] = Value::Array(openai_tools);
            body["tool_choice"] = Value::String("auto".to_string());
        }

        let mut req = self.http.post(&url).json(&body);
        if let Some(ref key) = cfg.api_key {
            req = req.bearer_auth(key);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| EngineError::Unavailable(format!("无法连接模型接口: {}", classify_http_err(&e))))?;
        let status = resp.status();
        let val: Value = resp
            .json()
            .await
            .map_err(|_| EngineError::Unavailable(format!("模型返回非 JSON 响应 (HTTP {})", status.as_u16())))?;
        if !status.is_success() {
            let err_msg = val
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("上游模型拒绝请求");
            warn!(status = status.as_u16(), model = %cfg.model_name, "openai-compatible llm call failed");
            return Err(EngineError::Unavailable(format!(
                "模型请求失败 (HTTP {}): {}",
                status.as_u16(),
                truncate_safe(err_msg, 200)
            )));
        }

        let msg = val.pointer("/choices/0/message").cloned().unwrap_or(Value::Null);
        let content = msg
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        let mut tool_calls = Vec::new();
        if let Some(arr) = msg.get("tool_calls").and_then(Value::as_array) {
            for (idx, tc) in arr.iter().enumerate() {
                let id = tc
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("call_{idx}"));
                let name = tc
                    .pointer("/function/name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let raw_args = tc.pointer("/function/arguments");
                let arguments = match raw_args {
                    Some(Value::String(s)) => serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({})),
                    Some(v @ Value::Object(_)) => v.clone(),
                    _ => json!({}),
                };
                if !name.is_empty() {
                    tool_calls.push(LlmToolCall { id, name, arguments });
                }
            }
        }

        Ok(LlmTurnResponse {
            content,
            tool_calls,
            response_model: val.get("model").and_then(Value::as_str).map(str::to_string),
        })
    }

    async fn chat_anthropic(
        &self,
        cfg: &ResolvedLlmConfig,
        messages: Vec<Value>,
        tools: &[LlmToolSpec],
        temperature: f32,
        max_tokens: u32,
    ) -> EngineResult<LlmTurnResponse> {
        let base = cfg.base_url.trim_end_matches('/');
        let url = if base.ends_with("/v1/messages") {
            base.to_string()
        } else if base.ends_with("/v1") {
            format!("{base}/messages")
        } else {
            format!("{base}/v1/messages")
        };

        let mut system_parts = Vec::new();
        let mut anth_messages = Vec::new();
        for m in messages {
            let role = m.get("role").and_then(Value::as_str).unwrap_or("user");
            if role == "system" {
                if let Some(txt) = m.get("content").and_then(Value::as_str) {
                    system_parts.push(txt.to_string());
                }
            } else if role == "tool" {
                let tool_use_id = m
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("tool_call");
                let content = m.get("content").and_then(Value::as_str).unwrap_or("");
                anth_messages.push(json!({
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": tool_use_id,
                        "content": content
                    }]
                }));
            } else if role == "assistant" {
                let mut blocks = Vec::new();
                if let Some(txt) = m.get("content").and_then(Value::as_str) {
                    if !txt.trim().is_empty() {
                        blocks.push(json!({ "type": "text", "text": txt }));
                    }
                }
                if let Some(tcs) = m.get("tool_calls").and_then(Value::as_array) {
                    for tc in tcs {
                        let id = tc.get("id").and_then(Value::as_str).unwrap_or("call");
                        let name = tc.pointer("/function/name").and_then(Value::as_str).unwrap_or("");
                        let args_str = tc.pointer("/function/arguments").and_then(Value::as_str).unwrap_or("{}");
                        let input: Value = serde_json::from_str(args_str).unwrap_or_else(|_| json!({}));
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": id,
                            "name": name,
                            "input": input
                        }));
                    }
                }
                if !blocks.is_empty() {
                    anth_messages.push(json!({ "role": "assistant", "content": blocks }));
                }
            } else {
                let txt = extract_text_from_content(m.get("content"));
                anth_messages.push(json!({ "role": "user", "content": txt }));
            }
        }

        let mut body = json!({
            "model": cfg.model_name,
            "max_tokens": max_tokens,
            "temperature": temperature,
            "messages": anth_messages,
        });
        if !system_parts.is_empty() {
            body["system"] = Value::String(system_parts.join("\n\n"));
        }
        if !tools.is_empty() {
            let anth_tools: Vec<Value> = tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "input_schema": t.parameters
                    })
                })
                .collect();
            body["tools"] = Value::Array(anth_tools);
        }

        let mut req = self
            .http
            .post(&url)
            .header("anthropic-version", "2023-06-01")
            .json(&body);
        if let Some(ref key) = cfg.api_key {
            req = req.header("x-api-key", key);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| EngineError::Unavailable(format!("无法连接 Anthropic 接口: {}", classify_http_err(&e))))?;
        let status = resp.status();
        let val: Value = resp
            .json()
            .await
            .map_err(|_| EngineError::Unavailable(format!("Anthropic 返回非 JSON 响应 (HTTP {})", status.as_u16())))?;
        if !status.is_success() {
            let msg = val.pointer("/error/message").and_then(Value::as_str).unwrap_or("请求失败");
            return Err(EngineError::Unavailable(format!(
                "Anthropic 请求失败 (HTTP {}): {}",
                status.as_u16(),
                truncate_safe(msg, 200)
            )));
        }

        let mut text_parts = Vec::new();
        let mut tool_calls = Vec::new();
        if let Some(arr) = val.get("content").and_then(Value::as_array) {
            for block in arr {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(t) = block.get("text").and_then(Value::as_str) {
                            text_parts.push(t.to_string());
                        }
                    }
                    Some("tool_use") => {
                        let id = block.get("id").and_then(Value::as_str).unwrap_or("call").to_string();
                        let name = block.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                        let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                        if !name.is_empty() {
                            tool_calls.push(LlmToolCall { id, name, arguments: input });
                        }
                    }
                    _ => {}
                }
            }
        }

        Ok(LlmTurnResponse {
            content: text_parts.join("\n").trim().to_string(),
            tool_calls,
            response_model: val.get("model").and_then(Value::as_str).map(str::to_string),
        })
    }

    async fn chat_gemini(
        &self,
        cfg: &ResolvedLlmConfig,
        messages: Vec<Value>,
        tools: &[LlmToolSpec],
        temperature: f32,
        max_tokens: u32,
    ) -> EngineResult<LlmTurnResponse> {
        let base = cfg.base_url.trim_end_matches('/');
        let api_key = cfg.api_key.as_deref().unwrap_or("");
        let url = format!(
            "{base}/v1beta/models/{}:generateContent?key={api_key}",
            cfg.model_name
        );

        let mut system_parts = Vec::new();
        let mut contents = Vec::new();
        for m in messages {
            let role = m.get("role").and_then(Value::as_str).unwrap_or("user");
            let txt = extract_text_from_content(m.get("content"));
            if role == "system" {
                system_parts.push(txt);
            } else if role == "tool" {
                let name = m.get("name").and_then(Value::as_str).unwrap_or("tool");
                contents.push(json!({
                    "role": "user",
                    "parts": [{ "text": format!("[工具 {name} 返回结果]\n{txt}") }]
                }));
            } else {
                let g_role = if role == "assistant" { "model" } else { "user" };
                contents.push(json!({
                    "role": g_role,
                    "parts": [{ "text": txt }]
                }));
            }
        }

        let mut body = json!({
            "contents": contents,
            "generationConfig": {
                "temperature": temperature,
                "maxOutputTokens": max_tokens
            }
        });
        if !system_parts.is_empty() {
            body["systemInstruction"] = json!({
                "parts": [{ "text": system_parts.join("\n\n") }]
            });
        }
        if !tools.is_empty() {
            let decls: Vec<Value> = tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters
                    })
                })
                .collect();
            body["tools"] = json!([{ "functionDeclarations": decls }]);
        }

        let resp = self
            .http
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| EngineError::Unavailable(format!("无法连接 Gemini 接口: {}", classify_http_err(&e))))?;
        let status = resp.status();
        let val: Value = resp
            .json()
            .await
            .map_err(|_| EngineError::Unavailable(format!("Gemini 返回非 JSON 响应 (HTTP {})", status.as_u16())))?;
        if !status.is_success() {
            let msg = val.pointer("/error/message").and_then(Value::as_str).unwrap_or("请求失败");
            return Err(EngineError::Unavailable(format!(
                "Gemini 请求失败 (HTTP {}): {}",
                status.as_u16(),
                truncate_safe(msg, 200)
            )));
        }

        let mut text_parts = Vec::new();
        let mut tool_calls = Vec::new();
        if let Some(parts) = val.pointer("/candidates/0/content/parts").and_then(Value::as_array) {
            for (idx, p) in parts.iter().enumerate() {
                if let Some(t) = p.get("text").and_then(Value::as_str) {
                    text_parts.push(t.to_string());
                }
                if let Some(fc) = p.get("functionCall") {
                    let name = fc.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                    let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                    if !name.is_empty() {
                        tool_calls.push(LlmToolCall {
                            id: format!("gcall_{idx}"),
                            name,
                            arguments: args,
                        });
                    }
                }
            }
        }

        Ok(LlmTurnResponse {
            content: text_parts.join("\n").trim().to_string(),
            tool_calls,
            response_model: Some(cfg.model_name.clone()),
        })
    }
}

fn validate_model_req(req: &UpsertLlmModelRequest) -> EngineResult<()> {
    if req.name.trim().is_empty() {
        return Err(EngineError::BadRequest("模型配置名称不能为空".to_string()));
    }
    if !VALID_PROVIDERS.contains(&req.provider.trim()) {
        return Err(EngineError::BadRequest("不支持的模型供应商类型".to_string()));
    }
    let url = req.base_url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(EngineError::BadRequest("API Base URL 必须以 http:// 或 https:// 开头".to_string()));
    }
    if req.model_name.trim().is_empty() {
        return Err(EngineError::BadRequest("模型 ID 不能为空".to_string()));
    }
    Ok(())
}

fn map_unique_model_err(err: sqlx::Error) -> EngineError {
    let msg = err.to_string();
    if msg.contains("UNIQUE constraint failed") {
        EngineError::Conflict("模型配置名称已存在，请更换名称".to_string())
    } else {
        EngineError::Database(err)
    }
}

fn extract_text_from_content(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn classify_http_err(err: &reqwest::Error) -> &'static str {
    if err.is_timeout() {
        "请求超时"
    } else if err.is_connect() {
        "网络连接失败"
    } else {
        "HTTP 调用异常"
    }
}

fn truncate_safe(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn normalize_capabilities(
    requested: &[String],
    supports_vision_flag: bool,
    model_name: &str,
) -> (Vec<String>, bool) {
    let mut caps: Vec<String> = requested
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| VALID_CAPABILITIES.contains(&s.as_str()))
        .collect();
    if caps.is_empty() {
        let inferred = classify_discovered_model(model_name.to_string(), None, Vec::new(), false);
        caps = inferred.capabilities;
    }
    if supports_vision_flag && !caps.iter().any(|c| c == "vision") {
        caps.push("vision".to_string());
    }
    caps.sort();
    caps.dedup();
    let supports_vision = supports_vision_flag || caps.iter().any(|c| c == "vision");
    (caps, supports_vision)
}

/// 根据远端 `/v1/models` 返回的 `id`、`owned_by` 与 `supported_endpoint_types` 自动推断模型能力与子字段默认值。
pub fn classify_discovered_model(
    upstream_model_id: String,
    owned_by: Option<String>,
    supported_endpoint_types: Vec<String>,
    already_added: bool,
) -> DiscoveredModelItemDto {
    let lower = upstream_model_id.to_ascii_lowercase();
    let endpoints_lower: Vec<String> = supported_endpoint_types
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let has_ep = |needle: &str| endpoints_lower.iter().any(|e| e.contains(needle));

    let is_decision = has_ep("systemone") || lower.starts_with("jev");

    let is_embedding = has_ep("embedding")
        || lower.contains("embedding")
        || lower.contains("embed")
        || lower.starts_with("bge-")
        || lower.starts_with("gte-")
        || lower.contains("m3e");

    let is_pure_media_gen = (has_ep("image-generation") || has_ep("video"))
        && !lower.contains("gpt-4")
        && !lower.contains("gpt-5")
        && !lower.contains("gemini")
        && !lower.contains("claude")
        && !lower.contains("qwen")
        && !lower.contains("deepseek");

    let mut caps: Vec<String> = Vec::new();
    let mut reasons: Vec<&str> = Vec::new();
    let mut emb_dims: Option<i32> = None;
    let mut emb_space: Option<String> = None;

    if is_decision {
        caps.push("decision".to_string());
        reasons.push(
            "检测到 System One 决策模型（支持 choice / score / noul 与截图多模态快判），自动勾选「决策」",
        );
    } else if is_embedding {
        caps.push("embedding".to_string());
        reasons.push("检测到向量/Embeddings 模型特征，自动勾选「向量」并填充维度与空间标识");
        let dims = if lower.contains("3-large") || lower.contains("3072") {
            3072
        } else if lower.contains("bge-m3")
            || lower.contains("v3")
            || lower.contains("v4")
            || lower.contains("1024")
        {
            1024
        } else {
            1536
        };
        let slug: String = lower
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        emb_dims = Some(dims);
        emb_space = Some(format!("emb_{slug}_{dims}"));
    } else if is_pure_media_gen
        || lower.contains("seedream")
        || lower.contains("seedance")
        || lower.contains("kling")
        || lower.contains("dall-e")
        || lower.contains("midjourney")
        || lower.contains("sora")
        || lower.contains("flux")
        || lower.starts_with("gpt-image")
    {
        caps.push("vision".to_string());
        reasons.push("检测到图像/视频多模态生成模型，自动勾选「视觉」");
    } else {
        caps.push("chat".to_string());
        reasons.push("支持标准对话补全接口，自动勾选「对话」");

        let supports_realtime = has_ep("realtime")
            || lower.contains("realtime")
            || lower.contains("omni")
            || lower.contains("-live")
            || lower.contains("native-audio");
        if supports_realtime {
            caps.push("realtime".to_string());
            reasons.push("支持实时流式多模态交互，自动勾选「实时多模态」");
        }

        let supports_vision = supports_realtime
            || lower.contains("-vl")
            || lower.contains("vision")
            || lower.contains("multimodal")
            || lower.contains("gpt-4o")
            || lower.contains("gpt-4.1")
            || lower.contains("gpt-4.5")
            || lower.contains("gpt-5")
            || lower.contains("o3")
            || lower.contains("o4")
            || lower.contains("claude-3")
            || lower.contains("claude-4")
            || lower.contains("claude-opus")
            || lower.contains("claude-sonnet")
            || lower.contains("claude-haiku")
            || lower.contains("gemini-1.5")
            || lower.contains("gemini-2")
            || lower.contains("gemini-3")
            || lower.contains("deepseek-v4")
            || lower.contains("glm-4v")
            || lower.contains("glm-4.5v")
            || lower.contains("doubao-1.5")
            || lower.contains("doubao-seed")
            || lower.contains("ernie-4.5")
            || lower.contains("ernie-5")
            || lower.contains("kimi-k2.5")
            || lower.contains("qwen2.5-vl")
            || lower.contains("qwen3-vl");
        if supports_vision {
            caps.push("vision".to_string());
            reasons.push("具备图像与界面视觉理解能力，自动勾选「视觉」");
        }

        let supports_code = lower.contains("codex")
            || lower.contains("coder")
            || lower.contains("code")
            || lower.contains("claude")
            || lower.contains("deepseek")
            || lower.contains("gpt-4")
            || lower.contains("gpt-5")
            || lower.contains("o1")
            || lower.contains("o3")
            || lower.contains("o4")
            || lower.contains("gemini-2.5")
            || lower.contains("gemini-3")
            || lower.contains("qwen3")
            || lower.contains("qwen2.5")
            || lower.contains("glm-4")
            || lower.contains("kimi-k2");
        if supports_code {
            caps.push("code".to_string());
            reasons.push("具备强代码生成与修复能力，自动勾选「代码」");
        }
    }

    let display_name = format_human_model_name(&upstream_model_id);
    DiscoveredModelItemDto {
        upstream_model_id,
        display_name,
        owned_by,
        supported_endpoint_types,
        capabilities: caps,
        capability_reason: reasons.join("；"),
        embedding_dimensions: emb_dims,
        embedding_space_key: emb_space,
        already_added,
    }
}

fn format_human_model_name(raw_id: &str) -> String {
    raw_id
        .split(['-', '_'])
        .filter(|s| !s.is_empty())
        .map(|tok| match tok.to_ascii_lowercase().as_str() {
            "gpt" => "GPT".to_string(),
            "deepseek" => "DeepSeek".to_string(),
            "claude" => "Claude".to_string(),
            "gemini" => "Gemini".to_string(),
            "qwen" => "Qwen".to_string(),
            "glm" => "GLM".to_string(),
            "vl" => "VL".to_string(),
            "ernie" => "ERNIE".to_string(),
            "doubao" => "Doubao".to_string(),
            "codex" => "Codex".to_string(),
            "opus" => "Opus".to_string(),
            "sonnet" => "Sonnet".to_string(),
            "haiku" => "Haiku".to_string(),
            "flash" => "Flash".to_string(),
            "pro" => "Pro".to_string(),
            "lite" => "Lite".to_string(),
            "turbo" => "Turbo".to_string(),
            "omni" => "Omni".to_string(),
            other => {
                let mut chars = other.chars();
                match chars.next() {
                    Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
