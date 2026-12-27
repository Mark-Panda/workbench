use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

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
use crate::modules::memories::service::MemoryService;
use crate::modules::models::domain::RouteEntry;

const VALID_AGENT_CATEGORIES: &[&str] = &["test", "ops", "dev", "prd", "general"];
const VALID_TOOL_POLICIES: &[&str] = &[
    "read_only",
    "mutating_single",
    "critical_four_eyes",
    "blocked",
];

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertAgentRequest {
    pub name: String,
    pub category: String,
    #[serde(default)]
    pub description: String,
    pub system_prompt: String,
    #[serde(default = "default_private")]
    pub visibility_scope: String,
    #[serde(default = "default_model_mode")]
    pub model_mode: String,
    #[serde(default)]
    pub primary_model_id: Option<String>,
    #[serde(default)]
    pub fallback_model_id: Option<String>,
    #[serde(default = "default_temp")]
    pub temperature: f32,
    #[serde(default)]
    pub bound_skill_ids: Vec<String>,
    #[serde(default)]
    pub bound_mcp_ids: Vec<String>,
    #[serde(default = "default_max_steps")]
    pub max_steps: i32,
    #[serde(default = "default_timeout_secs")]
    pub timeout_seconds: i32,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_private() -> String {
    "private".to_string()
}

fn default_model_mode() -> String {
    "default".to_string()
}

fn default_temp() -> f32 {
    0.1
}

fn default_max_steps() -> i32 {
    35
}

fn default_timeout_secs() -> i32 {
    1800
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentDto {
    pub id: String,
    pub project_id: Option<String>,
    pub visibility_scope: String,
    pub name: String,
    pub category: String,
    pub description: String,
    pub system_prompt: String,
    pub model_mode: String,
    pub primary_model_id: Option<String>,
    pub fallback_model_id: Option<String>,
    pub primary_model_label: String,
    pub temperature: f32,
    pub bound_skill_ids: Vec<String>,
    pub bound_mcp_ids: Vec<String>,
    pub max_steps: i32,
    pub timeout_seconds: i32,
    pub is_builtin: bool,
    pub version: i32,
    pub enabled: bool,
    pub created_by: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DebugRunAgentRequest {
    pub message: String,
    #[serde(default)]
    pub draft_system_prompt: Option<String>,
    #[serde(default)]
    pub draft_bound_skill_ids: Option<Vec<String>>,
    #[serde(default)]
    pub draft_bound_mcp_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolPolicyPreviewDto {
    pub mcp_name: String,
    pub tool_name: String,
    pub policy: String,
    pub dry_run_disposition: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecalledMemoryRefDto {
    pub id: String,
    pub scope: String,
    pub memory_type: String,
    pub title: String,
    pub final_score: f32,
    pub is_pinned: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DebugRunAgentResponseDto {
    pub response_text: String,
    pub model_used: String,
    pub live_model_invoked: bool,
    pub matched_skills: Vec<String>,
    pub recalled_memories: Vec<RecalledMemoryRefDto>,
    pub tool_policy_preview: Vec<ToolPolicyPreviewDto>,
    pub dry_run_only: bool,
    pub latency_ms: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertSkillRequest {
    pub name: String,
    pub category: String,
    #[serde(default)]
    pub description: String,
    pub content_md: String,
    #[serde(default = "default_private")]
    pub visibility_scope: String,
    #[serde(default)]
    pub required_mcps: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkillDto {
    pub id: String,
    pub project_id: Option<String>,
    pub owner_user_id: Option<String>,
    pub visibility_scope: String,
    pub name: String,
    pub category: String,
    pub description: String,
    pub content_md: String,
    pub required_mcps: Vec<String>,
    pub version: i32,
    pub enabled: bool,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertMcpServerRequest {
    pub name: String,
    pub transport: String,
    pub endpoint_url: String,
    #[serde(default = "default_private")]
    pub visibility_scope: String,
    /// 只写不读密钥，留空表示更新时保留旧密钥
    #[serde(default)]
    pub credential: Option<String>,
    #[serde(default)]
    pub tool_policies: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct McpServerDto {
    pub id: String,
    pub project_id: Option<String>,
    pub owner_user_id: Option<String>,
    pub visibility_scope: String,
    pub name: String,
    pub transport: String,
    pub endpoint_url: String,
    pub credential_present: bool,
    pub tool_policies: BTreeMap<String, String>,
    pub enabled: bool,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DiscoverMcpToolsRequest {
    #[serde(default)]
    pub server_id: Option<String>,
    #[serde(default = "default_streamable_http")]
    pub transport: String,
    pub endpoint_url: String,
    #[serde(default)]
    pub credential: Option<String>,
}

fn default_streamable_http() -> String {
    "streamable_http".to_string()
}

#[derive(Debug, Clone, Serialize)]
pub struct McpDiscoveredToolDto {
    pub name: String,
    pub description: String,
    pub suggested_policy: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct McpProbeResultDto {
    pub ok: bool,
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub protocol_version: Option<String>,
    pub latency_ms: u64,
    pub tools: Vec<McpDiscoveredToolDto>,
    pub message: String,
}

#[derive(Clone)]
pub struct AiHubService {
    pool: PgPool,
    config: AppConfig,
    authz: AuthzService,
    clock: Arc<dyn Clock>,
    memories: Option<MemoryService>,
    cipher: SecretCipher,
    http: reqwest::Client,
}

impl AiHubService {
    pub fn new(
        pool: PgPool,
        config: AppConfig,
        authz: AuthzService,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let cipher = SecretCipher::from_master_material(&config.jwt_secret);
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(45))
            .build()
            .expect("build ai hub http client");
        Self {
            pool,
            config,
            authz,
            clock,
            memories: None,
            cipher,
            http,
        }
    }

    pub fn with_memories(mut self, memories: MemoryService) -> Self {
        self.memories = Some(memories);
        self
    }

    // =========================================================================
    // Agents
    // =========================================================================

    pub async fn list_agents(
        &self,
        actor: &ActorContext,
        project_id: &str,
    ) -> Result<Vec<AgentDto>, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct Row {
                    id: String,
                    project_id: Option<String>,
                    visibility_scope: String,
                    name: String,
                    category: String,
                    description: String,
                    system_prompt: String,
                    model_mode: String,
                    primary_model_id: Option<String>,
                    fallback_model_id: Option<String>,
                    temperature: f32,
                    bound_skill_ids: Value,
                    bound_mcp_ids: Value,
                    max_steps: i32,
                    timeout_seconds: i32,
                    is_builtin: bool,
                    version: i32,
                    enabled: bool,
                    created_by: Option<String>,
                    updated_at: DateTime<Utc>,
                    model_display_name: Option<String>,
                    model_scope: Option<String>,
                    model_project_ids: Option<Value>,
                    model_enabled: Option<bool>,
                    provider_enabled: Option<bool>,
                    provider_revoked: Option<bool>,
                }

                let rows: Vec<Row> = sqlx::query_as(
                    "SELECT a.id, a.project_id, a.visibility_scope, a.name, a.category, a.description,
                            a.system_prompt, a.model_mode, a.primary_model_id, a.fallback_model_id,
                            a.temperature, a.bound_skill_ids, a.bound_mcp_ids, a.max_steps,
                            a.timeout_seconds, a.is_builtin, a.version, a.enabled, a.created_by, a.updated_at,
                            m.display_name AS model_display_name, m.scope AS model_scope,
                            m.project_ids AS model_project_ids, m.enabled AS model_enabled,
                            p.enabled AS provider_enabled, (p.revoked_at IS NOT NULL) AS provider_revoked
                     FROM agents a
                     LEFT JOIN llm_models m
                       ON m.tenant_id = a.tenant_id AND m.id = a.primary_model_id
                     LEFT JOIN llm_provider_configs p
                       ON p.tenant_id = m.tenant_id AND p.id = m.provider_id
                     WHERE a.tenant_id = $1
                       AND (a.project_id = $2 OR a.visibility_scope = 'tenant')
                       AND (a.visibility_scope IN ('project', 'tenant') OR a.created_by = $3)
                     ORDER BY a.is_builtin DESC, a.updated_at DESC",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .fetch_all(&mut **tx)
                .await?;

                Ok(rows
                    .into_iter()
                    .map(|r| {
                        // 09 专册 §2：若显式绑定的模型已失去当前项目可见性或被停用/吊销，仅显示「模型不可用或无权访问」
                        let label = if r.model_mode == "default" {
                            "沿用默认路由".to_string()
                        } else {
                            let scope_ok = match r.model_scope.as_deref() {
                                Some("tenant") => true,
                                Some("projects") => r
                                    .model_project_ids
                                    .as_ref()
                                    .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
                                    .map(|pids| pids.iter().any(|x| x == &pid))
                                    .unwrap_or(false),
                                _ => false,
                            };
                            let active_ok = r.model_enabled == Some(true)
                                && r.provider_enabled == Some(true)
                                && r.provider_revoked == Some(false);
                            if scope_ok && active_ok {
                                r.model_display_name
                                    .unwrap_or_else(|| "模型不可用或无权访问".to_string())
                            } else {
                                "模型不可用或无权访问".to_string()
                            }
                        };

                        AgentDto {
                            id: r.id,
                            project_id: r.project_id,
                            visibility_scope: r.visibility_scope,
                            name: r.name,
                            category: r.category,
                            description: r.description,
                            system_prompt: r.system_prompt,
                            model_mode: r.model_mode,
                            primary_model_id: r.primary_model_id,
                            fallback_model_id: r.fallback_model_id,
                            primary_model_label: label,
                            temperature: r.temperature,
                            bound_skill_ids: serde_json::from_value(r.bound_skill_ids)
                                .unwrap_or_default(),
                            bound_mcp_ids: serde_json::from_value(r.bound_mcp_ids)
                                .unwrap_or_default(),
                            max_steps: r.max_steps,
                            timeout_seconds: r.timeout_seconds,
                            is_builtin: r.is_builtin,
                            version: r.version,
                            enabled: r.enabled,
                            created_by: r.created_by,
                            updated_at: r.updated_at,
                        }
                    })
                    .collect())
            })
        })
        .await
    }

    pub async fn create_agent(
        &self,
        actor: &ActorContext,
        project_id: &str,
        req: UpsertAgentRequest,
    ) -> Result<AgentDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        validate_agent_request(&req)?;

        let now = self.clock.now();
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let model_label = validate_agent_model_binding_tx(
                    tx,
                    &tid,
                    &pid,
                    &req.category,
                    &req.model_mode,
                    req.primary_model_id.as_deref(),
                    req.fallback_model_id.as_deref(),
                )
                .await?;

                let id = format!("agt_{}", ulid::Ulid::generate());
                let (pm, fm) = if req.model_mode == "default" {
                    (None, None)
                } else {
                    (req.primary_model_id.clone(), req.fallback_model_id.clone())
                };

                sqlx::query(
                    "INSERT INTO agents
                        (id, tenant_id, project_id, visibility_scope, name, category, description,
                         system_prompt, model_mode, primary_model_id, fallback_model_id, temperature,
                         bound_skill_ids, bound_mcp_ids, max_steps, timeout_seconds, is_builtin,
                         version, enabled, created_by, created_at, updated_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16,
                             FALSE, 1, $17, $18, $19, $19)",
                )
                .bind(&id)
                .bind(&tid)
                .bind(&pid)
                .bind(&req.visibility_scope)
                .bind(req.name.trim())
                .bind(&req.category)
                .bind(req.description.trim())
                .bind(&req.system_prompt)
                .bind(&req.model_mode)
                .bind(&pm)
                .bind(&fm)
                .bind(req.temperature)
                .bind(json!(req.bound_skill_ids))
                .bind(json!(req.bound_mcp_ids))
                .bind(req.max_steps)
                .bind(req.timeout_seconds)
                .bind(req.enabled)
                .bind(&uid)
                .bind(now)
                .execute(&mut **tx)
                .await
                .map_err(|e| match &e {
                    sqlx::Error::Database(db_err)
                        if db_err.code().as_deref() == Some("23505") =>
                    {
                        AppError::Conflict("agent name already exists in this project".to_string())
                    }
                    _ => AppError::from(e),
                })?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: &uid,
                        actor_type: "user",
                        action: "ai_hub.agent.created",
                        target_type: "agent",
                        target_id: &id,
                        detail: json!({
                            "category": req.category,
                            "model_mode": req.model_mode,
                            "visibility_scope": req.visibility_scope
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(AgentDto {
                    id,
                    project_id: Some(pid),
                    visibility_scope: req.visibility_scope,
                    name: req.name.trim().to_string(),
                    category: req.category,
                    description: req.description.trim().to_string(),
                    system_prompt: req.system_prompt,
                    model_mode: req.model_mode,
                    primary_model_id: pm,
                    fallback_model_id: fm,
                    primary_model_label: model_label,
                    temperature: req.temperature,
                    bound_skill_ids: req.bound_skill_ids,
                    bound_mcp_ids: req.bound_mcp_ids,
                    max_steps: req.max_steps,
                    timeout_seconds: req.timeout_seconds,
                    is_builtin: false,
                    version: 1,
                    enabled: req.enabled,
                    created_by: Some(uid),
                    updated_at: now,
                })
            })
        })
        .await
    }

    pub async fn update_agent(
        &self,
        actor: &ActorContext,
        project_id: &str,
        agent_id: &str,
        req: UpsertAgentRequest,
    ) -> Result<AgentDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        validate_agent_request(&req)?;

        let now = self.clock.now();
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let aid = agent_id.to_string();
        let is_maintainer = authz
            .project_role
            .map(|r| r.as_str() == "maintainer")
            .unwrap_or(false);

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let cur: Option<(Option<String>, String, bool, i32)> = sqlx::query_as(
                    "SELECT created_by, visibility_scope, is_builtin, version
                     FROM agents
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&aid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some((created_by, vis, is_builtin, version)) = cur else {
                    return Err(AppError::NotFound);
                };
                if vis == "private" && created_by.as_deref() != Some(uid.as_str()) {
                    return Err(AppError::NotFound);
                }
                if vis == "project" && created_by.as_deref() != Some(uid.as_str()) && !is_maintainer
                {
                    return Err(AppError::Forbidden(
                        "only creator or project maintainer may update shared agent".to_string(),
                    ));
                }

                let model_label = validate_agent_model_binding_tx(
                    tx,
                    &tid,
                    &pid,
                    &req.category,
                    &req.model_mode,
                    req.primary_model_id.as_deref(),
                    req.fallback_model_id.as_deref(),
                )
                .await?;

                let (pm, fm) = if req.model_mode == "default" {
                    (None, None)
                } else {
                    (req.primary_model_id.clone(), req.fallback_model_id.clone())
                };
                let next_ver = version + 1;

                sqlx::query(
                    "UPDATE agents
                     SET visibility_scope = $4, name = $5, category = $6, description = $7,
                         system_prompt = $8, model_mode = $9, primary_model_id = $10,
                         fallback_model_id = $11, temperature = $12, bound_skill_ids = $13,
                         bound_mcp_ids = $14, max_steps = $15, timeout_seconds = $16,
                         enabled = $17, version = $18, updated_at = $19
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&aid)
                .bind(&req.visibility_scope)
                .bind(req.name.trim())
                .bind(&req.category)
                .bind(req.description.trim())
                .bind(&req.system_prompt)
                .bind(&req.model_mode)
                .bind(&pm)
                .bind(&fm)
                .bind(req.temperature)
                .bind(json!(req.bound_skill_ids))
                .bind(json!(req.bound_mcp_ids))
                .bind(req.max_steps)
                .bind(req.timeout_seconds)
                .bind(req.enabled)
                .bind(next_ver)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                Ok(AgentDto {
                    id: aid,
                    project_id: Some(pid),
                    visibility_scope: req.visibility_scope,
                    name: req.name.trim().to_string(),
                    category: req.category,
                    description: req.description.trim().to_string(),
                    system_prompt: req.system_prompt,
                    model_mode: req.model_mode,
                    primary_model_id: pm,
                    fallback_model_id: fm,
                    primary_model_label: model_label,
                    temperature: req.temperature,
                    bound_skill_ids: req.bound_skill_ids,
                    bound_mcp_ids: req.bound_mcp_ids,
                    max_steps: req.max_steps,
                    timeout_seconds: req.timeout_seconds,
                    is_builtin,
                    version: next_ver,
                    enabled: req.enabled,
                    created_by,
                    updated_at: now,
                })
            })
        })
        .await
    }

    pub async fn clone_agent(
        &self,
        actor: &ActorContext,
        project_id: &str,
        agent_id: &str,
    ) -> Result<AgentDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let now = self.clock.now();
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let aid = agent_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct SrcRow {
                    visibility_scope: String,
                    name: String,
                    category: String,
                    description: String,
                    system_prompt: String,
                    model_mode: String,
                    primary_model_id: Option<String>,
                    fallback_model_id: Option<String>,
                    temperature: f32,
                    bound_skill_ids: Value,
                    bound_mcp_ids: Value,
                    max_steps: i32,
                    timeout_seconds: i32,
                    created_by: Option<String>,
                }
                let src: Option<SrcRow> = sqlx::query_as(
                    "SELECT visibility_scope, name, category, description, system_prompt,
                            model_mode, primary_model_id, fallback_model_id, temperature,
                            bound_skill_ids, bound_mcp_ids, max_steps, timeout_seconds, created_by
                     FROM agents
                     WHERE tenant_id = $1 AND id = $2
                       AND (project_id = $3 OR visibility_scope = 'tenant')",
                )
                .bind(&tid)
                .bind(&aid)
                .bind(&pid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(src) = src else {
                    return Err(AppError::NotFound);
                };
                if src.visibility_scope == "private"
                    && src.created_by.as_deref() != Some(uid.as_str())
                {
                    return Err(AppError::NotFound);
                }

                let new_id = format!("agt_{}", ulid::Ulid::generate());
                let new_name = format!("{} (副本 {})", src.name, &new_id[new_id.len() - 4..]);

                sqlx::query(
                    "INSERT INTO agents
                        (id, tenant_id, project_id, visibility_scope, name, category, description,
                         system_prompt, model_mode, primary_model_id, fallback_model_id, temperature,
                         bound_skill_ids, bound_mcp_ids, max_steps, timeout_seconds, is_builtin,
                         version, enabled, created_by, created_at, updated_at)
                     VALUES ($1, $2, $3, 'private', $4, $5, $6, $7, $8, $9, $10, $11, $12, $13,
                             $14, $15, FALSE, 1, TRUE, $16, $17, $17)",
                )
                .bind(&new_id)
                .bind(&tid)
                .bind(&pid)
                .bind(&new_name)
                .bind(&src.category)
                .bind(&src.description)
                .bind(&src.system_prompt)
                .bind(&src.model_mode)
                .bind(&src.primary_model_id)
                .bind(&src.fallback_model_id)
                .bind(src.temperature)
                .bind(&src.bound_skill_ids)
                .bind(&src.bound_mcp_ids)
                .bind(src.max_steps)
                .bind(src.timeout_seconds)
                .bind(&uid)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                Ok(AgentDto {
                    id: new_id,
                    project_id: Some(pid),
                    visibility_scope: "private".to_string(),
                    name: new_name,
                    category: src.category,
                    description: src.description,
                    system_prompt: src.system_prompt,
                    model_mode: src.model_mode.clone(),
                    primary_model_id: src.primary_model_id,
                    fallback_model_id: src.fallback_model_id,
                    primary_model_label: if src.model_mode == "default" {
                        "沿用默认路由".to_string()
                    } else {
                        "已继承模型绑定".to_string()
                    },
                    temperature: src.temperature,
                    bound_skill_ids: serde_json::from_value(src.bound_skill_ids)
                        .unwrap_or_default(),
                    bound_mcp_ids: serde_json::from_value(src.bound_mcp_ids).unwrap_or_default(),
                    max_steps: src.max_steps,
                    timeout_seconds: src.timeout_seconds,
                    is_builtin: false,
                    version: 1,
                    enabled: true,
                    created_by: Some(uid),
                    updated_at: now,
                })
            })
        })
        .await
    }

    pub async fn delete_agent(
        &self,
        actor: &ActorContext,
        project_id: &str,
        agent_id: &str,
    ) -> Result<(), AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let aid = agent_id.to_string();
        let is_maintainer = authz
            .project_role
            .map(|r| r.as_str() == "maintainer")
            .unwrap_or(false);

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let row: Option<(Option<String>, String, bool)> = sqlx::query_as(
                    "SELECT created_by, visibility_scope, is_builtin
                     FROM agents
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&aid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some((created_by, vis, is_builtin)) = row else {
                    return Err(AppError::NotFound);
                };
                if is_builtin {
                    return Err(AppError::Forbidden(
                        "builtin agents cannot be deleted; clone to customize".to_string(),
                    ));
                }
                if vis == "private" && created_by.as_deref() != Some(uid.as_str()) {
                    return Err(AppError::NotFound);
                }
                if vis == "project" && created_by.as_deref() != Some(uid.as_str()) && !is_maintainer
                {
                    return Err(AppError::Forbidden(
                        "only creator or project maintainer may delete shared agent".to_string(),
                    ));
                }

                sqlx::query(
                    "DELETE FROM agents WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&aid)
                .execute(&mut **tx)
                .await?;
                Ok(())
            })
        })
        .await
    }

    /// Agent Studio 右栏云端在线试跑调试（高危写工具严格 Dry-Run 拦截，绝不泄露凭据）。
    pub async fn debug_run_agent(
        &self,
        actor: &ActorContext,
        project_id: &str,
        agent_id: &str,
        req: DebugRunAgentRequest,
    ) -> Result<DebugRunAgentResponseDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let user_msg = req.message.trim().to_string();
        if user_msg.is_empty() {
            return Err(AppError::BadRequest("message is required".to_string()));
        }

        let started = Instant::now();
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let uid = user.user_id.clone();
        let aid = agent_id.to_string();

        struct ResolvedDebugContext {
            system_prompt: String,
            matched_skills: Vec<String>,
            tool_preview: Vec<ToolPolicyPreviewDto>,
            upstream_target: Option<(String, Option<String>, String, String)>,
        }

        let ctx = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct AgtRow {
                    visibility_scope: String,
                    created_by: Option<String>,
                    category: String,
                    system_prompt: String,
                    model_mode: String,
                    primary_model_id: Option<String>,
                    bound_skill_ids: Value,
                    bound_mcp_ids: Value,
                }
                let agt: Option<AgtRow> = sqlx::query_as(
                    "SELECT visibility_scope, created_by, category, system_prompt,
                            model_mode, primary_model_id, bound_skill_ids, bound_mcp_ids
                     FROM agents
                     WHERE tenant_id = $1 AND id = $2
                       AND (project_id = $3 OR visibility_scope = 'tenant')",
                )
                .bind(&tid)
                .bind(&aid)
                .bind(&pid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(agt) = agt else {
                    return Err(AppError::NotFound);
                };
                if agt.visibility_scope == "private"
                    && agt.created_by.as_deref() != Some(uid.as_str())
                {
                    return Err(AppError::NotFound);
                }

                let eff_prompt = req
                    .draft_system_prompt
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(agt.system_prompt);
                let skill_ids: Vec<String> = req.draft_bound_skill_ids.unwrap_or_else(|| {
                    serde_json::from_value(agt.bound_skill_ids).unwrap_or_default()
                });
                let mcp_ids: Vec<String> = req.draft_bound_mcp_ids.unwrap_or_else(|| {
                    serde_json::from_value(agt.bound_mcp_ids).unwrap_or_default()
                });

                // 仅加载当前用户有权读取的已启用技能
                let matched_skills: Vec<(String,)> = if skill_ids.is_empty() {
                    Vec::new()
                } else {
                    sqlx::query_as(
                        "SELECT name FROM skills
                         WHERE tenant_id = $1 AND id = ANY($2) AND enabled = TRUE
                           AND (project_id = $3 OR visibility_scope = 'tenant')
                           AND (visibility_scope IN ('project', 'tenant') OR owner_user_id = $4)",
                    )
                    .bind(&tid)
                    .bind(&skill_ids)
                    .bind(&pid)
                    .bind(&uid)
                    .fetch_all(&mut **tx)
                    .await?
                };

                // 仅加载当前用户有权读取的 MCP 工具权限矩阵
                let mut tool_preview = Vec::new();
                if !mcp_ids.is_empty() {
                    let mcps: Vec<(String, Value)> = sqlx::query_as(
                        "SELECT name, tool_policies FROM mcp_servers
                         WHERE tenant_id = $1 AND id = ANY($2) AND enabled = TRUE
                           AND (project_id = $3 OR visibility_scope = 'tenant')
                           AND (visibility_scope IN ('project', 'tenant') OR owner_user_id = $4)",
                    )
                    .bind(&tid)
                    .bind(&mcp_ids)
                    .bind(&pid)
                    .bind(&uid)
                    .fetch_all(&mut **tx)
                    .await?;
                    for (mcp_name, policies_val) in mcps {
                        let map: BTreeMap<String, String> =
                            serde_json::from_value(policies_val).unwrap_or_default();
                        for (tool_name, policy) in map {
                            let disposition = match policy.as_str() {
                                "read_only" => "试跑允许只读预览",
                                "mutating_single" => "试跑已 Dry-Run 拦截（正式运行需单人审批）",
                                "critical_four_eyes" => {
                                    "试跑已 Dry-Run 拦截（正式运行需双人四眼审批）"
                                }
                                _ => "已禁用（策略禁止调用）",
                            };
                            tool_preview.push(ToolPolicyPreviewDto {
                                mcp_name: mcp_name.clone(),
                                tool_name,
                                policy,
                                dry_run_disposition: disposition.to_string(),
                            });
                        }
                    }
                }

                // 解析有效模型连接（显式绑定 -> 默认路由 -> 若未配置则返回 None 交由环境/Dry-Run 处理）
                let resolved_model_id = if agt.model_mode == "explicit" {
                    agt.primary_model_id
                } else {
                    let profile = if agt.category == "dev" { "code" } else { "chat" };
                    let rt: Option<(Value,)> =
                        sqlx::query_as("SELECT routes FROM llm_routing WHERE tenant_id = $1")
                            .bind(&tid)
                            .fetch_optional(&mut **tx)
                            .await?;
                    rt.and_then(|(v,)| serde_json::from_value::<Vec<RouteEntry>>(v).ok())
                        .and_then(|list| list.into_iter().find(|r| r.profile == profile))
                        .and_then(|r| r.primary_model_id)
                };

                let upstream_target = if let Some(mid) = resolved_model_id {
                    #[derive(sqlx::FromRow)]
                    struct TargetRow {
                        display_name: String,
                        upstream_model_id: String,
                        base_url: String,
                        api_key_encrypted: Option<String>,
                        scope: String,
                        project_ids: Value,
                    }
                    let row: Option<TargetRow> = sqlx::query_as(
                        "SELECT m.display_name, m.upstream_model_id, p.base_url, p.api_key_encrypted,
                                m.scope, m.project_ids
                         FROM llm_models m
                         JOIN llm_provider_configs p
                           ON p.tenant_id = m.tenant_id AND p.id = m.provider_id
                         WHERE m.tenant_id = $1 AND m.id = $2
                           AND m.enabled = TRUE AND m.verified_version = m.config_version
                           AND p.enabled = TRUE AND p.revoked_at IS NULL",
                    )
                    .bind(&tid)
                    .bind(&mid)
                    .fetch_optional(&mut **tx)
                    .await?;
                    row.and_then(|r| {
                        let visible = r.scope == "tenant"
                            || serde_json::from_value::<Vec<String>>(r.project_ids)
                                .unwrap_or_default()
                                .iter()
                                .any(|x| x == &pid);
                        if visible {
                            Some((
                                r.base_url,
                                r.api_key_encrypted,
                                r.upstream_model_id,
                                r.display_name,
                            ))
                        } else {
                            None
                        }
                    })
                } else {
                    None
                };

                Ok(ResolvedDebugContext {
                    system_prompt: eff_prompt,
                    matched_skills: matched_skills.into_iter().map(|(n,)| n).collect(),
                    tool_preview,
                    upstream_target,
                })
            })
        })
        .await?;

        // 事务外执行严格授权的长期记忆混合召回（注入 <long_term_memory> 锚定区块）
        let (recalled_memories, memory_prompt_block) = if let Some(ref mem_svc) = self.memories {
            let (_ids, summaries, block) = mem_svc
                .recall_for_agent_prompt(
                    &authz.tenant_id,
                    &authz.project_id,
                    &user.user_id,
                    None,
                    &user_msg,
                    5,
                )
                .await;
            let refs = summaries
                .into_iter()
                .map(|s| RecalledMemoryRefDto {
                    id: s.id,
                    scope: s.scope,
                    memory_type: s.memory_type,
                    title: s.title,
                    final_score: s.final_score,
                    is_pinned: s.is_pinned,
                })
                .collect::<Vec<_>>();
            (refs, block)
        } else {
            (Vec::new(), String::new())
        };

        // 事务外调用云端模型（优先用模型目录解析出的租户模型，其次用环境实时配置，无实时配置时走安全确定性预演）
        let call_spec: Option<(String, Option<String>, String, String)> = match ctx.upstream_target
        {
            Some((base_url, enc_opt, upstream_id, display)) => {
                let key = match enc_opt {
                    Some(enc) => Some(self.cipher.decrypt(&enc)?),
                    None => None,
                };
                Some((base_url, key, upstream_id, display))
            }
            None => self
                .config
                .resolve_llm_live()
                .ok()
                .flatten()
                .map(|c| (c.base_url, Some(c.api_key), c.model.clone(), c.model)),
        };

        let (response_text, model_used, live_invoked) = if let Some((
            base_url,
            api_key,
            upstream_model,
            display_label,
        )) = call_spec
        {
            let base = base_url.trim_end_matches('/');
            let url = if base.ends_with("/v1") {
                format!("{base}/chat/completions")
            } else {
                format!("{base}/v1/chat/completions")
            };
            let skills_ctx = if ctx.matched_skills.is_empty() {
                "无".to_string()
            } else {
                ctx.matched_skills.join("、")
            };
            let memory_section = if memory_prompt_block.is_empty() {
                String::new()
            } else {
                format!("\n\n{memory_prompt_block}")
            };
            let sys = format!(
                    "{}{}\n\n[Studio 试跑边界] 当前为 Dry-Run 调试预演，严禁声称已执行真实写操作或生产发布。已挂载技能：{}。请用简明中文回答。",
                    ctx.system_prompt, memory_section, skills_ctx
                );
            let mut req_builder = self.http.post(&url).json(&json!({
                "model": upstream_model,
                "temperature": 0.2,
                "max_tokens": 1024,
                "messages": [
                    {"role": "system", "content": sys},
                    {"role": "user", "content": user_msg}
                ]
            }));
            if let Some(ref k) = api_key {
                req_builder = req_builder.bearer_auth(k);
            }
            match req_builder.send().await {
                Ok(resp) if resp.status().is_success() => {
                    let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
                    let content = body
                        .pointer("/choices/0/message/content")
                        .and_then(Value::as_str)
                        .unwrap_or("（模型返回空响应）")
                        .trim()
                        .to_string();
                    (content, display_label, true)
                }
                _ => {
                    return Err(AppError::ServiceUnavailable(
                        "cloud model unavailable during studio debug-run".to_string(),
                    ));
                }
            }
        } else {
            let skills_line = if ctx.matched_skills.is_empty() {
                "未挂载技能".to_string()
            } else {
                format!("已匹配技能：{}", ctx.matched_skills.join("、"))
            };
            let reply = format!(
                    "[离线 Dry-Run 预演] {skills_line}；已按系统提示词评估输入「{}」，所有写工具与生产变更均处于 Dry-Run 拦截态。",
                    user_msg.chars().take(60).collect::<String>()
                );
            (reply, "offline_dry_run_stub".to_string(), false)
        };

        Ok(DebugRunAgentResponseDto {
            response_text,
            model_used,
            live_model_invoked: live_invoked,
            matched_skills: ctx.matched_skills,
            recalled_memories,
            tool_policy_preview: ctx.tool_preview,
            dry_run_only: true,
            latency_ms: started.elapsed().as_millis() as i64,
        })
    }

    // =========================================================================
    // SKILLs
    // =========================================================================

    pub async fn list_skills(
        &self,
        actor: &ActorContext,
        project_id: &str,
    ) -> Result<Vec<SkillDto>, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct Row {
                    id: String,
                    project_id: Option<String>,
                    owner_user_id: Option<String>,
                    visibility_scope: String,
                    name: String,
                    category: String,
                    description: String,
                    content_md: String,
                    required_mcps: Value,
                    version: i32,
                    enabled: bool,
                    updated_at: DateTime<Utc>,
                }
                let rows: Vec<Row> = sqlx::query_as(
                    "SELECT id, project_id, owner_user_id, visibility_scope, name, category,
                            description, content_md, required_mcps, version, enabled, updated_at
                     FROM skills
                     WHERE tenant_id = $1
                       AND (project_id = $2 OR visibility_scope = 'tenant')
                       AND (visibility_scope IN ('project', 'tenant') OR owner_user_id = $3)
                     ORDER BY updated_at DESC",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .fetch_all(&mut **tx)
                .await?;

                Ok(rows
                    .into_iter()
                    .map(|r| SkillDto {
                        id: r.id,
                        project_id: r.project_id,
                        owner_user_id: r.owner_user_id,
                        visibility_scope: r.visibility_scope,
                        name: r.name,
                        category: r.category,
                        description: r.description,
                        content_md: r.content_md,
                        required_mcps: serde_json::from_value(r.required_mcps).unwrap_or_default(),
                        version: r.version,
                        enabled: r.enabled,
                        updated_at: r.updated_at,
                    })
                    .collect())
            })
        })
        .await
    }

    pub async fn create_skill(
        &self,
        actor: &ActorContext,
        project_id: &str,
        req: UpsertSkillRequest,
    ) -> Result<SkillDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        if req.name.trim().is_empty() || req.content_md.trim().is_empty() {
            return Err(AppError::BadRequest(
                "name and content_md are required".to_string(),
            ));
        }
        if !matches!(req.visibility_scope.as_str(), "private" | "project") {
            return Err(AppError::BadRequest(
                "visibility_scope must be 'private' or 'project'".to_string(),
            ));
        }

        let now = self.clock.now();
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let id = format!("sk_{}", ulid::Ulid::generate());
                sqlx::query(
                    "INSERT INTO skills
                        (id, tenant_id, project_id, owner_user_id, visibility_scope, name, category,
                         description, content_md, required_mcps, version, enabled, created_at, updated_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 1, $11, $12, $12)",
                )
                .bind(&id)
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .bind(&req.visibility_scope)
                .bind(req.name.trim())
                .bind(req.category.trim())
                .bind(req.description.trim())
                .bind(&req.content_md)
                .bind(json!(req.required_mcps))
                .bind(req.enabled)
                .bind(now)
                .execute(&mut **tx)
                .await
                .map_err(|e| match &e {
                    sqlx::Error::Database(db_err)
                        if db_err.code().as_deref() == Some("23505") =>
                    {
                        AppError::Conflict("skill name already exists in tenant".to_string())
                    }
                    _ => AppError::from(e),
                })?;

                Ok(SkillDto {
                    id,
                    project_id: Some(pid),
                    owner_user_id: Some(uid),
                    visibility_scope: req.visibility_scope,
                    name: req.name.trim().to_string(),
                    category: req.category.trim().to_string(),
                    description: req.description.trim().to_string(),
                    content_md: req.content_md,
                    required_mcps: req.required_mcps,
                    version: 1,
                    enabled: req.enabled,
                    updated_at: now,
                })
            })
        })
        .await
    }

    pub async fn update_skill(
        &self,
        actor: &ActorContext,
        project_id: &str,
        skill_id: &str,
        req: UpsertSkillRequest,
    ) -> Result<SkillDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let now = self.clock.now();
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let sid = skill_id.to_string();
        let is_maintainer = authz
            .project_role
            .map(|r| r.as_str() == "maintainer")
            .unwrap_or(false);

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let row: Option<(Option<String>, String, i32)> = sqlx::query_as(
                    "SELECT owner_user_id, visibility_scope, version
                     FROM skills
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&sid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some((owner, vis, ver)) = row else {
                    return Err(AppError::NotFound);
                };
                if vis == "private" && owner.as_deref() != Some(uid.as_str()) {
                    return Err(AppError::NotFound);
                }
                if vis == "project" && owner.as_deref() != Some(uid.as_str()) && !is_maintainer {
                    return Err(AppError::Forbidden(
                        "only owner or maintainer may edit shared skill".to_string(),
                    ));
                }

                let next_ver = ver + 1;
                sqlx::query(
                    "UPDATE skills
                     SET visibility_scope = $4, name = $5, category = $6, description = $7,
                         content_md = $8, required_mcps = $9, enabled = $10, version = $11, updated_at = $12
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&sid)
                .bind(&req.visibility_scope)
                .bind(req.name.trim())
                .bind(req.category.trim())
                .bind(req.description.trim())
                .bind(&req.content_md)
                .bind(json!(req.required_mcps))
                .bind(req.enabled)
                .bind(next_ver)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                Ok(SkillDto {
                    id: sid,
                    project_id: Some(pid),
                    owner_user_id: owner,
                    visibility_scope: req.visibility_scope,
                    name: req.name.trim().to_string(),
                    category: req.category.trim().to_string(),
                    description: req.description.trim().to_string(),
                    content_md: req.content_md,
                    required_mcps: req.required_mcps,
                    version: next_ver,
                    enabled: req.enabled,
                    updated_at: now,
                })
            })
        })
        .await
    }

    pub async fn delete_skill(
        &self,
        actor: &ActorContext,
        project_id: &str,
        skill_id: &str,
    ) -> Result<(), AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let sid = skill_id.to_string();
        let is_maintainer = authz
            .project_role
            .map(|r| r.as_str() == "maintainer")
            .unwrap_or(false);

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let row: Option<(Option<String>, String)> = sqlx::query_as(
                    "SELECT owner_user_id, visibility_scope FROM skills
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3 FOR UPDATE",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&sid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some((owner, vis)) = row else {
                    return Err(AppError::NotFound);
                };
                if vis == "private" && owner.as_deref() != Some(uid.as_str()) {
                    return Err(AppError::NotFound);
                }
                if vis == "project" && owner.as_deref() != Some(uid.as_str()) && !is_maintainer {
                    return Err(AppError::Forbidden(
                        "only owner or maintainer may delete shared skill".to_string(),
                    ));
                }
                sqlx::query(
                    "DELETE FROM skills WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&sid)
                .execute(&mut **tx)
                .await?;
                Ok(())
            })
        })
        .await
    }

    // =========================================================================
    // MCP Servers
    // =========================================================================

    pub async fn list_mcp_servers(
        &self,
        actor: &ActorContext,
        project_id: &str,
    ) -> Result<Vec<McpServerDto>, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct Row {
                    id: String,
                    project_id: Option<String>,
                    owner_user_id: Option<String>,
                    visibility_scope: String,
                    name: String,
                    transport: String,
                    config: Value,
                    tool_policies: Value,
                    enabled: bool,
                    updated_at: DateTime<Utc>,
                }
                let rows: Vec<Row> = sqlx::query_as(
                    "SELECT id, project_id, owner_user_id, visibility_scope, name, transport,
                            config, tool_policies, enabled, updated_at
                     FROM mcp_servers
                     WHERE tenant_id = $1
                       AND (project_id = $2 OR visibility_scope = 'tenant')
                       AND (visibility_scope IN ('project', 'tenant') OR owner_user_id = $3)
                     ORDER BY updated_at DESC",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .fetch_all(&mut **tx)
                .await?;

                Ok(rows
                    .into_iter()
                    .map(|r| McpServerDto {
                        id: r.id,
                        project_id: r.project_id,
                        owner_user_id: r.owner_user_id,
                        visibility_scope: r.visibility_scope,
                        name: r.name,
                        transport: r.transport,
                        endpoint_url: r
                            .config
                            .get("endpoint_url")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        credential_present: r
                            .config
                            .get("credential_encrypted")
                            .and_then(Value::as_str)
                            .map(|s| !s.is_empty())
                            .unwrap_or(false),
                        tool_policies: serde_json::from_value(r.tool_policies).unwrap_or_default(),
                        enabled: r.enabled,
                        updated_at: r.updated_at,
                    })
                    .collect())
            })
        })
        .await
    }

    pub async fn create_mcp_server(
        &self,
        actor: &ActorContext,
        project_id: &str,
        req: UpsertMcpServerRequest,
    ) -> Result<McpServerDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        validate_mcp_request(&req)?;

        let cred_enc = match req
            .credential
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(c) => Some(self.cipher.encrypt(c)?),
            None => None,
        };
        let cred_present = cred_enc.is_some();
        let config_json = json!({
            "endpoint_url": req.endpoint_url.trim(),
            "credential_encrypted": cred_enc
        });

        let now = self.clock.now();
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let id = format!("mcp_{}", ulid::Ulid::generate());
                sqlx::query(
                    "INSERT INTO mcp_servers
                        (id, tenant_id, project_id, owner_user_id, visibility_scope, name,
                         transport, config, tool_policies, enabled, created_at, updated_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $11)",
                )
                .bind(&id)
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .bind(&req.visibility_scope)
                .bind(req.name.trim())
                .bind(&req.transport)
                .bind(&config_json)
                .bind(json!(req.tool_policies))
                .bind(req.enabled)
                .bind(now)
                .execute(&mut **tx)
                .await
                .map_err(|e| match &e {
                    sqlx::Error::Database(db_err) if db_err.code().as_deref() == Some("23505") => {
                        AppError::Conflict("mcp server name already exists in tenant".to_string())
                    }
                    _ => AppError::from(e),
                })?;

                Ok(McpServerDto {
                    id,
                    project_id: Some(pid),
                    owner_user_id: Some(uid),
                    visibility_scope: req.visibility_scope,
                    name: req.name.trim().to_string(),
                    transport: req.transport,
                    endpoint_url: req.endpoint_url.trim().to_string(),
                    credential_present: cred_present,
                    tool_policies: req.tool_policies,
                    enabled: req.enabled,
                    updated_at: now,
                })
            })
        })
        .await
    }

    pub async fn update_mcp_server(
        &self,
        actor: &ActorContext,
        project_id: &str,
        mcp_id: &str,
        req: UpsertMcpServerRequest,
    ) -> Result<McpServerDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        validate_mcp_request(&req)?;

        let new_cred_enc = match req
            .credential
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(c) => Some(self.cipher.encrypt(c)?),
            None => None,
        };
        let now = self.clock.now();
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let mid = mcp_id.to_string();
        let is_maintainer = authz
            .project_role
            .map(|r| r.as_str() == "maintainer")
            .unwrap_or(false);

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let row: Option<(Option<String>, String, Value)> = sqlx::query_as(
                    "SELECT owner_user_id, visibility_scope, config
                     FROM mcp_servers
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&mid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some((owner, vis, old_cfg)) = row else {
                    return Err(AppError::NotFound);
                };
                if vis == "private" && owner.as_deref() != Some(uid.as_str()) {
                    return Err(AppError::NotFound);
                }
                if vis == "project" && owner.as_deref() != Some(uid.as_str()) && !is_maintainer {
                    return Err(AppError::Forbidden(
                        "only owner or maintainer may edit shared mcp server".to_string(),
                    ));
                }

                let final_cred_enc = new_cred_enc.or_else(|| {
                    old_cfg
                        .get("credential_encrypted")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                });
                let cred_present = final_cred_enc
                    .as_deref()
                    .map(|s| !s.is_empty())
                    .unwrap_or(false);
                let config_json = json!({
                    "endpoint_url": req.endpoint_url.trim(),
                    "credential_encrypted": final_cred_enc
                });

                sqlx::query(
                    "UPDATE mcp_servers
                     SET visibility_scope = $4, name = $5, transport = $6, config = $7,
                         tool_policies = $8, enabled = $9, updated_at = $10
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&mid)
                .bind(&req.visibility_scope)
                .bind(req.name.trim())
                .bind(&req.transport)
                .bind(&config_json)
                .bind(json!(req.tool_policies))
                .bind(req.enabled)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                Ok(McpServerDto {
                    id: mid,
                    project_id: Some(pid),
                    owner_user_id: owner,
                    visibility_scope: req.visibility_scope,
                    name: req.name.trim().to_string(),
                    transport: req.transport,
                    endpoint_url: req.endpoint_url.trim().to_string(),
                    credential_present: cred_present,
                    tool_policies: req.tool_policies,
                    enabled: req.enabled,
                    updated_at: now,
                })
            })
        })
        .await
    }

    pub async fn delete_mcp_server(
        &self,
        actor: &ActorContext,
        project_id: &str,
        mcp_id: &str,
    ) -> Result<(), AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let mid = mcp_id.to_string();
        let is_maintainer = authz
            .project_role
            .map(|r| r.as_str() == "maintainer")
            .unwrap_or(false);

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let row: Option<(Option<String>, String)> = sqlx::query_as(
                    "SELECT owner_user_id, visibility_scope FROM mcp_servers
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3 FOR UPDATE",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&mid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some((owner, vis)) = row else {
                    return Err(AppError::NotFound);
                };
                if vis == "private" && owner.as_deref() != Some(uid.as_str()) {
                    return Err(AppError::NotFound);
                }
                if vis == "project" && owner.as_deref() != Some(uid.as_str()) && !is_maintainer {
                    return Err(AppError::Forbidden(
                        "only owner or maintainer may delete shared mcp server".to_string(),
                    ));
                }
                sqlx::query(
                    "DELETE FROM mcp_servers WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&mid)
                .execute(&mut **tx)
                .await?;
                Ok(())
            })
        })
        .await
    }

    /// 服务端受控 MCP Streamable HTTP 连通性探测与工具自动发现（凭据仅在内存解密用于出站握手，绝不回显或写日志）。
    pub async fn probe_mcp_server(
        &self,
        actor: &ActorContext,
        project_id: &str,
        mcp_id: &str,
    ) -> Result<McpProbeResultDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let mid = mcp_id.to_string();

        let (transport, config): (String, Value) = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let row: Option<(Option<String>, String, String, Value)> = sqlx::query_as(
                    "SELECT owner_user_id, visibility_scope, transport, config
                     FROM mcp_servers
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&mid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some((owner, vis, transport, cfg)) = row else {
                    return Err(AppError::NotFound);
                };
                if vis == "private" && owner.as_deref() != Some(uid.as_str()) {
                    return Err(AppError::NotFound);
                }
                Ok((transport, cfg))
            })
        })
        .await?;

        if transport != "streamable_http" {
            return Ok(McpProbeResultDto {
                ok: false,
                server_name: None,
                server_version: None,
                protocol_version: None,
                latency_ms: 0,
                tools: Vec::new(),
                message: format!("当前传输模式 `{transport}` 暂不支持云端 HTTP 直连探测"),
            });
        }

        let endpoint_url = config
            .get("endpoint_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if !(endpoint_url.starts_with("https://") || endpoint_url.starts_with("http://"))
            || endpoint_url.contains("169.254.169.254")
        {
            return Err(AppError::BadRequest(
                "MCP 端点地址必须为安全的 http(s) URL".to_string(),
            ));
        }

        let raw_credential: Option<String> = match config
            .get("credential_encrypted")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            Some(enc) => {
                let raw = self.cipher.decrypt(enc)?;
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            }
            None => None,
        };

        execute_rmcp_probe(&transport, &endpoint_url, raw_credential.as_deref()).await
    }

    /// 供「注册/编辑 MCP 服务」弹窗在保存前自动拉取工具方法清单并推荐默认安全策略分级：
    /// - 新输入 `credential` 时优先使用表单输入（仅在内存出站握手，绝不写库或日志）；
    /// - 编辑存量服务且 `credential` 留空时，经严格项目/私有归属鉴权后从密文库解密用于探测。
    pub async fn discover_mcp_tools(
        &self,
        actor: &ActorContext,
        project_id: &str,
        req: DiscoverMcpToolsRequest,
    ) -> Result<McpProbeResultDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;

        let transport = req.transport.trim().to_string();
        if transport != "streamable_http" {
            return Ok(McpProbeResultDto {
                ok: false,
                server_name: None,
                server_version: None,
                protocol_version: None,
                latency_ms: 0,
                tools: Vec::new(),
                message: format!("当前传输模式 `{transport}` 暂不支持云端 HTTP 直连拉取工具列表"),
            });
        }

        let endpoint_url = req.endpoint_url.trim().to_string();
        if !(endpoint_url.starts_with("https://") || endpoint_url.starts_with("http://"))
            || endpoint_url.contains("169.254.169.254")
        {
            return Err(AppError::BadRequest(
                "MCP 端点地址必须为安全的 http(s) URL".to_string(),
            ));
        }

        let explicit_cred = req
            .credential
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let raw_credential: Option<String> = if explicit_cred.is_some() {
            explicit_cred
        } else if let Some(sid) = req
            .server_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        {
            let scope =
                TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
            let tid = authz.tenant_id;
            let pid = authz.project_id;
            let uid = user.user_id.clone();
            let config: Value = run_in_tenant_tx(&self.pool, &scope, move |tx| {
                Box::pin(async move {
                    let row: Option<(Option<String>, String, Value)> = sqlx::query_as(
                        "SELECT owner_user_id, visibility_scope, config
                         FROM mcp_servers
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&sid)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let Some((owner, vis, cfg)) = row else {
                        return Err(AppError::NotFound);
                    };
                    if vis == "private" && owner.as_deref() != Some(uid.as_str()) {
                        return Err(AppError::NotFound);
                    }
                    Ok(cfg)
                })
            })
            .await?;
            match config
                .get("credential_encrypted")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                Some(enc) => {
                    let raw = self.cipher.decrypt(enc)?;
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                }
                None => None,
            }
        } else {
            None
        };

        execute_rmcp_probe(&transport, &endpoint_url, raw_credential.as_deref()).await
    }
}

async fn execute_rmcp_probe(
    transport: &str,
    endpoint_url: &str,
    raw_credential: Option<&str>,
) -> Result<McpProbeResultDto, AppError> {
    if transport != "streamable_http" {
        return Ok(McpProbeResultDto {
            ok: false,
            server_name: None,
            server_version: None,
            protocol_version: None,
            latency_ms: 0,
            tools: Vec::new(),
            message: format!("当前传输模式 `{transport}` 暂不支持云端 HTTP 直连探测"),
        });
    }

    let t0 = Instant::now();
    match crate::modules::agent_ops::mcp_client::probe_mcp_server_rmcp(endpoint_url, raw_credential)
        .await
    {
        Ok(outcome) => {
            let tools: Vec<McpDiscoveredToolDto> = outcome
                .tools
                .into_iter()
                .map(|t| {
                    let suggested = suggest_tool_safety_policy(&t.name, &t.description).to_string();
                    McpDiscoveredToolDto {
                        name: t.name,
                        description: t.description.chars().take(160).collect(),
                        suggested_policy: suggested,
                    }
                })
                .collect();
            let message = format!(
                "MCP 握手成功（rmcp 官方客户端 · {} · 协议 {} · {}ms），已发现 {} 个可用工具",
                outcome.server_name.as_deref().unwrap_or("MCP Server"),
                outcome.protocol_version.as_deref().unwrap_or("-"),
                outcome.latency_ms,
                tools.len()
            );
            Ok(McpProbeResultDto {
                ok: true,
                server_name: outcome.server_name,
                server_version: outcome.server_version,
                protocol_version: outcome.protocol_version,
                latency_ms: outcome.latency_ms,
                message,
                tools,
            })
        }
        Err(err) => Ok(McpProbeResultDto {
            ok: false,
            server_name: None,
            server_version: None,
            protocol_version: None,
            latency_ms: t0.elapsed().as_millis() as u64,
            tools: Vec::new(),
            message: err,
        }),
    }
}

/// 根据工具方法名与描述自动推断安全策略建议（采用安全默认原则：未知操作不自动判为只读）。
pub(crate) fn suggest_tool_safety_policy(tool_name: &str, description: &str) -> &'static str {
    let lower_name = tool_name.trim().to_ascii_lowercase();
    let lower_desc = description.to_ascii_lowercase();
    let tokens: Vec<&str> = lower_name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();

    const CRITICAL_TOKENS: &[&str] = &[
        "delete", "drop", "destroy", "purge", "truncate", "rollback", "deploy", "restart",
        "reboot", "shutdown", "kill", "exec", "shell", "bash", "eval", "chmod", "chown", "grant",
        "revoke", "transfer", "pay", "publish", "offline", "terminate", "wipe", "force",
    ];
    if tokens.iter().any(|t| CRITICAL_TOKENS.contains(t))
        || lower_desc.contains("irreversible")
        || lower_desc.contains("delete production")
        || lower_desc.contains("高危")
        || lower_desc.contains("删除生产")
    {
        return "critical_four_eyes";
    }

    const MUTATING_TOKENS: &[&str] = &[
        "create", "add", "insert", "update", "edit", "patch", "set", "put", "write", "save",
        "post", "send", "trigger", "start", "stop", "run", "submit", "approve", "cancel", "bind",
        "unbind", "sync", "upload", "remove", "modify", "apply", "scale", "reset",
    ];
    if tokens.iter().any(|t| MUTATING_TOKENS.contains(t)) {
        return "mutating_single";
    }

    const READ_TOKENS: &[&str] = &[
        "get", "list", "query", "search", "find", "read", "fetch", "show", "describe", "inspect",
        "status", "health", "ping", "check", "count", "stats", "log", "logs", "trace", "metrics",
        "diff", "preview", "validate", "preflight", "diagnose", "analyze", "explain", "view",
        "lookup", "detail", "summary", "audit",
    ];
    if tokens.iter().any(|t| READ_TOKENS.contains(t))
        || lower_desc.contains("read-only")
        || lower_desc.contains("只读")
    {
        return "read_only";
    }

    "mutating_single"
}

fn validate_agent_request(req: &UpsertAgentRequest) -> Result<(), AppError> {
    if req.name.trim().is_empty() || req.system_prompt.trim().is_empty() {
        return Err(AppError::BadRequest(
            "name and system_prompt are required".to_string(),
        ));
    }
    if !VALID_AGENT_CATEGORIES.contains(&req.category.as_str()) {
        return Err(AppError::BadRequest("invalid agent category".to_string()));
    }
    if !matches!(req.visibility_scope.as_str(), "private" | "project") {
        return Err(AppError::BadRequest(
            "visibility_scope must be 'private' or 'project'".to_string(),
        ));
    }
    if !matches!(req.model_mode.as_str(), "default" | "explicit") {
        return Err(AppError::BadRequest(
            "model_mode must be 'default' or 'explicit'".to_string(),
        ));
    }
    if req.max_steps <= 0 || req.max_steps > 200 {
        return Err(AppError::BadRequest(
            "max_steps must be between 1 and 200".to_string(),
        ));
    }
    Ok(())
}

fn validate_mcp_request(req: &UpsertMcpServerRequest) -> Result<(), AppError> {
    if req.name.trim().is_empty() || req.endpoint_url.trim().is_empty() {
        return Err(AppError::BadRequest(
            "name and endpoint_url are required".to_string(),
        ));
    }
    if !matches!(req.transport.as_str(), "streamable_http" | "edge_tunnel") {
        return Err(AppError::BadRequest(
            "transport must be 'streamable_http' or 'edge_tunnel'".to_string(),
        ));
    }
    if !matches!(req.visibility_scope.as_str(), "private" | "project") {
        return Err(AppError::BadRequest(
            "visibility_scope must be 'private' or 'project'".to_string(),
        ));
    }
    for (tool, pol) in &req.tool_policies {
        if tool.trim().is_empty() || !VALID_TOOL_POLICIES.contains(&pol.as_str()) {
            return Err(AppError::BadRequest(format!(
                "invalid tool policy '{pol}' for tool '{tool}'"
            )));
        }
    }
    Ok(())
}

async fn validate_agent_model_binding_tx(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    tenant_id: &str,
    project_id: &str,
    category: &str,
    model_mode: &str,
    primary_model_id: Option<&str>,
    fallback_model_id: Option<&str>,
) -> Result<String, AppError> {
    if model_mode == "default" {
        return Ok("沿用默认路由".to_string());
    }
    let primary = primary_model_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AppError::BadRequest(
                "primary_model_id is required when model_mode='explicit'".to_string(),
            )
        })?;
    let fallback = fallback_model_id.map(str::trim).filter(|s| !s.is_empty());
    if fallback == Some(primary) {
        return Err(AppError::ModelCapabilityMismatch(
            "primary and fallback models cannot be the same".to_string(),
        ));
    }

    let req_cap = if category == "dev" { "code" } else { "chat" };
    let mut primary_display = String::new();

    for (idx, mid) in std::iter::once(primary).chain(fallback).enumerate() {
        #[derive(sqlx::FromRow)]
        struct MdlRow {
            display_name: String,
            capabilities: Value,
            scope: String,
            project_ids: Value,
            enabled: bool,
            config_version: i64,
            verified_version: Option<i64>,
            provider_enabled: bool,
            provider_revoked_at: Option<DateTime<Utc>>,
        }
        let row: Option<MdlRow> = sqlx::query_as(
            "SELECT m.display_name, m.capabilities, m.scope, m.project_ids, m.enabled,
                    m.config_version, m.verified_version, p.enabled AS provider_enabled,
                    p.revoked_at AS provider_revoked_at
             FROM llm_models m
             JOIN llm_provider_configs p
               ON p.tenant_id = m.tenant_id AND p.id = m.provider_id
             WHERE m.tenant_id = $1 AND m.id = $2",
        )
        .bind(tenant_id)
        .bind(mid)
        .fetch_optional(&mut **tx)
        .await?;
        let Some(m) = row else {
            return Err(AppError::NotFound);
        };
        let visible = m.scope == "tenant"
            || serde_json::from_value::<Vec<String>>(m.project_ids)
                .unwrap_or_default()
                .iter()
                .any(|x| x == project_id);
        if !visible {
            return Err(AppError::Forbidden(
                "selected model is not authorized for current project".to_string(),
            ));
        }
        if !m.enabled
            || m.verified_version != Some(m.config_version)
            || !m.provider_enabled
            || m.provider_revoked_at.is_some()
        {
            return Err(AppError::ModelNotVerified(
                "selected model is not enabled, verified, or its provider is inactive".to_string(),
            ));
        }
        let caps: Vec<String> = serde_json::from_value(m.capabilities).unwrap_or_default();
        if !caps.iter().any(|c| c == req_cap) {
            return Err(AppError::ModelCapabilityMismatch(format!(
                "selected model lacks required capability '{req_cap}' for category '{category}'"
            )));
        }
        if idx == 0 {
            primary_display = m.display_name;
        }
    }

    Ok(primary_display)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_safe_default_policies_for_discovered_mcp_tools() {
        assert_eq!(
            suggest_tool_safety_policy("query_k8s_logs", "Fetch pod logs"),
            "read_only"
        );
        assert_eq!(
            suggest_tool_safety_policy("get_service_status", ""),
            "read_only"
        );
        assert_eq!(
            suggest_tool_safety_policy("create_draft_rule", "Create a draft"),
            "mutating_single"
        );
        assert_eq!(
            suggest_tool_safety_policy("delete_production_cluster", "Delete cluster"),
            "critical_four_eyes"
        );
        assert_eq!(
            suggest_tool_safety_policy("rollback_release", "Rollback deployment"),
            "critical_four_eyes"
        );
        // 未知命名默认按变更单人确认，绝不静默放行
        assert_eq!(
            suggest_tool_safety_policy("mystery_op", ""),
            "mutating_single"
        );
    }
}
