use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;

use crate::config::AppConfig;
use crate::error::AppError;
use crate::infra::clock::Clock;
use crate::infra::crypto::SecretCipher;
use crate::infra::db::{run_in_tenant_tx, TenantScope};
use crate::modules::audit::{append_audit_log, NewAuditEntry};
use crate::modules::authz::service::AuthzService;
use crate::modules::identity::domain::ActorContext;
use crate::modules::models::adk_probe::{probe_native_text, probe_realtime};
use crate::modules::models::domain::{
    default_empty_routes, format_version_etag, is_valid_capability, parse_version_etag,
    required_capability_for_profile, validate_provider_base_url, RouteEntry, VALID_PROFILES,
};

#[path = "benchmark.rs"]
mod benchmark;
pub use benchmark::ModelBenchmarkResult;

#[derive(Debug, Clone, Serialize)]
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

#[derive(Debug, Clone, Serialize)]
pub struct DiscoverProviderModelsDto {
    pub provider_id: String,
    pub provider_name: String,
    pub fetched_count: usize,
    pub latency_ms: i32,
    pub items: Vec<DiscoveredModelItemDto>,
}

#[derive(Debug, Clone)]
pub struct ProbeOutcome {
    pub ok: bool,
    pub reason_code: Option<String>,
    pub latency_ms: i32,
}

#[async_trait]
pub trait UpstreamModelProber: Send + Sync {
    async fn probe_provider(
        &self,
        provider: &str,
        base_url: &str,
        api_key: Option<&str>,
    ) -> ProbeOutcome;

    async fn probe_model(
        &self,
        provider: &str,
        base_url: &str,
        api_key: Option<&str>,
        upstream_model_id: &str,
        capabilities: &[String],
    ) -> ProbeOutcome;
}

/// 真实上游模型合成探针（09 专册 §3：仅发送固定合成样本，不传真实业务内容、不返回上游原始错误体或密钥）。
#[derive(Clone)]
pub struct HttpModelProber {
    http: reqwest::Client,
}

impl Default for HttpModelProber {
    fn default() -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build model prober http client");
        Self { http }
    }
}

fn provider_list_request(
    http: &reqwest::Client,
    provider: &str,
    base: &str,
    api_key: Option<&str>,
) -> reqwest::RequestBuilder {
    let url = match provider {
        "ollama" => format!("{base}/api/tags"),
        "openrouter" if base == "https://openrouter.ai" => format!("{base}/api/v1/models"),
        "google_gemini" | "gemini" if !base.ends_with("/v1") && !base.ends_with("/v1beta") => {
            format!("{base}/v1beta/models")
        }
        _ if base.ends_with("/v1") || base.ends_with("/v1beta") => format!("{base}/models"),
        _ => format!("{base}/v1/models"),
    };
    let req = http.get(url);
    match (provider, api_key.filter(|key| !key.is_empty())) {
        ("anthropic", Some(key)) => req
            .header("x-api-key", key)
            .header("anthropic-version", "2023-06-01"),
        ("google_gemini" | "gemini", Some(key)) => req.header("x-goog-api-key", key),
        (_, Some(key)) => req.bearer_auth(key),
        _ => req,
    }
}

#[async_trait]
impl UpstreamModelProber for HttpModelProber {
    async fn probe_provider(
        &self,
        provider: &str,
        base_url: &str,
        api_key: Option<&str>,
    ) -> ProbeOutcome {
        let started = Instant::now();
        let base = base_url.trim_end_matches('/');
        let native_list = matches!(
            provider,
            "anthropic" | "google_gemini" | "gemini" | "ollama"
        );
        match provider_list_request(&self.http, provider, base, api_key)
            .send()
            .await
        {
            Ok(resp) => {
                let latency_ms = started.elapsed().as_millis().min(i32::MAX as u128) as i32;
                let code = resp.status().as_u16();
                if resp.status().is_success() {
                    return ProbeOutcome {
                        ok: true,
                        reason_code: None,
                        latency_ms,
                    };
                }
                // 部分 OpenAI 兼容网关不开放 GET /v1/models（返回 404/405），改用无业务数据合成 ping
                if !native_list && (code == 404 || code == 405) {
                    return self
                        .probe_chat_synthetic(
                            base,
                            api_key,
                            "synthetic-connectivity-check",
                            started,
                        )
                        .await;
                }
                ProbeOutcome {
                    ok: false,
                    reason_code: Some(classify_http_status(code)),
                    latency_ms,
                }
            }
            Err(err) => ProbeOutcome {
                ok: false,
                reason_code: Some(classify_reqwest_err(&err)),
                latency_ms: started.elapsed().as_millis().min(i32::MAX as u128) as i32,
            },
        }
    }

    async fn probe_model(
        &self,
        provider: &str,
        base_url: &str,
        api_key: Option<&str>,
        upstream_model_id: &str,
        capabilities: &[String],
    ) -> ProbeOutcome {
        let started = Instant::now();
        let base = base_url.trim_end_matches('/');
        if capabilities.iter().any(|c| c == "realtime") {
            let result = probe_realtime(provider, base, api_key, upstream_model_id).await;
            return ProbeOutcome {
                ok: result.is_ok(),
                reason_code: result.err().map(str::to_string),
                latency_ms: started.elapsed().as_millis().min(i32::MAX as u128) as i32,
            };
        }
        if capabilities.iter().any(|c| c == "embedding")
            && !capabilities.iter().any(|c| c == "chat" || c == "code")
        {
            let url = if base.ends_with("/v1") {
                format!("{base}/embeddings")
            } else {
                format!("{base}/v1/embeddings")
            };
            let mut req = self.http.post(&url).json(&json!({
                "model": upstream_model_id,
                "input": "synthetic_embedding_probe"
            }));
            if let Some(key) = api_key.filter(|k| !k.is_empty()) {
                req = req.bearer_auth(key);
            }
            return match req.send().await {
                Ok(resp) => {
                    let latency_ms = started.elapsed().as_millis().min(i32::MAX as u128) as i32;
                    if resp.status().is_success() {
                        ProbeOutcome {
                            ok: true,
                            reason_code: None,
                            latency_ms,
                        }
                    } else {
                        ProbeOutcome {
                            ok: false,
                            reason_code: Some(classify_http_status(resp.status().as_u16())),
                            latency_ms,
                        }
                    }
                }
                Err(err) => ProbeOutcome {
                    ok: false,
                    reason_code: Some(classify_reqwest_err(&err)),
                    latency_ms: started.elapsed().as_millis().min(i32::MAX as u128) as i32,
                },
            };
        }

        if matches!(
            provider,
            "anthropic" | "google_gemini" | "gemini" | "ollama" | "deepseek" | "openrouter"
        ) {
            let result = probe_native_text(provider, base, api_key, upstream_model_id).await;
            return ProbeOutcome {
                ok: result.is_ok(),
                reason_code: result.err().map(str::to_string),
                latency_ms: started.elapsed().as_millis().min(i32::MAX as u128) as i32,
            };
        }
        self.probe_chat_synthetic(base, api_key, upstream_model_id, started)
            .await
    }
}

impl HttpModelProber {
    async fn probe_chat_synthetic(
        &self,
        base: &str,
        api_key: Option<&str>,
        model: &str,
        started: Instant,
    ) -> ProbeOutcome {
        let url = if base.ends_with("/v1") {
            format!("{base}/chat/completions")
        } else {
            format!("{base}/v1/chat/completions")
        };
        let mut req = self.http.post(&url).json(&json!({
            "model": model,
            "temperature": 0,
            "max_tokens": 64,
            "messages": [
                {"role": "system", "content": "Return compact JSON: {\"ok\": true}"},
                {"role": "user", "content": "synthetic_capability_check"}
            ]
        }));
        if let Some(key) = api_key.filter(|k| !k.is_empty()) {
            req = req.bearer_auth(key);
        }
        match req.send().await {
            Ok(resp) => {
                let latency_ms = started.elapsed().as_millis().min(i32::MAX as u128) as i32;
                let code = resp.status().as_u16();
                if resp.status().is_success() {
                    ProbeOutcome {
                        ok: true,
                        reason_code: None,
                        latency_ms,
                    }
                } else {
                    ProbeOutcome {
                        ok: false,
                        reason_code: Some(classify_http_status(code)),
                        latency_ms,
                    }
                }
            }
            Err(err) => ProbeOutcome {
                ok: false,
                reason_code: Some(classify_reqwest_err(&err)),
                latency_ms: started.elapsed().as_millis().min(i32::MAX as u128) as i32,
            },
        }
    }
}

fn classify_http_status(status: u16) -> String {
    match status {
        401 | 403 => "UPSTREAM_AUTH_FAILED".to_string(),
        404 => "UPSTREAM_MODEL_NOT_FOUND".to_string(),
        429 => "UPSTREAM_RATE_LIMITED".to_string(),
        500..=599 => "UPSTREAM_SERVER_ERROR".to_string(),
        _ => format!("UPSTREAM_HTTP_{status}"),
    }
}

fn classify_reqwest_err(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "UPSTREAM_TIMEOUT".to_string()
    } else if err.is_connect() {
        "UPSTREAM_UNREACHABLE".to_string()
    } else {
        "UPSTREAM_REQUEST_ERROR".to_string()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateProviderRequest {
    pub name: String,
    pub provider_type: String,
    #[serde(default = "default_access_mode")]
    pub access_mode: String,
    pub base_url: String,
    #[serde(default)]
    pub credential: Option<String>,
}

fn default_access_mode() -> String {
    "public".to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct PatchProviderRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RotateCredentialRequest {
    pub credential: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct LlmProviderDto {
    pub id: String,
    pub name: String,
    pub provider_type: String,
    pub access_mode: String,
    pub base_url: String,
    pub key_present: bool,
    pub revoked_at: Option<DateTime<Utc>>,
    pub config_version: i64,
    pub etag: String,
    pub last_check: Value,
    pub enabled: bool,
    pub enabled_model_count: i64,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateModelRequest {
    pub provider_id: String,
    pub upstream_model_id: String,
    pub display_name: String,
    pub capabilities: Vec<String>,
    #[serde(default = "default_scope")]
    pub scope: String,
    #[serde(default)]
    pub project_ids: Vec<String>,
    #[serde(default)]
    pub embedding_dimensions: Option<i32>,
    #[serde(default)]
    pub embedding_space_id: Option<String>,
}

fn default_scope() -> String {
    "tenant".to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct PatchModelRequest {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub capabilities: Option<Vec<String>>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub project_ids: Option<Vec<String>>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LlmModelDto {
    pub id: String,
    pub provider_id: String,
    pub provider_name: String,
    pub upstream_model_id: String,
    pub display_name: String,
    pub capabilities: Vec<String>,
    pub scope: String,
    pub project_ids: Vec<String>,
    pub embedding_dimensions: Option<i32>,
    pub embedding_space_id: Option<String>,
    pub config_version: i64,
    pub verified_version: Option<i64>,
    pub is_verified_current: bool,
    pub etag: String,
    pub last_check: Value,
    pub enabled: bool,
    pub route_references: Vec<String>,
    pub agent_reference_count: i64,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct LlmCheckDto {
    pub id: String,
    pub target_kind: String,
    pub target_id: String,
    pub target_config_version: i64,
    pub status: String,
    pub reason_code: Option<String>,
    pub latency_ms: Option<i32>,
    pub checked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LlmRoutingDto {
    pub version: i64,
    pub etag: String,
    pub routes: Vec<RouteEntry>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateRoutingRequest {
    pub routes: Vec<RouteEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HubModelOptionDto {
    pub id: String,
    pub display_name: String,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HubModelCatalogDto {
    pub models: Vec<HubModelOptionDto>,
    pub default_route: Option<RouteEntry>,
}

#[derive(Clone)]
pub struct ModelManagementService {
    pool: PgPool,
    authz: AuthzService,
    clock: Arc<dyn Clock>,
    cipher: SecretCipher,
    prober: Arc<dyn UpstreamModelProber>,
}

impl ModelManagementService {
    pub fn new(
        pool: PgPool,
        config: AppConfig,
        authz: AuthzService,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self::new_with_prober(
            pool,
            config,
            authz,
            clock,
            Arc::new(HttpModelProber::default()),
        )
    }

    pub fn new_with_prober(
        pool: PgPool,
        config: AppConfig,
        authz: AuthzService,
        clock: Arc<dyn Clock>,
        prober: Arc<dyn UpstreamModelProber>,
    ) -> Self {
        let cipher = SecretCipher::from_master_material(&config.jwt_secret);
        Self {
            pool,
            authz,
            clock,
            cipher,
            prober,
        }
    }

    async fn require_tenant_admin(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
    ) -> Result<(String, String), AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let membership = self.authz.authorize_tenant(actor, tenant_id).await?;
        if !matches!(membership.tenant_role.as_str(), "owner" | "admin") {
            return Err(AppError::Forbidden(
                "model governance requires tenant admin or owner role".to_string(),
            ));
        }
        Ok((membership.tenant_id, user.user_id.clone()))
    }

    pub async fn list_providers(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
    ) -> Result<Vec<LlmProviderDto>, AppError> {
        let (tid, _) = self.require_tenant_admin(actor, tenant_id).await?;
        let scope = TenantScope::tenant_only(tid.clone());

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct Row {
                    id: String,
                    name: String,
                    provider_type: String,
                    access_mode: String,
                    base_url: String,
                    key_present: bool,
                    revoked_at: Option<DateTime<Utc>>,
                    config_version: i64,
                    last_check: Value,
                    enabled: bool,
                    enabled_model_count: i64,
                    updated_at: DateTime<Utc>,
                }

                let rows: Vec<Row> = sqlx::query_as(
                    "SELECT p.id, p.name, p.provider_type, p.access_mode, p.base_url,
                            (p.api_key_encrypted IS NOT NULL AND p.revoked_at IS NULL) AS key_present,
                            p.revoked_at, p.config_version, p.last_check, p.enabled, p.updated_at,
                            (SELECT COUNT(*) FROM llm_models m
                             WHERE m.tenant_id = p.tenant_id AND m.provider_id = p.id AND m.enabled = TRUE) AS enabled_model_count
                     FROM llm_provider_configs p
                     WHERE p.tenant_id = $1
                     ORDER BY p.created_at DESC",
                )
                .bind(&tid)
                .fetch_all(&mut **tx)
                .await?;

                Ok(rows
                    .into_iter()
                    .map(|r| LlmProviderDto {
                        etag: format_version_etag("provider", &r.id, r.config_version),
                        id: r.id,
                        name: r.name,
                        provider_type: r.provider_type,
                        access_mode: r.access_mode,
                        base_url: r.base_url,
                        key_present: r.key_present,
                        revoked_at: r.revoked_at,
                        config_version: r.config_version,
                        last_check: r.last_check,
                        enabled: r.enabled,
                        enabled_model_count: r.enabled_model_count,
                        updated_at: r.updated_at,
                    })
                    .collect())
            })
        })
        .await
    }

    pub async fn create_provider(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        req: CreateProviderRequest,
    ) -> Result<LlmProviderDto, AppError> {
        let (tid, uid) = self.require_tenant_admin(actor, tenant_id).await?;
        let name = req.name.trim().to_string();
        let provider_type = req.provider_type.trim().to_string();
        if name.is_empty() || provider_type.is_empty() {
            return Err(AppError::BadRequest(
                "name and provider_type are required".to_string(),
            ));
        }
        if !matches!(req.access_mode.as_str(), "public" | "cloud_vpc") {
            return Err(AppError::BadRequest(
                "access_mode must be 'public' or 'cloud_vpc'".to_string(),
            ));
        }
        let base_url = validate_provider_base_url(&req.base_url).map_err(AppError::BadRequest)?;
        let api_key_enc = match req
            .credential
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(secret) => Some(self.cipher.encrypt(secret)?),
            None => None,
        };
        let key_present = api_key_enc.is_some();
        let now = self.clock.now();
        let id = format!("llmp_{}", ulid::Ulid::generate());
        let scope = TenantScope::tenant_only(tid.clone());
        let id_db = id.clone();
        let name_db = name.clone();
        let ptype_db = provider_type.clone();
        let amode_db = req.access_mode.clone();
        let url_db = base_url.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "INSERT INTO llm_provider_configs
                        (id, tenant_id, name, provider_type, access_mode, base_url,
                         api_key_encrypted, config_version, last_check, enabled, created_at, updated_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, 1, '{}'::jsonb, TRUE, $8, $8)",
                )
                .bind(&id_db)
                .bind(&tid)
                .bind(&name_db)
                .bind(&ptype_db)
                .bind(&amode_db)
                .bind(&url_db)
                .bind(&api_key_enc)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: None,
                        actor_id: &uid,
                        actor_type: "user",
                        action: "llm_provider.created",
                        target_type: "llm_provider",
                        target_id: &id_db,
                        detail: json!({
                            "provider_type": ptype_db,
                            "access_mode": amode_db,
                            "key_present": key_present
                        }),
                        client_ip: None,
                    },
                )
                .await?;
                Ok(())
            })
        })
        .await?;

        Ok(LlmProviderDto {
            etag: format_version_etag("provider", &id, 1),
            id,
            name,
            provider_type,
            access_mode: req.access_mode,
            base_url,
            key_present,
            revoked_at: None,
            config_version: 1,
            last_check: json!({}),
            enabled: true,
            enabled_model_count: 0,
            updated_at: now,
        })
    }

    pub async fn patch_provider(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        provider_id: &str,
        if_match: &str,
        req: PatchProviderRequest,
    ) -> Result<LlmProviderDto, AppError> {
        let (tid, uid) = self.require_tenant_admin(actor, tenant_id).await?;
        let expected_ver = parse_version_etag(if_match, "provider", provider_id)
            .ok_or(AppError::ModelConfigStale)?;
        let new_url = match req.base_url {
            Some(ref u) => Some(validate_provider_base_url(u).map_err(AppError::BadRequest)?),
            None => None,
        };
        let now = self.clock.now();
        let scope = TenantScope::tenant_only(tid.clone());
        let pid = provider_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct Row {
                    name: String,
                    provider_type: String,
                    access_mode: String,
                    base_url: String,
                    api_key_encrypted: Option<String>,
                    revoked_at: Option<DateTime<Utc>>,
                    config_version: i64,
                    last_check: Value,
                    enabled: bool,
                }
                let row: Option<Row> = sqlx::query_as(
                    "SELECT name, provider_type, access_mode, base_url, api_key_encrypted,
                            revoked_at, config_version, last_check, enabled
                     FROM llm_provider_configs
                     WHERE tenant_id = $1 AND id = $2
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&pid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(cur) = row else {
                    return Err(AppError::NotFound);
                };
                if cur.config_version != expected_ver {
                    return Err(AppError::ModelConfigStale);
                }

                let enabled_models: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM llm_models
                     WHERE tenant_id = $1 AND provider_id = $2 AND enabled = TRUE",
                )
                .bind(&tid)
                .bind(&pid)
                .fetch_one(&mut **tx)
                .await?;

                let next_enabled = req.enabled.unwrap_or(cur.enabled);
                if cur.enabled && !next_enabled && enabled_models.0 > 0 {
                    return Err(AppError::ModelInUse(format!(
                        "provider still has {} enabled model(s); migrate and disable them first",
                        enabled_models.0
                    )));
                }

                let next_name = req
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or(cur.name);
                let url_changed = new_url
                    .as_deref()
                    .map(|u| u != cur.base_url)
                    .unwrap_or(false);
                let next_url = new_url.unwrap_or(cur.base_url);
                let next_ver = cur.config_version + 1;
                let next_check = if url_changed {
                    json!({ "status": "pending_recheck" })
                } else {
                    cur.last_check
                };

                sqlx::query(
                    "UPDATE llm_provider_configs
                     SET name = $3, base_url = $4, enabled = $5, config_version = $6,
                         last_check = $7, updated_at = $8
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&next_name)
                .bind(&next_url)
                .bind(next_enabled)
                .bind(next_ver)
                .bind(&next_check)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: None,
                        actor_id: &uid,
                        actor_type: "user",
                        action: "llm_provider.updated",
                        target_type: "llm_provider",
                        target_id: &pid,
                        detail: json!({
                            "enabled": next_enabled,
                            "url_changed": url_changed,
                            "config_version": next_ver
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(LlmProviderDto {
                    etag: format_version_etag("provider", &pid, next_ver),
                    id: pid,
                    name: next_name,
                    provider_type: cur.provider_type,
                    access_mode: cur.access_mode,
                    base_url: next_url,
                    key_present: cur.api_key_encrypted.is_some() && cur.revoked_at.is_none(),
                    revoked_at: cur.revoked_at,
                    config_version: next_ver,
                    last_check: next_check,
                    enabled: next_enabled,
                    enabled_model_count: enabled_models.0,
                    updated_at: now,
                })
            })
        })
        .await
    }

    /// 以固定合成样本探测供应商连通性（绝不传业务数据、绝不暴露密钥或上游原始错误体）。
    pub async fn check_provider(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        provider_id: &str,
    ) -> Result<LlmCheckDto, AppError> {
        let (tid, uid) = self.require_tenant_admin(actor, tenant_id).await?;
        let scope = TenantScope::tenant_only(tid.clone());
        let pid = provider_id.to_string();

        #[derive(sqlx::FromRow)]
        struct ProviderProbeTarget {
            provider_type: String,
            base_url: String,
            api_key_encrypted: Option<String>,
            revoked_at: Option<DateTime<Utc>>,
            config_version: i64,
        }

        let target = run_in_tenant_tx(&self.pool, &scope, {
            let tid = tid.clone();
            let pid = pid.clone();
            move |tx| {
                Box::pin(async move {
                    let row: Option<ProviderProbeTarget> = sqlx::query_as(
                        "SELECT provider_type, base_url, api_key_encrypted, revoked_at, config_version
                         FROM llm_provider_configs
                         WHERE tenant_id = $1 AND id = $2",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .fetch_optional(&mut **tx)
                    .await?;
                    row.ok_or(AppError::NotFound)
                })
            }
        })
        .await?;
        let ProviderProbeTarget {
            provider_type,
            base_url,
            api_key_encrypted: key_enc,
            revoked_at,
            config_version: cfg_ver,
        } = target;

        let outcome = if revoked_at.is_some() {
            ProbeOutcome {
                ok: false,
                reason_code: Some("CREDENTIAL_REVOKED".to_string()),
                latency_ms: 0,
            }
        } else {
            let decrypted = match key_enc {
                Some(ref enc) => Some(self.cipher.decrypt(enc)?),
                None => None,
            };
            self.prober
                .probe_provider(&provider_type, &base_url, decrypted.as_deref())
                .await
        };

        let check_id = format!("lchk_{}", ulid::Ulid::generate());
        let status_str = if outcome.ok { "succeeded" } else { "failed" };
        let checked_at = self.clock.now();
        let last_check = json!({
            "check_id": check_id,
            "status": status_str,
            "reason_code": outcome.reason_code,
            "latency_ms": outcome.latency_ms,
            "checked_at": checked_at,
        });

        let tid_save = tid.clone();
        let pid_save = pid.clone();
        let chk_save = check_id.clone();
        let reason_save = outcome.reason_code.clone();
        let latency = outcome.latency_ms;

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "INSERT INTO llm_connection_checks
                        (id, tenant_id, target_kind, target_id, target_config_version, status,
                         reason_code, latency_ms, checked_at, created_by, created_at)
                     VALUES ($1, $2, 'provider', $3, $4, $5, $6, $7, $8, $9, $8)",
                )
                .bind(&chk_save)
                .bind(&tid_save)
                .bind(&pid_save)
                .bind(cfg_ver)
                .bind(status_str)
                .bind(&reason_save)
                .bind(latency)
                .bind(checked_at)
                .bind(&uid)
                .execute(&mut **tx)
                .await?;

                sqlx::query(
                    "UPDATE llm_provider_configs
                     SET last_check = $3, updated_at = $4
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid_save)
                .bind(&pid_save)
                .bind(&last_check)
                .bind(checked_at)
                .execute(&mut **tx)
                .await?;
                Ok(())
            })
        })
        .await?;

        Ok(LlmCheckDto {
            id: check_id,
            target_kind: "provider".to_string(),
            target_id: pid,
            target_config_version: cfg_ver,
            status: status_str.to_string(),
            reason_code: outcome.reason_code,
            latency_ms: Some(outcome.latency_ms),
            checked_at: Some(checked_at),
        })
    }

    /// 自动从供应商 `/v1/models` 拉取模型清单，并依据网关端点声明与模型族规则智能推断能力标签与向量参数。
    pub async fn discover_provider_models(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        provider_id: &str,
    ) -> Result<DiscoverProviderModelsDto, AppError> {
        let (tid, _uid) = self.require_tenant_admin(actor, tenant_id).await?;
        let scope = TenantScope::tenant_only(tid.clone());
        let pid = provider_id.to_string();

        #[derive(sqlx::FromRow)]
        struct ProviderDiscoverTarget {
            name: String,
            provider_type: String,
            base_url: String,
            api_key_encrypted: Option<String>,
            revoked_at: Option<DateTime<Utc>>,
        }

        let (target, existing_ids): (ProviderDiscoverTarget, BTreeSet<String>) =
            run_in_tenant_tx(&self.pool, &scope, {
                let tid = tid.clone();
                let pid = pid.clone();
                move |tx| {
                    Box::pin(async move {
                        let row: Option<ProviderDiscoverTarget> = sqlx::query_as(
                            "SELECT name, provider_type, base_url, api_key_encrypted, revoked_at
                             FROM llm_provider_configs
                             WHERE tenant_id = $1 AND id = $2",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .fetch_optional(&mut **tx)
                        .await?;
                        let Some(target) = row else {
                            return Err(AppError::NotFound);
                        };
                        let existing: Vec<(String,)> = sqlx::query_as(
                            "SELECT upstream_model_id
                             FROM llm_models
                             WHERE tenant_id = $1 AND provider_id = $2",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .fetch_all(&mut **tx)
                        .await?;
                        let set = existing.into_iter().map(|r| r.0).collect();
                        Ok((target, set))
                    })
                }
            })
            .await?;

        if target.revoked_at.is_some() {
            return Err(AppError::Conflict(
                "供应商凭据已被吊销，请先轮换凭据后再拉取模型列表".to_string(),
            ));
        }

        let decrypted = match target.api_key_encrypted {
            Some(ref enc) => Some(self.cipher.decrypt(enc)?),
            None => None,
        };

        let started = Instant::now();
        let base = target.base_url.trim_end_matches('/');
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| AppError::ServiceUnavailable("failed to build http client".to_string()))?;

        let req = provider_list_request(&http, &target.provider_type, base, decrypted.as_deref());
        let resp = req.send().await.map_err(|_| {
            AppError::ServiceUnavailable("无法连接供应商模型列表接口（网络错误或超时）".to_string())
        })?;
        let status = resp.status();
        let latency_ms = started.elapsed().as_millis().min(i32::MAX as u128) as i32;
        if !status.is_success() {
            return Err(AppError::ServiceUnavailable(format!(
                "供应商模型列表接口返回 HTTP {}（请确认 API Key 与地址有效）",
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

        let parsed: UpstreamModelList = resp.json().await.map_err(|_| {
            AppError::ServiceUnavailable("供应商返回的模型列表不是合法 JSON".to_string())
        })?;

        let is_gemini = matches!(target.provider_type.as_str(), "google_gemini" | "gemini");
        let mut items: Vec<DiscoveredModelItemDto> = parsed
            .data
            .into_iter()
            .chain(parsed.models)
            .filter_map(|m| {
                let id = if m.id.trim().is_empty() {
                    m.name.trim()
                } else {
                    m.id.trim()
                };
                let id = if is_gemini {
                    id.strip_prefix("models/").unwrap_or(id)
                } else {
                    id
                };
                if id.is_empty() {
                    return None;
                }
                let id = id.to_string();
                let already_added = existing_ids.contains(&id);
                Some(classify_discovered_model(
                    id,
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
        Ok(DiscoverProviderModelsDto {
            provider_id: pid,
            provider_name: target.name,
            fetched_count,
            latency_ms,
            items,
        })
    }

    /// 09 专册 §2 & §4：先以合成探针验证新凭证，验通后原子替换；失败绝不破坏旧生效凭证。
    pub async fn rotate_provider_credential(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        provider_id: &str,
        if_match: &str,
        req: RotateCredentialRequest,
    ) -> Result<LlmProviderDto, AppError> {
        let (tid, uid) = self.require_tenant_admin(actor, tenant_id).await?;
        let expected_ver = parse_version_etag(if_match, "provider", provider_id)
            .ok_or(AppError::ModelConfigStale)?;
        let new_secret = req.credential.trim();
        if new_secret.is_empty() {
            return Err(AppError::BadRequest("credential is required".to_string()));
        }

        let scope = TenantScope::tenant_only(tid.clone());
        let (provider_type, base_url, cur_ver): (String, String, i64) =
            run_in_tenant_tx(&self.pool, &scope, {
                let tid = tid.clone();
                let pid = provider_id.to_string();
                move |tx| {
                    Box::pin(async move {
                        let row: Option<(String, String, i64)> = sqlx::query_as(
                            "SELECT provider_type, base_url, config_version
                         FROM llm_provider_configs
                         WHERE tenant_id = $1 AND id = $2",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .fetch_optional(&mut **tx)
                        .await?;
                        row.ok_or(AppError::NotFound)
                    })
                }
            })
            .await?;
        if cur_ver != expected_ver {
            return Err(AppError::ModelConfigStale);
        }

        // 事务外先验证新凭证连通性；失败立即返回错误，旧凭证原封不动
        let probe = self
            .prober
            .probe_provider(&provider_type, &base_url, Some(new_secret))
            .await;
        if !probe.ok {
            return Err(AppError::ModelNotVerified(format!(
                "new credential failed connectivity verification ({}); existing credential kept intact",
                probe.reason_code.as_deref().unwrap_or("UPSTREAM_ERROR")
            )));
        }

        let new_enc = self.cipher.encrypt(new_secret)?;
        let now = self.clock.now();
        let pid = provider_id.to_string();
        let check_json = json!({
            "status": "succeeded",
            "latency_ms": probe.latency_ms,
            "checked_at": now
        });

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct Row {
                    name: String,
                    provider_type: String,
                    access_mode: String,
                    base_url: String,
                    config_version: i64,
                    enabled: bool,
                }
                let row: Option<Row> = sqlx::query_as(
                    "SELECT name, provider_type, access_mode, base_url, config_version, enabled
                     FROM llm_provider_configs
                     WHERE tenant_id = $1 AND id = $2
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&pid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(cur) = row else {
                    return Err(AppError::NotFound);
                };
                if cur.config_version != expected_ver {
                    return Err(AppError::ModelConfigStale);
                }

                let next_ver = cur.config_version + 1;
                sqlx::query(
                    "UPDATE llm_provider_configs
                     SET api_key_encrypted = $3, revoked_at = NULL, config_version = $4,
                         last_check = $5, updated_at = $6
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&new_enc)
                .bind(next_ver)
                .bind(&check_json)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                let enabled_models: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM llm_models
                     WHERE tenant_id = $1 AND provider_id = $2 AND enabled = TRUE",
                )
                .bind(&tid)
                .bind(&pid)
                .fetch_one(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: None,
                        actor_id: &uid,
                        actor_type: "user",
                        action: "llm_provider.credential_rotated",
                        target_type: "llm_provider",
                        target_id: &pid,
                        detail: json!({ "config_version": next_ver }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(LlmProviderDto {
                    etag: format_version_etag("provider", &pid, next_ver),
                    id: pid,
                    name: cur.name,
                    provider_type: cur.provider_type,
                    access_mode: cur.access_mode,
                    base_url: cur.base_url,
                    key_present: true,
                    revoked_at: None,
                    config_version: next_ver,
                    last_check: check_json,
                    enabled: cur.enabled,
                    enabled_model_count: enabled_models.0,
                    updated_at: now,
                })
            })
        })
        .await
    }

    /// 09 专册 §3：紧急密钥吊销独立于普通停用，立即清除加密密钥并停用连接，对所有新调用即刻生效。
    pub async fn revoke_provider_credential(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        provider_id: &str,
        if_match: &str,
    ) -> Result<LlmProviderDto, AppError> {
        let (tid, uid) = self.require_tenant_admin(actor, tenant_id).await?;
        let expected_ver = parse_version_etag(if_match, "provider", provider_id)
            .ok_or(AppError::ModelConfigStale)?;
        let now = self.clock.now();
        let scope = TenantScope::tenant_only(tid.clone());
        let pid = provider_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct Row {
                    name: String,
                    provider_type: String,
                    access_mode: String,
                    base_url: String,
                    config_version: i64,
                }
                let row: Option<Row> = sqlx::query_as(
                    "SELECT name, provider_type, access_mode, base_url, config_version
                     FROM llm_provider_configs
                     WHERE tenant_id = $1 AND id = $2
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&pid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(cur) = row else {
                    return Err(AppError::NotFound);
                };
                if cur.config_version != expected_ver {
                    return Err(AppError::ModelConfigStale);
                }

                let next_ver = cur.config_version + 1;
                let check_json = json!({
                    "status": "failed",
                    "reason_code": "CREDENTIAL_REVOKED",
                    "checked_at": now
                });
                sqlx::query(
                    "UPDATE llm_provider_configs
                     SET api_key_encrypted = NULL,
                         revoked_at = $3,
                         enabled = FALSE,
                         config_version = $4,
                         last_check = $5,
                         updated_at = $3
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(now)
                .bind(next_ver)
                .bind(&check_json)
                .execute(&mut **tx)
                .await?;

                let enabled_models: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM llm_models
                     WHERE tenant_id = $1 AND provider_id = $2 AND enabled = TRUE",
                )
                .bind(&tid)
                .bind(&pid)
                .fetch_one(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: None,
                        actor_id: &uid,
                        actor_type: "user",
                        action: "llm_provider.credential_revoked",
                        target_type: "llm_provider",
                        target_id: &pid,
                        detail: json!({ "config_version": next_ver, "emergency": true }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(LlmProviderDto {
                    etag: format_version_etag("provider", &pid, next_ver),
                    id: pid,
                    name: cur.name,
                    provider_type: cur.provider_type,
                    access_mode: cur.access_mode,
                    base_url: cur.base_url,
                    key_present: false,
                    revoked_at: Some(now),
                    config_version: next_ver,
                    last_check: check_json,
                    enabled: false,
                    enabled_model_count: enabled_models.0,
                    updated_at: now,
                })
            })
        })
        .await
    }

    pub async fn list_models(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
    ) -> Result<Vec<LlmModelDto>, AppError> {
        let (tid, _) = self.require_tenant_admin(actor, tenant_id).await?;
        let scope = TenantScope::tenant_only(tid.clone());

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let routing_row: Option<(Value,)> =
                    sqlx::query_as("SELECT routes FROM llm_routing WHERE tenant_id = $1")
                        .bind(&tid)
                        .fetch_optional(&mut **tx)
                        .await?;
                let routes: Vec<RouteEntry> = routing_row
                    .and_then(|(v,)| serde_json::from_value(v).ok())
                    .unwrap_or_default();

                #[derive(sqlx::FromRow)]
                struct Row {
                    id: String,
                    provider_id: String,
                    provider_name: String,
                    upstream_model_id: String,
                    display_name: String,
                    capabilities: Value,
                    scope: String,
                    project_ids: Value,
                    embedding_dimensions: Option<i32>,
                    embedding_space_id: Option<String>,
                    config_version: i64,
                    verified_version: Option<i64>,
                    last_check: Value,
                    enabled: bool,
                    agent_reference_count: i64,
                    updated_at: DateTime<Utc>,
                }

                let rows: Vec<Row> = sqlx::query_as(
                    "SELECT m.id, m.provider_id, p.name AS provider_name, m.upstream_model_id,
                            m.display_name, m.capabilities, m.scope, m.project_ids,
                            m.embedding_dimensions, m.embedding_space_id, m.config_version,
                            m.verified_version, m.last_check, m.enabled, m.updated_at,
                            (SELECT COUNT(*) FROM agents a
                             WHERE a.tenant_id = m.tenant_id AND a.enabled = TRUE
                               AND (a.primary_model_id = m.id OR a.fallback_model_id = m.id)) AS agent_reference_count
                     FROM llm_models m
                     JOIN llm_provider_configs p
                       ON p.tenant_id = m.tenant_id AND p.id = m.provider_id
                     WHERE m.tenant_id = $1
                     ORDER BY m.created_at DESC",
                )
                .bind(&tid)
                .fetch_all(&mut **tx)
                .await?;

                Ok(rows
                    .into_iter()
                    .map(|r| {
                        let caps: Vec<String> =
                            serde_json::from_value(r.capabilities).unwrap_or_default();
                        let pids: Vec<String> =
                            serde_json::from_value(r.project_ids).unwrap_or_default();
                        let route_refs: Vec<String> = routes
                            .iter()
                            .filter(|rt| {
                                rt.primary_model_id.as_deref() == Some(r.id.as_str())
                                    || rt.fallback_model_id.as_deref() == Some(r.id.as_str())
                            })
                            .map(|rt| rt.profile.clone())
                            .collect();
                        let is_verified = r.verified_version == Some(r.config_version);
                        LlmModelDto {
                            etag: format_version_etag("model", &r.id, r.config_version),
                            id: r.id,
                            provider_id: r.provider_id,
                            provider_name: r.provider_name,
                            upstream_model_id: r.upstream_model_id,
                            display_name: r.display_name,
                            capabilities: caps,
                            scope: r.scope,
                            project_ids: pids,
                            embedding_dimensions: r.embedding_dimensions,
                            embedding_space_id: r.embedding_space_id,
                            config_version: r.config_version,
                            verified_version: r.verified_version,
                            is_verified_current: is_verified,
                            last_check: r.last_check,
                            enabled: r.enabled,
                            route_references: route_refs,
                            agent_reference_count: r.agent_reference_count,
                            updated_at: r.updated_at,
                        }
                    })
                    .collect())
            })
        })
        .await
    }

    pub async fn create_model(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        req: CreateModelRequest,
    ) -> Result<LlmModelDto, AppError> {
        let (tid, uid) = self.require_tenant_admin(actor, tenant_id).await?;
        let upstream_id = req.upstream_model_id.trim().to_string();
        let display_name = req.display_name.trim().to_string();
        if upstream_id.is_empty() || display_name.is_empty() || req.capabilities.is_empty() {
            return Err(AppError::BadRequest(
                "upstream_model_id, display_name, and non-empty capabilities are required"
                    .to_string(),
            ));
        }

        let mut caps_set = BTreeSet::new();
        for c in &req.capabilities {
            let norm = c.trim().to_ascii_lowercase();
            if !is_valid_capability(&norm) {
                return Err(AppError::ModelCapabilityMismatch(format!(
                    "unsupported capability '{norm}'"
                )));
            }
            caps_set.insert(norm);
        }
        let capabilities: Vec<String> = caps_set.into_iter().collect();

        if !matches!(req.scope.as_str(), "tenant" | "projects") {
            return Err(AppError::BadRequest(
                "scope must be 'tenant' or 'projects'".to_string(),
            ));
        }
        let project_ids: Vec<String> = if req.scope == "projects" {
            let dedup: BTreeSet<String> = req
                .project_ids
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if dedup.is_empty() {
                return Err(AppError::BadRequest(
                    "project_ids cannot be empty when scope='projects'".to_string(),
                ));
            }
            dedup.into_iter().collect()
        } else {
            Vec::new()
        };

        if capabilities.iter().any(|c| c == "embedding")
            && req.embedding_dimensions.unwrap_or(0) <= 0
        {
            return Err(AppError::ModelCapabilityMismatch(
                "embedding capability requires positive embedding_dimensions".to_string(),
            ));
        }

        let now = self.clock.now();
        let id = format!("mdl_{}", ulid::Ulid::generate());
        let scope = TenantScope::tenant_only(tid.clone());
        let id_db = id.clone();
        let prov_id = req.provider_id.trim().to_string();
        let up_db = upstream_id.clone();
        let dn_db = display_name.clone();
        let caps_db = capabilities.clone();
        let sc_db = req.scope.clone();
        let pids_db = project_ids.clone();
        let emb_dim = req.embedding_dimensions;
        let emb_space = req.embedding_space_id.clone();

        let provider_name = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let prov: Option<(String,)> = sqlx::query_as(
                    "SELECT name FROM llm_provider_configs WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&prov_id)
                .fetch_optional(&mut **tx)
                .await?;
                let Some((prov_name,)) = prov else {
                    return Err(AppError::NotFound);
                };

                sqlx::query(
                    "INSERT INTO llm_models
                        (id, tenant_id, provider_id, upstream_model_id, display_name, capabilities,
                         scope, project_ids, embedding_dimensions, embedding_space_id,
                         config_version, verified_version, last_check, enabled, created_at, updated_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 1, NULL, '{}'::jsonb, FALSE, $11, $11)",
                )
                .bind(&id_db)
                .bind(&tid)
                .bind(&prov_id)
                .bind(&up_db)
                .bind(&dn_db)
                .bind(json!(caps_db))
                .bind(&sc_db)
                .bind(json!(pids_db))
                .bind(emb_dim)
                .bind(&emb_space)
                .bind(now)
                .execute(&mut **tx)
                .await
                .map_err(|e| match &e {
                    sqlx::Error::Database(db_err)
                        if db_err.code().as_deref() == Some("23505") =>
                    {
                        AppError::Conflict(
                            "upstream_model_id already exists under this provider".to_string(),
                        )
                    }
                    _ => AppError::from(e),
                })?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: None,
                        actor_id: &uid,
                        actor_type: "user",
                        action: "llm_model.created",
                        target_type: "llm_model",
                        target_id: &id_db,
                        detail: json!({
                            "provider_id": prov_id,
                            "upstream_model_id": up_db,
                            "scope": sc_db
                        }),
                        client_ip: None,
                    },
                )
                .await?;
                Ok(prov_name)
            })
        })
        .await?;

        Ok(LlmModelDto {
            etag: format_version_etag("model", &id, 1),
            id,
            provider_id: req.provider_id.trim().to_string(),
            provider_name,
            upstream_model_id: upstream_id,
            display_name,
            capabilities,
            scope: req.scope,
            project_ids,
            embedding_dimensions: req.embedding_dimensions,
            embedding_space_id: req.embedding_space_id,
            config_version: 1,
            verified_version: None,
            is_verified_current: false,
            last_check: json!({}),
            enabled: false,
            route_references: Vec::new(),
            agent_reference_count: 0,
            updated_at: now,
        })
    }

    pub async fn check_model(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        model_id: &str,
    ) -> Result<LlmCheckDto, AppError> {
        let (tid, uid) = self.require_tenant_admin(actor, tenant_id).await?;
        let scope = TenantScope::tenant_only(tid.clone());
        let mid = model_id.to_string();

        #[derive(sqlx::FromRow)]
        struct ModelProbeRow {
            provider_type: String,
            upstream_model_id: String,
            capabilities: Value,
            config_version: i64,
            base_url: String,
            api_key_encrypted: Option<String>,
            provider_enabled: bool,
            revoked_at: Option<DateTime<Utc>>,
        }

        let target = run_in_tenant_tx(&self.pool, &scope, {
            let tid = tid.clone();
            let mid = mid.clone();
            move |tx| {
                Box::pin(async move {
                    let row: Option<ModelProbeRow> = sqlx::query_as(
                        "SELECT p.provider_type, m.upstream_model_id, m.capabilities, m.config_version,
                                p.base_url, p.api_key_encrypted, p.enabled AS provider_enabled, p.revoked_at
                         FROM llm_models m
                         JOIN llm_provider_configs p
                           ON p.tenant_id = m.tenant_id AND p.id = m.provider_id
                         WHERE m.tenant_id = $1 AND m.id = $2",
                    )
                    .bind(&tid)
                    .bind(&mid)
                    .fetch_optional(&mut **tx)
                    .await?;
                    row.ok_or(AppError::NotFound)
                })
            }
        })
        .await?;

        let caps: Vec<String> = serde_json::from_value(target.capabilities).unwrap_or_default();
        let outcome = if target.revoked_at.is_some() || !target.provider_enabled {
            ProbeOutcome {
                ok: false,
                reason_code: Some("PROVIDER_DISABLED_OR_REVOKED".to_string()),
                latency_ms: 0,
            }
        } else {
            let decrypted = match target.api_key_encrypted {
                Some(ref enc) => Some(self.cipher.decrypt(enc)?),
                None => None,
            };
            self.prober
                .probe_model(
                    &target.provider_type,
                    &target.base_url,
                    decrypted.as_deref(),
                    &target.upstream_model_id,
                    &caps,
                )
                .await
        };

        let check_id = format!("lchk_{}", ulid::Ulid::generate());
        let status_str = if outcome.ok { "succeeded" } else { "failed" };
        let checked_at = self.clock.now();
        let last_check = json!({
            "check_id": check_id,
            "status": status_str,
            "reason_code": outcome.reason_code,
            "latency_ms": outcome.latency_ms,
            "checked_at": checked_at,
        });

        let tid_save = tid.clone();
        let mid_save = mid.clone();
        let chk_save = check_id.clone();
        let reason_save = outcome.reason_code.clone();
        let latency = outcome.latency_ms;
        let cfg_ver = target.config_version;
        let ok_flag = outcome.ok;

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "INSERT INTO llm_connection_checks
                        (id, tenant_id, target_kind, target_id, target_config_version, status,
                         reason_code, latency_ms, checked_at, created_by, created_at)
                     VALUES ($1, $2, 'model', $3, $4, $5, $6, $7, $8, $9, $8)",
                )
                .bind(&chk_save)
                .bind(&tid_save)
                .bind(&mid_save)
                .bind(cfg_ver)
                .bind(status_str)
                .bind(&reason_save)
                .bind(latency)
                .bind(checked_at)
                .bind(&uid)
                .execute(&mut **tx)
                .await?;

                if ok_flag {
                    sqlx::query(
                        "UPDATE llm_models
                         SET verified_version = config_version, last_check = $3, updated_at = $4
                         WHERE tenant_id = $1 AND id = $2 AND config_version = $5",
                    )
                    .bind(&tid_save)
                    .bind(&mid_save)
                    .bind(&last_check)
                    .bind(checked_at)
                    .bind(cfg_ver)
                    .execute(&mut **tx)
                    .await?;
                } else {
                    sqlx::query(
                        "UPDATE llm_models
                         SET last_check = $3, updated_at = $4
                         WHERE tenant_id = $1 AND id = $2",
                    )
                    .bind(&tid_save)
                    .bind(&mid_save)
                    .bind(&last_check)
                    .bind(checked_at)
                    .execute(&mut **tx)
                    .await?;
                }
                Ok(())
            })
        })
        .await?;

        Ok(LlmCheckDto {
            id: check_id,
            target_kind: "model".to_string(),
            target_id: mid,
            target_config_version: cfg_ver,
            status: status_str.to_string(),
            reason_code: outcome.reason_code,
            latency_ms: Some(outcome.latency_ms),
            checked_at: Some(checked_at),
        })
    }

    pub async fn get_check(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        check_id: &str,
    ) -> Result<LlmCheckDto, AppError> {
        let (tid, _) = self.require_tenant_admin(actor, tenant_id).await?;
        let scope = TenantScope::tenant_only(tid.clone());
        let cid = check_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let row: Option<LlmCheckDto> = sqlx::query_as(
                    "SELECT id, target_kind, target_id, target_config_version, status,
                            reason_code, latency_ms, checked_at
                     FROM llm_connection_checks
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&cid)
                .fetch_optional(&mut **tx)
                .await?;
                row.ok_or(AppError::NotFound)
            })
        })
        .await
    }

    /// 09 专册 §3：
    /// - 仅改 `display_name` 不使 `verified_version` 失效；
    /// - 启用要求当前 `config_version` 已验证通过且所属供应商未被吊销/停用；
    /// - 停用已被默认路由或启用 Agent 引用的模型返回 `409 MODEL_IN_USE`。
    pub async fn patch_model(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        model_id: &str,
        if_match: &str,
        req: PatchModelRequest,
    ) -> Result<LlmModelDto, AppError> {
        let (tid, uid) = self.require_tenant_admin(actor, tenant_id).await?;
        let expected_ver =
            parse_version_etag(if_match, "model", model_id).ok_or(AppError::ModelConfigStale)?;
        let now = self.clock.now();
        let scope = TenantScope::tenant_only(tid.clone());
        let mid = model_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct Row {
                    provider_id: String,
                    provider_name: String,
                    provider_enabled: bool,
                    provider_revoked_at: Option<DateTime<Utc>>,
                    upstream_model_id: String,
                    display_name: String,
                    capabilities: Value,
                    scope: String,
                    project_ids: Value,
                    embedding_dimensions: Option<i32>,
                    embedding_space_id: Option<String>,
                    config_version: i64,
                    verified_version: Option<i64>,
                    last_check: Value,
                    enabled: bool,
                }
                let row: Option<Row> = sqlx::query_as(
                    "SELECT m.provider_id, p.name AS provider_name, p.enabled AS provider_enabled,
                            p.revoked_at AS provider_revoked_at, m.upstream_model_id, m.display_name,
                            m.capabilities, m.scope, m.project_ids, m.embedding_dimensions,
                            m.embedding_space_id, m.config_version, m.verified_version,
                            m.last_check, m.enabled
                     FROM llm_models m
                     JOIN llm_provider_configs p
                       ON p.tenant_id = m.tenant_id AND p.id = m.provider_id
                     WHERE m.tenant_id = $1 AND m.id = $2
                     FOR UPDATE OF m",
                )
                .bind(&tid)
                .bind(&mid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(cur) = row else {
                    return Err(AppError::NotFound);
                };
                if cur.config_version != expected_ver {
                    return Err(AppError::ModelConfigStale);
                }

                let routing_row: Option<(Value,)> =
                    sqlx::query_as("SELECT routes FROM llm_routing WHERE tenant_id = $1")
                        .bind(&tid)
                        .fetch_optional(&mut **tx)
                        .await?;
                let routes: Vec<RouteEntry> = routing_row
                    .and_then(|(v,)| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                let route_refs: Vec<String> = routes
                    .iter()
                    .filter(|rt| {
                        rt.primary_model_id.as_deref() == Some(mid.as_str())
                            || rt.fallback_model_id.as_deref() == Some(mid.as_str())
                    })
                    .map(|rt| rt.profile.clone())
                    .collect();

                let agent_refs: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM agents
                     WHERE tenant_id = $1 AND enabled = TRUE
                       AND (primary_model_id = $2 OR fallback_model_id = $2)",
                )
                .bind(&tid)
                .bind(&mid)
                .fetch_one(&mut **tx)
                .await?;

                let cur_caps: Vec<String> =
                    serde_json::from_value(cur.capabilities).unwrap_or_default();
                let cur_pids: Vec<String> =
                    serde_json::from_value(cur.project_ids).unwrap_or_default();

                let next_display = req
                    .display_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or(cur.display_name);

                let (next_caps, caps_changed) = match req.capabilities {
                    Some(raw_caps) => {
                        let mut set = BTreeSet::new();
                        for c in raw_caps {
                            let norm = c.trim().to_ascii_lowercase();
                            if !is_valid_capability(&norm) {
                                return Err(AppError::ModelCapabilityMismatch(format!(
                                    "unsupported capability '{norm}'"
                                )));
                            }
                            set.insert(norm);
                        }
                        if set.is_empty() {
                            return Err(AppError::BadRequest(
                                "capabilities cannot be empty".to_string(),
                            ));
                        }
                        let v: Vec<String> = set.into_iter().collect();
                        let changed = v != cur_caps;
                        (v, changed)
                    }
                    None => (cur_caps, false),
                };

                let next_scope = req.scope.unwrap_or(cur.scope.clone());
                if !matches!(next_scope.as_str(), "tenant" | "projects") {
                    return Err(AppError::BadRequest(
                        "scope must be 'tenant' or 'projects'".to_string(),
                    ));
                }
                let next_pids = if next_scope == "projects" {
                    let list = req.project_ids.unwrap_or(cur_pids);
                    if list.is_empty() {
                        return Err(AppError::BadRequest(
                            "project_ids cannot be empty when scope='projects'".to_string(),
                        ));
                    }
                    list
                } else {
                    Vec::new()
                };

                if next_scope == "projects" && !route_refs.is_empty() {
                    return Err(AppError::ModelInUse(format!(
                        "model is referenced by tenant default route(s): {}",
                        route_refs.join(", ")
                    )));
                }

                let next_enabled = req.enabled.unwrap_or(cur.enabled);
                if cur.enabled && !next_enabled && (!route_refs.is_empty() || agent_refs.0 > 0) {
                    return Err(AppError::ModelInUse(format!(
                        "model is referenced by default routes {:?} and {} active agent(s); migrate references before disabling",
                        route_refs, agent_refs.0
                    )));
                }

                // 改变能力需要重新验证；仅改显示名称不使验证失效
                let next_ver = cur.config_version + 1;
                let next_verified_ver = if caps_changed {
                    None
                } else if cur.verified_version == Some(cur.config_version) {
                    Some(next_ver)
                } else {
                    cur.verified_version
                };

                if next_enabled {
                    if !cur.provider_enabled || cur.provider_revoked_at.is_some() {
                        return Err(AppError::ModelNotVerified(
                            "cannot enable model while its provider is disabled or revoked"
                                .to_string(),
                        ));
                    }
                    if next_verified_ver != Some(next_ver) {
                        return Err(AppError::ModelNotVerified(
                            "model must pass capability verification before enabling".to_string(),
                        ));
                    }
                }

                sqlx::query(
                    "UPDATE llm_models
                     SET display_name = $3, capabilities = $4, scope = $5, project_ids = $6,
                         enabled = $7, config_version = $8, verified_version = $9, updated_at = $10
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&mid)
                .bind(&next_display)
                .bind(json!(next_caps))
                .bind(&next_scope)
                .bind(json!(next_pids))
                .bind(next_enabled)
                .bind(next_ver)
                .bind(next_verified_ver)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: None,
                        actor_id: &uid,
                        actor_type: "user",
                        action: "llm_model.updated",
                        target_type: "llm_model",
                        target_id: &mid,
                        detail: json!({
                            "enabled": next_enabled,
                            "scope": next_scope,
                            "caps_changed": caps_changed,
                            "config_version": next_ver
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(LlmModelDto {
                    etag: format_version_etag("model", &mid, next_ver),
                    id: mid,
                    provider_id: cur.provider_id,
                    provider_name: cur.provider_name,
                    upstream_model_id: cur.upstream_model_id,
                    display_name: next_display,
                    capabilities: next_caps,
                    scope: next_scope,
                    project_ids: next_pids,
                    embedding_dimensions: cur.embedding_dimensions,
                    embedding_space_id: cur.embedding_space_id,
                    config_version: next_ver,
                    verified_version: next_verified_ver,
                    is_verified_current: next_verified_ver == Some(next_ver),
                    last_check: cur.last_check,
                    enabled: next_enabled,
                    route_references: route_refs,
                    agent_reference_count: agent_refs.0,
                    updated_at: now,
                })
            })
        })
        .await
    }

    pub async fn get_routing(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
    ) -> Result<LlmRoutingDto, AppError> {
        let (tid, _) = self.require_tenant_admin(actor, tenant_id).await?;
        let scope = TenantScope::tenant_only(tid.clone());

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let row: Option<(i64, Value, DateTime<Utc>)> = sqlx::query_as(
                    "SELECT version, routes, updated_at FROM llm_routing WHERE tenant_id = $1",
                )
                .bind(&tid)
                .fetch_optional(&mut **tx)
                .await?;

                match row {
                    Some((version, routes_val, updated_at)) => {
                        let stored: Vec<RouteEntry> =
                            serde_json::from_value(routes_val).unwrap_or_default();
                        let by_profile: HashMap<String, RouteEntry> =
                            stored.into_iter().map(|r| (r.profile.clone(), r)).collect();
                        let routes = VALID_PROFILES
                            .iter()
                            .map(|p| {
                                by_profile.get(*p).cloned().unwrap_or(RouteEntry {
                                    profile: (*p).to_string(),
                                    primary_model_id: None,
                                    fallback_model_id: None,
                                })
                            })
                            .collect();
                        Ok(LlmRoutingDto {
                            etag: format_version_etag("routing", &tid, version),
                            version,
                            routes,
                            updated_at: Some(updated_at),
                        })
                    }
                    None => Ok(LlmRoutingDto {
                        etag: format_version_etag("routing", &tid, 0),
                        version: 0,
                        routes: default_empty_routes(),
                        updated_at: None,
                    }),
                }
            })
        })
        .await
    }

    /// 09 专册 §2-§4：整组校验六类工作负载路由并带 `If-Match` 原子发布。
    /// - 同一主备报错；待验证/停用/项目限定模型不可作为租户全局默认；能力不兼容或向量空间不一致报错。
    pub async fn put_routing(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        if_match: &str,
        req: UpdateRoutingRequest,
    ) -> Result<LlmRoutingDto, AppError> {
        let (tid, uid) = self.require_tenant_admin(actor, tenant_id).await?;
        let expected_ver =
            parse_version_etag(if_match, "routing", &tid).ok_or(AppError::ModelConfigStale)?;
        let now = self.clock.now();
        let scope = TenantScope::tenant_only(tid.clone());

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let current_row: Option<(i64,)> = sqlx::query_as(
                    "SELECT version FROM llm_routing WHERE tenant_id = $1 FOR UPDATE",
                )
                .bind(&tid)
                .fetch_optional(&mut **tx)
                .await?;
                let cur_ver = current_row.map(|(v,)| v).unwrap_or(0);
                if cur_ver != expected_ver {
                    return Err(AppError::ModelConfigStale);
                }

                #[derive(sqlx::FromRow)]
                struct ModelMeta {
                    id: String,
                    capabilities: Value,
                    scope: String,
                    embedding_dimensions: Option<i32>,
                    embedding_space_id: Option<String>,
                    config_version: i64,
                    verified_version: Option<i64>,
                    enabled: bool,
                    provider_enabled: bool,
                    provider_revoked_at: Option<DateTime<Utc>>,
                }

                let all_models: Vec<ModelMeta> = sqlx::query_as(
                    "SELECT m.id, m.capabilities, m.scope, m.embedding_dimensions,
                            m.embedding_space_id, m.config_version, m.verified_version, m.enabled,
                            p.enabled AS provider_enabled, p.revoked_at AS provider_revoked_at
                     FROM llm_models m
                     JOIN llm_provider_configs p
                       ON p.tenant_id = m.tenant_id AND p.id = m.provider_id
                     WHERE m.tenant_id = $1",
                )
                .bind(&tid)
                .fetch_all(&mut **tx)
                .await?;
                let model_map: HashMap<String, ModelMeta> =
                    all_models.into_iter().map(|m| (m.id.clone(), m)).collect();

                let mut seen_profiles = BTreeSet::new();
                let mut normalized_by_profile: HashMap<String, RouteEntry> = HashMap::new();

                for entry in req.routes {
                    let Some(req_cap) = required_capability_for_profile(&entry.profile) else {
                        return Err(AppError::BadRequest(format!(
                            "unknown workload profile '{}'",
                            entry.profile
                        )));
                    };
                    if !seen_profiles.insert(entry.profile.clone()) {
                        return Err(AppError::BadRequest(format!(
                            "duplicate profile '{}'",
                            entry.profile
                        )));
                    }

                    let primary = entry
                        .primary_model_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let fallback = entry
                        .fallback_model_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);

                    if primary.is_none() && fallback.is_some() {
                        return Err(AppError::BadRequest(format!(
                            "profile '{}' cannot set fallback without primary model",
                            entry.profile
                        )));
                    }
                    if primary.is_some() && primary == fallback {
                        return Err(AppError::ModelCapabilityMismatch(format!(
                            "profile '{}' primary and fallback models cannot be the same",
                            entry.profile
                        )));
                    }

                    let validate_model = |mid: &str| -> Result<&ModelMeta, AppError> {
                        let Some(m) = model_map.get(mid) else {
                            return Err(AppError::NotFound);
                        };
                        if !m.enabled
                            || m.verified_version != Some(m.config_version)
                            || !m.provider_enabled
                            || m.provider_revoked_at.is_some()
                        {
                            return Err(AppError::ModelNotVerified(format!(
                                "model '{mid}' is not enabled, verified, or its provider is inactive"
                            )));
                        }
                        if m.scope != "tenant" {
                            return Err(AppError::ModelCapabilityMismatch(format!(
                                "project-scoped model '{mid}' cannot be used as tenant default route"
                            )));
                        }
                        let caps: Vec<String> =
                            serde_json::from_value(m.capabilities.clone()).unwrap_or_default();
                        if !caps.iter().any(|c| c == req_cap) {
                            return Err(AppError::ModelCapabilityMismatch(format!(
                                "model '{mid}' lacks required capability '{req_cap}' for profile '{}'",
                                entry.profile
                            )));
                        }
                        Ok(m)
                    };

                    if let Some(ref p_id) = primary {
                        let p_meta = validate_model(p_id)?;
                        if let Some(ref f_id) = fallback {
                            let f_meta = validate_model(f_id)?;
                            if entry.profile == "embedding"
                                && (p_meta.embedding_dimensions != f_meta.embedding_dimensions
                                    || p_meta.embedding_space_id != f_meta.embedding_space_id)
                            {
                                return Err(AppError::ModelCapabilityMismatch(
                                    "embedding primary and fallback must share the same vector dimensions and space"
                                        .to_string(),
                                ));
                            }
                        }
                    }

                    normalized_by_profile.insert(
                        entry.profile.clone(),
                        RouteEntry {
                            profile: entry.profile,
                            primary_model_id: primary,
                            fallback_model_id: fallback,
                        },
                    );
                }

                let final_routes: Vec<RouteEntry> = VALID_PROFILES
                    .iter()
                    .map(|p| {
                        normalized_by_profile.remove(*p).unwrap_or(RouteEntry {
                            profile: (*p).to_string(),
                            primary_model_id: None,
                            fallback_model_id: None,
                        })
                    })
                    .collect();

                let next_ver = cur_ver + 1;
                let routes_json = json!(final_routes);

                sqlx::query(
                    "INSERT INTO llm_routing (tenant_id, version, routes, updated_at)
                     VALUES ($1, $2, $3, $4)
                     ON CONFLICT (tenant_id)
                     DO UPDATE SET version = EXCLUDED.version, routes = EXCLUDED.routes, updated_at = EXCLUDED.updated_at",
                )
                .bind(&tid)
                .bind(next_ver)
                .bind(&routes_json)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: None,
                        actor_id: &uid,
                        actor_type: "user",
                        action: "llm_routing.published",
                        target_type: "llm_routing",
                        target_id: &tid,
                        detail: json!({ "version": next_ver }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(LlmRoutingDto {
                    etag: format_version_etag("routing", &tid, next_ver),
                    version: next_ver,
                    routes: final_routes,
                    updated_at: Some(now),
                })
            })
        })
        .await
    }

    /// 项目成员读取当前项目有权使用的已启用模型目录（不返回供应商地址、密钥状态或无权项目模型）。
    pub async fn list_hub_models_for_project(
        &self,
        actor: &ActorContext,
        project_id: &str,
        profile: Option<&str>,
    ) -> Result<HubModelCatalogDto, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let req_cap = match profile.map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) => Some(
                required_capability_for_profile(p)
                    .ok_or_else(|| AppError::BadRequest(format!("invalid profile filter '{p}'")))?,
            ),
            None => None,
        };
        let profile_owned = profile.map(|s| s.trim().to_string());
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct Row {
                    id: String,
                    display_name: String,
                    capabilities: Value,
                    scope: String,
                    project_ids: Value,
                }
                let rows: Vec<Row> = sqlx::query_as(
                    "SELECT m.id, m.display_name, m.capabilities, m.scope, m.project_ids
                     FROM llm_models m
                     JOIN llm_provider_configs p
                       ON p.tenant_id = m.tenant_id AND p.id = m.provider_id
                     WHERE m.tenant_id = $1
                       AND m.enabled = TRUE
                       AND m.verified_version = m.config_version
                       AND p.enabled = TRUE
                       AND p.revoked_at IS NULL
                     ORDER BY m.display_name ASC",
                )
                .bind(&tid)
                .fetch_all(&mut **tx)
                .await?;

                let mut models = Vec::new();
                for r in rows {
                    let allowed_project = if r.scope == "tenant" {
                        true
                    } else {
                        let pids: Vec<String> =
                            serde_json::from_value(r.project_ids).unwrap_or_default();
                        pids.iter().any(|x| x == &pid)
                    };
                    if !allowed_project {
                        continue;
                    }
                    let caps: Vec<String> =
                        serde_json::from_value(r.capabilities).unwrap_or_default();
                    if let Some(cap) = req_cap {
                        if !caps.iter().any(|c| c == cap) {
                            continue;
                        }
                    }
                    models.push(HubModelOptionDto {
                        id: r.id,
                        display_name: r.display_name,
                        capabilities: caps,
                    });
                }

                let default_route = if let Some(ref prof) = profile_owned {
                    let routing_row: Option<(Value,)> =
                        sqlx::query_as("SELECT routes FROM llm_routing WHERE tenant_id = $1")
                            .bind(&tid)
                            .fetch_optional(&mut **tx)
                            .await?;
                    routing_row
                        .and_then(|(v,)| serde_json::from_value::<Vec<RouteEntry>>(v).ok())
                        .and_then(|list| list.into_iter().find(|rt| rt.profile == *prof))
                } else {
                    None
                };

                Ok(HubModelCatalogDto {
                    models,
                    default_route,
                })
            })
        })
        .await
    }
}

/// 根据上游 `/v1/models` 返回的 `id`、`owned_by` 与 `supported_endpoint_types` 自动推断模型能力与子字段默认值。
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

    if is_embedding {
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
        // 通用对话大模型基线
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
