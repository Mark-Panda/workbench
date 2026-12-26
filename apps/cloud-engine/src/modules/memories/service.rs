use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;
use tracing::{info, warn};

use crate::config::AppConfig;
use crate::error::AppError;
use crate::infra::clock::Clock;
use crate::infra::db::{run_in_tenant_tx, TenantScope};
use crate::modules::audit::{append_audit_log, NewAuditEntry};
use crate::modules::authz::domain::{PermissionKey, ProjectRole};
use crate::modules::authz::service::AuthzService;
use crate::modules::identity::domain::ActorContext;
use crate::modules::memories::domain::{
    build_cjk_or_tsquery, build_cjk_search_text, compute_content_hash, compute_hybrid_score,
    compute_time_decay, derive_title_if_empty, format_long_term_memory_prompt,
    format_pgvector_literal, normalize_module, normalize_status, redact_memory_secrets,
    sanitize_tags, HybridScoreBreakdown, MemoryScope, MemoryType, RecalledMemoryPromptEntry,
    SEMANTIC_DEDUP_THRESHOLD,
};
use crate::modules::memories::embedder::{
    ActiveEmbeddingStatusDto, EmbeddingOutput, MemoryEmbedder,
};

#[derive(Debug, Clone, Deserialize)]
pub struct ListMemoriesQuery {
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub memory_type: Option<String>,
    #[serde(default)]
    pub module: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub page: Option<i64>,
    #[serde(default)]
    pub page_size: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SearchMemoriesQuery {
    pub q: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub module: Option<String>,
    #[serde(default)]
    pub memory_type: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub record_access: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateMemoryRequest {
    #[serde(default = "default_user_scope")]
    pub scope: String,
    #[serde(default = "default_general_module")]
    pub module: String,
    #[serde(default = "default_semantic_type")]
    pub memory_type: String,
    #[serde(default)]
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "default_importance")]
    pub importance_score: f32,
    #[serde(default)]
    pub is_pinned: bool,
    #[serde(default)]
    pub source_run_id: Option<String>,
    #[serde(default)]
    pub source_run_type: Option<String>,
    #[serde(default = "default_true")]
    pub dedup_on_conflict: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateMemoryRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub module: Option<String>,
    #[serde(default)]
    pub memory_type: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub importance_score: Option<f32>,
    #[serde(default)]
    pub is_pinned: Option<bool>,
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExtractFromRunRequest {
    pub run_id: String,
    #[serde(default)]
    pub scope: Option<String>,
}

fn default_user_scope() -> String {
    "user".to_string()
}

fn default_general_module() -> String {
    "general".to_string()
}

fn default_semantic_type() -> String {
    "semantic".to_string()
}

fn default_importance() -> f32 {
    0.7
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
pub struct MemoryScopeCountsDto {
    pub project: i64,
    pub tenant: i64,
    pub user: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemoryPermissionsDto {
    pub can_create_user: bool,
    pub can_create_project: bool,
    pub can_create_tenant: bool,
    pub can_manage_project_all: bool,
    pub can_manage_tenant_all: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct LongTermMemoryDto {
    pub id: String,
    pub tenant_id: String,
    pub scope: String,
    pub scope_id: String,
    pub module: String,
    pub memory_type: String,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    pub source_run_id: Option<String>,
    pub source_run_type: Option<String>,
    pub embedding_model: String,
    pub embedding_space_id: String,
    pub embedding_dimensions: i32,
    pub embedding_provider: String,
    pub importance_score: f32,
    pub is_pinned: bool,
    pub status: String,
    pub superseded_by: Option<String>,
    pub access_count: i32,
    pub last_accessed_at: DateTime<Utc>,
    pub created_by: Option<String>,
    pub created_by_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub can_edit: bool,
    pub can_delete: bool,
    pub can_promote_to_project: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CreateMemoryResultDto {
    pub memory: LongTermMemoryDto,
    pub dedup_action: String, // "created" | "superseded"
    pub superseded_memory_id: Option<String>,
    pub dedup_similarity: Option<f32>,
    pub secret_redacted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListMemoriesResponseDto {
    pub items: Vec<LongTermMemoryDto>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
    pub scope_counts: MemoryScopeCountsDto,
    pub embedding_status: ActiveEmbeddingStatusDto,
    pub permissions: MemoryPermissionsDto,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemorySearchHitDto {
    pub memory: LongTermMemoryDto,
    pub scores: HybridScoreBreakdown,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchMemoriesResponseDto {
    pub query: String,
    pub embedding_status: ActiveEmbeddingStatusDto,
    pub hits: Vec<MemorySearchHitDto>,
    pub injected_prompt_preview: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExtractFromRunResultDto {
    pub run_id: String,
    pub extracted_count: usize,
    pub results: Vec<CreateMemoryResultDto>,
}

#[derive(Debug, Clone)]
pub struct AgentRecalledMemorySummary {
    pub id: String,
    pub scope: String,
    pub memory_type: String,
    pub title: String,
    pub final_score: f32,
    pub is_pinned: bool,
}

#[derive(Debug, Clone)]
struct ResolvedMemoryContext {
    tenant_id: String,
    project_id: Option<String>,
    user_id: String,
    is_tenant_admin: bool,
    can_read_project: bool,
    can_write_project: bool,
    is_project_maintainer: bool,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct MemoryRow {
    id: String,
    tenant_id: String,
    scope: String,
    scope_id: String,
    module: String,
    memory_type: String,
    title: String,
    content: String,
    tags: Value,
    source_run_id: Option<String>,
    source_run_type: Option<String>,
    embedding_model: String,
    embedding_space_id: String,
    embedding_dimensions: i32,
    embedding_provider: String,
    importance_score: f32,
    is_pinned: bool,
    status: String,
    superseded_by: Option<String>,
    access_count: i32,
    last_accessed_at: DateTime<Utc>,
    created_by: Option<String>,
    created_by_name: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Clone)]
pub struct MemoryService {
    pool: PgPool,
    authz: AuthzService,
    clock: Arc<dyn Clock>,
    embedder: MemoryEmbedder,
}

impl MemoryService {
    pub fn new(
        pool: PgPool,
        config: AppConfig,
        authz: AuthzService,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let embedder = MemoryEmbedder::new(pool.clone(), config);
        Self {
            pool,
            authz,
            clock,
            embedder,
        }
    }

    async fn resolve_context(
        &self,
        actor: &ActorContext,
        project_id: Option<&str>,
        tenant_id_hdr: Option<&str>,
    ) -> Result<ResolvedMemoryContext, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required for memories".to_string()))?;

        if let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) {
            let authz = self.authz.authorize_project(actor, pid).await?;
            let can_read_project = authz.has_action(PermissionKey::RequirementsRead)
                || authz.has_action(PermissionKey::TestRead);
            let can_write_project = authz.has_action(PermissionKey::RequirementsEdit)
                || authz.has_action(PermissionKey::TestRun);
            let is_project_maintainer = matches!(authz.project_role, Some(ProjectRole::Maintainer));

            let tid = authz.tenant_id.clone();
            let uid = user.user_id.clone();
            let scope = TenantScope::tenant_only(tid.clone());
            let is_tenant_admin = run_in_tenant_tx(&self.pool, &scope, move |tx| {
                Box::pin(async move {
                    let role: Option<(String,)> = sqlx::query_as(
                        "SELECT tenant_role FROM tenant_members WHERE tenant_id = $1 AND user_id = $2",
                    )
                    .bind(&tid)
                    .bind(&uid)
                    .fetch_optional(&mut **tx)
                    .await?;
                    Ok(matches!(
                        role.as_ref().map(|(r,)| r.as_str()),
                        Some("owner" | "admin")
                    ))
                })
            })
            .await
            .unwrap_or(false);

            return Ok(ResolvedMemoryContext {
                tenant_id: authz.tenant_id,
                project_id: Some(authz.project_id),
                user_id: user.user_id.clone(),
                is_tenant_admin,
                can_read_project,
                can_write_project,
                is_project_maintainer,
            });
        }

        let tid = tenant_id_hdr
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AppError::BadRequest("X-Project-Id or X-Tenant-Id header is required".to_string())
            })?;
        let t_authz = self.authz.authorize_tenant(actor, tid).await?;
        Ok(ResolvedMemoryContext {
            tenant_id: t_authz.tenant_id,
            project_id: None,
            user_id: user.user_id.clone(),
            is_tenant_admin: matches!(t_authz.tenant_role.as_str(), "owner" | "admin"),
            can_read_project: false,
            can_write_project: false,
            is_project_maintainer: false,
        })
    }

    fn row_to_dto(row: MemoryRow, ctx: &ResolvedMemoryContext) -> LongTermMemoryDto {
        let tags: Vec<String> = serde_json::from_value(row.tags).unwrap_or_default();
        let can_edit = match row.scope.as_str() {
            "user" => row.scope_id == ctx.user_id,
            "project" => {
                ctx.project_id.as_deref() == Some(row.scope_id.as_str())
                    && (ctx.is_project_maintainer
                        || (ctx.can_write_project
                            && row.created_by.as_deref() == Some(ctx.user_id.as_str())))
            }
            "tenant" => ctx.is_tenant_admin,
            _ => false,
        };
        let can_promote = row.scope == "user"
            && row.scope_id == ctx.user_id
            && row.status == "active"
            && ctx.project_id.is_some()
            && ctx.can_write_project;

        LongTermMemoryDto {
            id: row.id,
            tenant_id: row.tenant_id,
            scope: row.scope,
            scope_id: row.scope_id,
            module: row.module,
            memory_type: row.memory_type,
            title: row.title,
            content: row.content,
            tags,
            source_run_id: row.source_run_id,
            source_run_type: row.source_run_type,
            embedding_model: row.embedding_model,
            embedding_space_id: row.embedding_space_id,
            embedding_dimensions: row.embedding_dimensions,
            embedding_provider: row.embedding_provider,
            importance_score: row.importance_score,
            is_pinned: row.is_pinned,
            status: row.status,
            superseded_by: row.superseded_by,
            access_count: row.access_count,
            last_accessed_at: row.last_accessed_at,
            created_by: row.created_by,
            created_by_name: row.created_by_name,
            created_at: row.created_at,
            updated_at: row.updated_at,
            can_edit,
            can_delete: can_edit,
            can_promote_to_project: can_promote,
        }
    }

    /// 分页查询长期记忆：严格在 SQL 层先按授权作用域过滤，再统计与分页，绝不越权读取他人私有记忆或未授权项目记忆。
    pub async fn list_memories(
        &self,
        actor: &ActorContext,
        project_id: Option<&str>,
        tenant_id_hdr: Option<&str>,
        query: ListMemoriesQuery,
    ) -> Result<ListMemoriesResponseDto, AppError> {
        let ctx = self.resolve_context(actor, project_id, tenant_id_hdr).await?;
        let page = query.page.unwrap_or(1).max(1);
        let page_size = query.page_size.unwrap_or(10).clamp(1, 50);
        let offset = (page - 1) * page_size;

        let scope_filter = query
            .scope
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(|s| {
                MemoryScope::parse(s)
                    .map(|m| m.as_str().to_string())
                    .ok_or_else(|| AppError::BadRequest(format!("invalid memory scope '{s}'")))
            })
            .transpose()?;

        let type_filter = query
            .memory_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(|s| {
                MemoryType::parse(s)
                    .map(|m| m.as_str().to_string())
                    .ok_or_else(|| AppError::BadRequest(format!("invalid memory_type '{s}'")))
            })
            .transpose()?;

        let module_filter = query
            .module
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(|s| normalize_module(Some(s)));

        let status_filter = query
            .status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(|s| {
                normalize_status(s)
                    .map(str::to_string)
                    .ok_or_else(|| AppError::BadRequest(format!("invalid memory status '{s}'")))
            })
            .transpose()?
            .or_else(|| Some("active".to_string()));

        let like_pattern = query
            .q
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.replace('%', "\\%").replace('_', "\\_")));

        let embedding_status = self.embedder.active_embedding_status(&ctx.tenant_id).await;
        let permissions = MemoryPermissionsDto {
            can_create_user: true,
            can_create_project: ctx.project_id.is_some() && ctx.can_write_project,
            can_create_tenant: ctx.is_tenant_admin,
            can_manage_project_all: ctx.project_id.is_some() && ctx.is_project_maintainer,
            can_manage_tenant_all: ctx.is_tenant_admin,
        };

        let db_scope = match ctx.project_id {
            Some(ref pid) => TenantScope::with_project(ctx.tenant_id.clone(), pid.clone()),
            None => TenantScope::tenant_only(ctx.tenant_id.clone()),
        };

        let tid = ctx.tenant_id.clone();
        let pid_opt = if ctx.can_read_project {
            ctx.project_id.clone()
        } else {
            None
        };
        let uid = ctx.user_id.clone();
        let ctx_clone = ctx.clone();

        let (rows, total, counts) = run_in_tenant_tx(&self.pool, &db_scope, move |tx| {
            Box::pin(async move {
                // 各作用域生效记忆数（严格遵循同一授权谓词）
                let count_rows: Vec<(String, i64)> = sqlx::query_as(
                    "SELECT m.scope, COUNT(*)::bigint
                     FROM long_term_memories m
                     WHERE m.tenant_id = $1
                       AND m.status = 'active'
                       AND (
                           (m.scope = 'user' AND m.scope_id = $2)
                           OR ($3::text IS NOT NULL AND m.scope = 'project' AND m.scope_id = $3)
                           OR (m.scope = 'tenant' AND m.scope_id = $1)
                       )
                     GROUP BY m.scope",
                )
                .bind(&tid)
                .bind(&uid)
                .bind(&pid_opt)
                .fetch_all(&mut **tx)
                .await?;

                let mut scope_counts = MemoryScopeCountsDto {
                    project: 0,
                    tenant: 0,
                    user: 0,
                };
                for (sc, cnt) in count_rows {
                    match sc.as_str() {
                        "project" => scope_counts.project = cnt,
                        "tenant" => scope_counts.tenant = cnt,
                        "user" => scope_counts.user = cnt,
                        _ => {}
                    }
                }

                let (total,): (i64,) = sqlx::query_as(
                    "SELECT COUNT(*)::bigint
                     FROM long_term_memories m
                     WHERE m.tenant_id = $1
                       AND (
                           (m.scope = 'user' AND m.scope_id = $2)
                           OR ($3::text IS NOT NULL AND m.scope = 'project' AND m.scope_id = $3)
                           OR (m.scope = 'tenant' AND m.scope_id = $1)
                       )
                       AND ($4::text IS NULL OR m.scope = $4)
                       AND ($5::text IS NULL OR m.memory_type = $5)
                       AND ($6::text IS NULL OR m.module = $6)
                       AND ($7::text IS NULL OR m.status = $7)
                       AND ($8::text IS NULL OR m.title ILIKE $8 OR m.content ILIKE $8)",
                )
                .bind(&tid)
                .bind(&uid)
                .bind(&pid_opt)
                .bind(&scope_filter)
                .bind(&type_filter)
                .bind(&module_filter)
                .bind(&status_filter)
                .bind(&like_pattern)
                .fetch_one(&mut **tx)
                .await?;

                let rows: Vec<MemoryRow> = sqlx::query_as(
                    "SELECT m.id, m.tenant_id, m.scope, m.scope_id, m.module, m.memory_type,
                            m.title, m.content, m.tags, m.source_run_id, m.source_run_type,
                            m.embedding_model, m.embedding_space_id, m.embedding_dimensions,
                            m.embedding_provider, m.importance_score, m.is_pinned, m.status,
                            m.superseded_by, m.access_count, m.last_accessed_at,
                            m.created_by, u.display_name AS created_by_name,
                            m.created_at, m.updated_at
                     FROM long_term_memories m
                     LEFT JOIN users u ON u.id = m.created_by
                     WHERE m.tenant_id = $1
                       AND (
                           (m.scope = 'user' AND m.scope_id = $2)
                           OR ($3::text IS NOT NULL AND m.scope = 'project' AND m.scope_id = $3)
                           OR (m.scope = 'tenant' AND m.scope_id = $1)
                       )
                       AND ($4::text IS NULL OR m.scope = $4)
                       AND ($5::text IS NULL OR m.memory_type = $5)
                       AND ($6::text IS NULL OR m.module = $6)
                       AND ($7::text IS NULL OR m.status = $7)
                       AND ($8::text IS NULL OR m.title ILIKE $8 OR m.content ILIKE $8)
                     ORDER BY m.is_pinned DESC, m.updated_at DESC, m.id DESC
                     LIMIT $9 OFFSET $10",
                )
                .bind(&tid)
                .bind(&uid)
                .bind(&pid_opt)
                .bind(&scope_filter)
                .bind(&type_filter)
                .bind(&module_filter)
                .bind(&status_filter)
                .bind(&like_pattern)
                .bind(page_size)
                .bind(offset)
                .fetch_all(&mut **tx)
                .await?;

                Ok((rows, total, scope_counts))
            })
        })
        .await?;

        Ok(ListMemoriesResponseDto {
            items: rows
                .into_iter()
                .map(|r| Self::row_to_dto(r, &ctx_clone))
                .collect(),
            total,
            page,
            page_size,
            scope_counts: counts,
            embedding_status,
            permissions,
        })
    }

    /// 手动新增长期记忆（自动敏感信息脱敏、调用真实云端 Embedding 模型向量化、执行同空间余弦 >0.88 去重/冲突覆盖）。
    pub async fn create_memory(
        &self,
        actor: &ActorContext,
        project_id: Option<&str>,
        tenant_id_hdr: Option<&str>,
        req: CreateMemoryRequest,
    ) -> Result<CreateMemoryResultDto, AppError> {
        let ctx = self.resolve_context(actor, project_id, tenant_id_hdr).await?;
        let scope_enum = MemoryScope::parse(&req.scope)
            .ok_or_else(|| AppError::BadRequest(format!("invalid memory scope '{}'", req.scope)))?;
        let mem_type = MemoryType::parse(&req.memory_type).ok_or_else(|| {
            AppError::BadRequest(format!("invalid memory_type '{}'", req.memory_type))
        })?;
        let module = normalize_module(Some(&req.module));

        let scope_id = match scope_enum {
            MemoryScope::User => ctx.user_id.clone(),
            MemoryScope::Project => {
                if !ctx.can_write_project {
                    return Err(AppError::Forbidden(
                        "project edit/run permission required to create project-shared memory"
                            .to_string(),
                    ));
                }
                ctx.project_id.clone().ok_or_else(|| {
                    AppError::BadRequest("X-Project-Id required for project memory".to_string())
                })?
            }
            MemoryScope::Tenant => {
                if !ctx.is_tenant_admin {
                    return Err(AppError::Forbidden(
                        "tenant owner or admin permission required to create tenant global memory"
                            .to_string(),
                    ));
                }
                ctx.tenant_id.clone()
            }
        };

        let raw_content = req.content.trim();
        if raw_content.len() < 4 || raw_content.chars().count() > 4000 {
            return Err(AppError::BadRequest(
                "memory content must be between 4 and 4000 characters".to_string(),
            ));
        }
        let (safe_content, red_c) = redact_memory_secrets(raw_content);
        let derived_title = derive_title_if_empty(&req.title, &safe_content);
        let (safe_title, red_t) = redact_memory_secrets(&derived_title);
        let tags = sanitize_tags(&req.tags);
        let importance = req.importance_score.clamp(0.1, 1.0);

        let embed_input = if tags.is_empty() {
            format!("{safe_title}\n{safe_content}")
        } else {
            format!("{safe_title}\n{safe_content}\n标签: {}", tags.join(", "))
        };
        // 短事务外执行网络向量化
        let embedded = self.embedder.embed_text(&ctx.tenant_id, &embed_input).await;

        let (row, dedup_action, superseded_id, dedup_sim) = self
            .persist_memory_with_dedup(
                &ctx.tenant_id,
                ctx.project_id.as_deref(),
                scope_enum,
                &scope_id,
                &module,
                mem_type,
                &safe_title,
                &safe_content,
                &tags,
                importance,
                req.is_pinned,
                req.source_run_id.as_deref(),
                req.source_run_type.as_deref().or(Some("manual")),
                &ctx.user_id,
                req.dedup_on_conflict,
                embedded,
            )
            .await?;

        Ok(CreateMemoryResultDto {
            memory: Self::row_to_dto(row, &ctx),
            dedup_action,
            superseded_memory_id: superseded_id,
            dedup_similarity: dedup_sim,
            secret_redacted: red_c || red_t,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn persist_memory_with_dedup(
        &self,
        tenant_id: &str,
        audit_project_id: Option<&str>,
        scope_enum: MemoryScope,
        scope_id: &str,
        module: &str,
        mem_type: MemoryType,
        title: &str,
        content: &str,
        tags: &[String],
        importance: f32,
        is_pinned: bool,
        source_run_id: Option<&str>,
        source_run_type: Option<&str>,
        actor_user_id: &str,
        dedup_on_conflict: bool,
        embedded: EmbeddingOutput,
    ) -> Result<(MemoryRow, String, Option<String>, Option<f32>), AppError> {
        let now = self.clock.now();
        let vec_literal = format_pgvector_literal(&embedded.vector_1536);
        let cjk_text = build_cjk_search_text(title, content, tags);
        let content_hash = compute_content_hash(title, content);
        let tags_json = json!(tags);
        let new_id = format!("mem_{}", ulid::Ulid::generate());

        let db_scope = match audit_project_id {
            Some(pid) => TenantScope::with_project(tenant_id.to_string(), pid.to_string()),
            None => TenantScope::tenant_only(tenant_id.to_string()),
        };

        let tid = tenant_id.to_string();
        let pid_opt = audit_project_id.map(str::to_string);
        let sc_str = scope_enum.as_str().to_string();
        let sc_id = scope_id.to_string();
        let mod_str = module.to_string();
        let mt_str = mem_type.as_str().to_string();
        let title_s = title.to_string();
        let content_s = content.to_string();
        let src_run = source_run_id.map(str::to_string);
        let src_type = source_run_type.map(str::to_string);
        let uid = actor_user_id.to_string();

        run_in_tenant_tx(&self.pool, &db_scope, move |tx| {
            Box::pin(async move {
                let mut superseded_id: Option<String> = None;
                let mut dedup_sim: Option<f32> = None;
                let mut inherited_pinned = is_pinned;
                let mut inherited_access = 0_i32;

                if dedup_on_conflict {
                    #[derive(sqlx::FromRow)]
                    struct MatchRow {
                        id: String,
                        similarity: f64,
                        is_pinned: bool,
                        access_count: i32,
                    }
                    let dup: Option<MatchRow> = sqlx::query_as(
                        "SELECT id,
                                CASE
                                    WHEN content_hash = $6 THEN 1.0::float8
                                    ELSE (1.0 - (embedding <=> $5::halfvec(1536)))::float8
                                END AS similarity,
                                is_pinned,
                                access_count
                         FROM long_term_memories
                         WHERE tenant_id = $1
                           AND scope = $2
                           AND scope_id = $3
                           AND status = 'active'
                           AND (embedding_space_id = $4 OR content_hash = $6)
                         ORDER BY
                           CASE WHEN content_hash = $6 THEN 0.0 ELSE (embedding <=> $5::halfvec(1536)) END ASC
                         LIMIT 1",
                    )
                    .bind(&tid)
                    .bind(&sc_str)
                    .bind(&sc_id)
                    .bind(&embedded.embedding_space_id)
                    .bind(&vec_literal)
                    .bind(&content_hash)
                    .fetch_optional(&mut **tx)
                    .await?;

                    if let Some(m) = dup {
                        let sim = m.similarity as f32;
                        if sim >= SEMANTIC_DEDUP_THRESHOLD {
                            superseded_id = Some(m.id);
                            dedup_sim = Some((sim * 1000.0).round() / 1000.0);
                            inherited_pinned = inherited_pinned || m.is_pinned;
                            inherited_access = m.access_count;
                        }
                    }
                }

                sqlx::query(
                    "INSERT INTO long_term_memories
                        (id, tenant_id, scope, scope_id, module, memory_type,
                         title, content, tags, source_run_id, source_run_type,
                         embedding_model, embedding_space_id, embedding_dimensions,
                         embedding_provider, embedding, cjk_search_text, content_hash,
                         importance_score, is_pinned, status, access_count,
                         last_accessed_at, created_by, updated_by, created_at, updated_at)
                     VALUES
                        ($1, $2, $3, $4, $5, $6,
                         $7, $8, $9, $10, $11,
                         $12, $13, $14,
                         $15, $16::halfvec(1536), $17, $18,
                         $19, $20, 'active', $21,
                         $22, $23, $23, $22, $22)",
                )
                .bind(&new_id)
                .bind(&tid)
                .bind(&sc_str)
                .bind(&sc_id)
                .bind(&mod_str)
                .bind(&mt_str)
                .bind(&title_s)
                .bind(&content_s)
                .bind(&tags_json)
                .bind(&src_run)
                .bind(&src_type)
                .bind(&embedded.model_name)
                .bind(&embedded.embedding_space_id)
                .bind(embedded.original_dimensions)
                .bind(&embedded.provider_kind)
                .bind(&vec_literal)
                .bind(&cjk_text)
                .bind(&content_hash)
                .bind(importance)
                .bind(inherited_pinned)
                .bind(inherited_access)
                .bind(now)
                .bind(&uid)
                .execute(&mut **tx)
                .await?;

                let dedup_action = if let Some(ref old_id) = superseded_id {
                    sqlx::query(
                        "UPDATE long_term_memories
                         SET status = 'superseded', superseded_by = $3, updated_by = $4, updated_at = $5
                         WHERE tenant_id = $1 AND id = $2",
                    )
                    .bind(&tid)
                    .bind(old_id)
                    .bind(&new_id)
                    .bind(&uid)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;
                    "superseded".to_string()
                } else {
                    "created".to_string()
                };

                let row: MemoryRow = sqlx::query_as(
                    "SELECT m.id, m.tenant_id, m.scope, m.scope_id, m.module, m.memory_type,
                            m.title, m.content, m.tags, m.source_run_id, m.source_run_type,
                            m.embedding_model, m.embedding_space_id, m.embedding_dimensions,
                            m.embedding_provider, m.importance_score, m.is_pinned, m.status,
                            m.superseded_by, m.access_count, m.last_accessed_at,
                            m.created_by, u.display_name AS created_by_name,
                            m.created_at, m.updated_at
                     FROM long_term_memories m
                     LEFT JOIN users u ON u.id = m.created_by
                     WHERE m.tenant_id = $1 AND m.id = $2",
                )
                .bind(&tid)
                .bind(&new_id)
                .fetch_one(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: pid_opt.as_deref(),
                        actor_id: &uid,
                        actor_type: "user",
                        action: "memory.upsert",
                        target_type: "long_term_memory",
                        target_id: &new_id,
                        detail: json!({
                            "scope": sc_str,
                            "module": mod_str,
                            "memory_type": mt_str,
                            "dedup_action": dedup_action,
                            "superseded_memory_id": superseded_id,
                            "embedding_space_id": embedded.embedding_space_id,
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok((row, dedup_action, superseded_id, dedup_sim))
            })
        })
        .await
    }

    /// `halfvec(1536)` 向量 + PostgreSQL CJK/BM25 双路 RRF 混合检索（k=60，严格受用户与项目授权谓词约束）。
    pub async fn search_memories(
        &self,
        actor: &ActorContext,
        project_id: Option<&str>,
        tenant_id_hdr: Option<&str>,
        query: SearchMemoriesQuery,
    ) -> Result<SearchMemoriesResponseDto, AppError> {
        let ctx = self.resolve_context(actor, project_id, tenant_id_hdr).await?;
        let q = query.q.trim();
        if q.is_empty() {
            return Err(AppError::BadRequest("search query q is required".to_string()));
        }
        let limit = query.limit.unwrap_or(8).clamp(1, 20);
        let scope_filter = query
            .scope
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(|s| {
                MemoryScope::parse(s)
                    .map(|m| m.as_str().to_string())
                    .ok_or_else(|| AppError::BadRequest(format!("invalid memory scope '{s}'")))
            })
            .transpose()?;
        let module_filter = query
            .module
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(|s| normalize_module(Some(s)));
        let type_filter = query
            .memory_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(|s| {
                MemoryType::parse(s)
                    .map(|m| m.as_str().to_string())
                    .ok_or_else(|| AppError::BadRequest(format!("invalid memory_type '{s}'")))
            })
            .transpose()?;

        let embedding_status = self.embedder.active_embedding_status(&ctx.tenant_id).await;
        let query_emb = self.embedder.embed_text(&ctx.tenant_id, q).await;
        let hits_raw = self
            .execute_hybrid_rrf(
                &ctx,
                q,
                &query_emb,
                scope_filter.as_deref(),
                module_filter.as_deref(),
                type_filter.as_deref(),
                limit,
                query.record_access.unwrap_or(false),
            )
            .await?;

        let prompt_entries: Vec<RecalledMemoryPromptEntry> = hits_raw
            .iter()
            .take(5)
            .map(|(row, scores)| RecalledMemoryPromptEntry {
                id: row.id.clone(),
                scope: MemoryScope::parse(&row.scope).unwrap_or(MemoryScope::User),
                memory_type: MemoryType::parse(&row.memory_type).unwrap_or(MemoryType::Semantic),
                title: row.title.clone(),
                content: row.content.clone(),
                is_pinned: row.is_pinned,
                score: scores.final_score,
            })
            .collect();
        let injected_prompt_preview = format_long_term_memory_prompt(&prompt_entries);

        let hits = hits_raw
            .into_iter()
            .map(|(row, scores)| MemorySearchHitDto {
                memory: Self::row_to_dto(row, &ctx),
                scores,
            })
            .collect();

        Ok(SearchMemoriesResponseDto {
            query: q.to_string(),
            embedding_status,
            hits,
            injected_prompt_preview,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_hybrid_rrf(
        &self,
        ctx: &ResolvedMemoryContext,
        query: &str,
        query_emb: &EmbeddingOutput,
        scope_filter: Option<&str>,
        module_filter: Option<&str>,
        type_filter: Option<&str>,
        limit: usize,
        record_access: bool,
    ) -> Result<Vec<(MemoryRow, HybridScoreBreakdown)>, AppError> {
        let vec_literal = format_pgvector_literal(&query_emb.vector_1536);
        let tsq = build_cjk_or_tsquery(query);
        let like_pattern = format!("%{}%", query.replace('%', "\\%").replace('_', "\\_"));
        let now = self.clock.now();

        let db_scope = match ctx.project_id {
            Some(ref pid) => TenantScope::with_project(ctx.tenant_id.clone(), pid.clone()),
            None => TenantScope::tenant_only(ctx.tenant_id.clone()),
        };

        let tid = ctx.tenant_id.clone();
        let pid_opt = if ctx.can_read_project {
            ctx.project_id.clone()
        } else {
            None
        };
        let uid = ctx.user_id.clone();
        let space_id = query_emb.embedding_space_id.clone();
        let sf = scope_filter.map(str::to_string);
        let mf = module_filter.map(str::to_string);
        let tf = type_filter.map(str::to_string);

        let (vec_rows, lex_rows, pinned_rows) = run_in_tenant_tx(&self.pool, &db_scope, move |tx| {
            Box::pin(async move {
                // 1) 向量召回通道（同 embedding_space_id + 严格授权谓词）
                let vec_hits: Vec<(String, f64)> = sqlx::query_as(
                    "SELECT m.id, (1.0 - (m.embedding <=> $5::halfvec(1536)))::float8 AS sim
                     FROM long_term_memories m
                     WHERE m.tenant_id = $1
                       AND m.status = 'active'
                       AND m.embedding_space_id = $4
                       AND (
                           (m.scope = 'user' AND m.scope_id = $2)
                           OR ($3::text IS NOT NULL AND m.scope = 'project' AND m.scope_id = $3)
                           OR (m.scope = 'tenant' AND m.scope_id = $1)
                       )
                       AND ($6::text IS NULL OR m.scope = $6)
                       AND ($7::text IS NULL OR m.module = $7)
                       AND ($8::text IS NULL OR m.memory_type = $8)
                     ORDER BY m.embedding <=> $5::halfvec(1536) ASC
                     LIMIT 25",
                )
                .bind(&tid)
                .bind(&uid)
                .bind(&pid_opt)
                .bind(&space_id)
                .bind(&vec_literal)
                .bind(&sf)
                .bind(&mf)
                .bind(&tf)
                .fetch_all(&mut **tx)
                .await?;

                // 2) PostgreSQL BM25 / CJK 词法召回通道（同授权谓词）
                let lex_hits: Vec<(String, f64)> = if let Some(ref ts_expr) = tsq {
                    sqlx::query_as(
                        "SELECT m.id,
                                (
                                  COALESCE(ts_rank_cd(m.cjk_tsv, to_tsquery('simple', $4)), 0.0)
                                  + CASE WHEN m.title ILIKE $5 THEN 0.45 ELSE 0.0 END
                                  + CASE WHEN m.content ILIKE $5 THEN 0.25 ELSE 0.0 END
                                )::float8 AS lex_score
                         FROM long_term_memories m
                         WHERE m.tenant_id = $1
                           AND m.status = 'active'
                           AND (
                               (m.scope = 'user' AND m.scope_id = $2)
                               OR ($3::text IS NOT NULL AND m.scope = 'project' AND m.scope_id = $3)
                               OR (m.scope = 'tenant' AND m.scope_id = $1)
                           )
                           AND ($6::text IS NULL OR m.scope = $6)
                           AND ($7::text IS NULL OR m.module = $7)
                           AND ($8::text IS NULL OR m.memory_type = $8)
                           AND (
                               m.cjk_tsv @@ to_tsquery('simple', $4)
                               OR m.title ILIKE $5
                               OR m.content ILIKE $5
                           )
                         ORDER BY lex_score DESC, m.updated_at DESC
                         LIMIT 25",
                    )
                    .bind(&tid)
                    .bind(&uid)
                    .bind(&pid_opt)
                    .bind(ts_expr)
                    .bind(&like_pattern)
                    .bind(&sf)
                    .bind(&mf)
                    .bind(&tf)
                    .fetch_all(&mut **tx)
                    .await?
                } else {
                    Vec::new()
                };

                // 3) 置顶必召回通道（核心红线规范，始终进入候选集）
                let pinned_ids: Vec<(String,)> = sqlx::query_as(
                    "SELECT m.id
                     FROM long_term_memories m
                     WHERE m.tenant_id = $1
                       AND m.status = 'active'
                       AND m.is_pinned = TRUE
                       AND (
                           (m.scope = 'user' AND m.scope_id = $2)
                           OR ($3::text IS NOT NULL AND m.scope = 'project' AND m.scope_id = $3)
                           OR (m.scope = 'tenant' AND m.scope_id = $1)
                       )
                       AND ($4::text IS NULL OR m.scope = $4)
                       AND ($5::text IS NULL OR m.module = $5)
                       AND ($6::text IS NULL OR m.memory_type = $6)
                     ORDER BY m.importance_score DESC, m.updated_at DESC
                     LIMIT 5",
                )
                .bind(&tid)
                .bind(&uid)
                .bind(&pid_opt)
                .bind(&sf)
                .bind(&mf)
                .bind(&tf)
                .fetch_all(&mut **tx)
                .await?;

                let mut candidate_ids: Vec<String> = Vec::new();
                let mut seen: HashSet<String> = HashSet::new();
                for (id, _) in &vec_hits {
                    if seen.insert(id.clone()) {
                        candidate_ids.push(id.clone());
                    }
                }
                for (id, _) in &lex_hits {
                    if seen.insert(id.clone()) {
                        candidate_ids.push(id.clone());
                    }
                }
                for (id,) in &pinned_ids {
                    if seen.insert(id.clone()) {
                        candidate_ids.push(id.clone());
                    }
                }

                let details: Vec<MemoryRow> = if candidate_ids.is_empty() {
                    Vec::new()
                } else {
                    sqlx::query_as(
                        "SELECT m.id, m.tenant_id, m.scope, m.scope_id, m.module, m.memory_type,
                                m.title, m.content, m.tags, m.source_run_id, m.source_run_type,
                                m.embedding_model, m.embedding_space_id, m.embedding_dimensions,
                                m.embedding_provider, m.importance_score, m.is_pinned, m.status,
                                m.superseded_by, m.access_count, m.last_accessed_at,
                                m.created_by, u.display_name AS created_by_name,
                                m.created_at, m.updated_at
                         FROM long_term_memories m
                         LEFT JOIN users u ON u.id = m.created_by
                         WHERE m.tenant_id = $1 AND m.id = ANY($2)",
                    )
                    .bind(&tid)
                    .bind(&candidate_ids)
                    .fetch_all(&mut **tx)
                    .await?
                };

                Ok((vec_hits, lex_hits, details))
            })
        })
        .await?;

        let mut vec_rank_map: HashMap<String, (usize, f32)> = HashMap::new();
        for (idx, (id, sim)) in vec_rows.into_iter().enumerate() {
            // 仅保留有效正相关向量命中（避免毫无关联的负余弦拉入结果）
            if sim > 0.12 {
                vec_rank_map.insert(id, (idx + 1, sim as f32));
            }
        }
        let mut lex_rank_map: HashMap<String, (usize, f32)> = HashMap::new();
        for (idx, (id, score)) in lex_rows.into_iter().enumerate() {
            lex_rank_map.insert(id, (idx + 1, score as f32));
        }

        let mut scored: Vec<(MemoryRow, HybridScoreBreakdown)> = Vec::new();
        for row in pinned_rows {
            let v_hit = vec_rank_map.get(&row.id).copied();
            let l_hit = lex_rank_map.get(&row.id).copied();
            if v_hit.is_none() && l_hit.is_none() && !row.is_pinned {
                continue;
            }
            let decay = compute_time_decay(row.last_accessed_at, now);
            let breakdown = compute_hybrid_score(
                v_hit.map(|(r, _)| r),
                v_hit.map(|(_, s)| s),
                l_hit.map(|(r, _)| r),
                l_hit.map(|(_, s)| s),
                row.importance_score,
                decay,
                row.is_pinned,
            );
            scored.push((row, breakdown));
        }

        scored.sort_by(|a, b| {
            b.1.final_score
                .partial_cmp(&a.1.final_score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.0.is_pinned.cmp(&a.0.is_pinned))
                .then_with(|| b.0.updated_at.cmp(&a.0.updated_at))
        });
        scored.truncate(limit);

        if record_access && !scored.is_empty() {
            let hit_ids: Vec<String> = scored.iter().map(|(r, _)| r.id.clone()).collect();
            self.spawn_touch_access_counts(ctx.tenant_id.clone(), hit_ids);
        }

        Ok(scored)
    }

    fn spawn_touch_access_counts(&self, tenant_id: String, ids: Vec<String>) {
        let pool = self.pool.clone();
        let now = self.clock.now();
        tokio::spawn(async move {
            let scope = TenantScope::tenant_only(tenant_id.clone());
            let _ = run_in_tenant_tx(&pool, &scope, move |tx| {
                Box::pin(async move {
                    sqlx::query(
                        "UPDATE long_term_memories
                         SET access_count = access_count + 1, last_accessed_at = $3
                         WHERE tenant_id = $1 AND id = ANY($2)",
                    )
                    .bind(&tenant_id)
                    .bind(&ids)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;
                    Ok(())
                })
            })
            .await;
        });
    }

    /// 在线编辑记忆正文/标题/类型/置顶/归档（内容变更时自动重新向量化，并严格校验归属与角色权限）。
    pub async fn update_memory(
        &self,
        actor: &ActorContext,
        project_id: Option<&str>,
        tenant_id_hdr: Option<&str>,
        mem_id: &str,
        req: UpdateMemoryRequest,
    ) -> Result<LongTermMemoryDto, AppError> {
        let ctx = self.resolve_context(actor, project_id, tenant_id_hdr).await?;
        let db_scope = match ctx.project_id {
            Some(ref pid) => TenantScope::with_project(ctx.tenant_id.clone(), pid.clone()),
            None => TenantScope::tenant_only(ctx.tenant_id.clone()),
        };

        let existing = self.load_authorized_memory_for_write(&ctx, mem_id).await?;

        let new_content_raw = req.content.as_deref().unwrap_or(&existing.content).trim();
        if new_content_raw.len() < 4 || new_content_raw.chars().count() > 4000 {
            return Err(AppError::BadRequest(
                "memory content must be between 4 and 4000 characters".to_string(),
            ));
        }
        let (safe_content, _) = redact_memory_secrets(new_content_raw);
        let new_title_raw = req.title.as_deref().unwrap_or(&existing.title);
        let (safe_title, _) =
            redact_memory_secrets(&derive_title_if_empty(new_title_raw, &safe_content));
        let new_module = req
            .module
            .as_deref()
            .map(|m| normalize_module(Some(m)))
            .unwrap_or_else(|| existing.module.clone());
        let new_type = match req.memory_type.as_deref() {
            Some(t) => MemoryType::parse(t)
                .ok_or_else(|| AppError::BadRequest(format!("invalid memory_type '{t}'")))?
                .as_str()
                .to_string(),
            None => existing.memory_type.clone(),
        };
        let existing_tags: Vec<String> =
            serde_json::from_value(existing.tags.clone()).unwrap_or_default();
        let new_tags = req
            .tags
            .as_deref()
            .map(sanitize_tags)
            .unwrap_or(existing_tags);
        let new_importance = req
            .importance_score
            .map(|v| v.clamp(0.1, 1.0))
            .unwrap_or(existing.importance_score);
        let new_pinned = req.is_pinned.unwrap_or(existing.is_pinned);
        let new_status = match req.status.as_deref() {
            Some(s) => normalize_status(s)
                .ok_or_else(|| AppError::BadRequest(format!("invalid status '{s}'")))?
                .to_string(),
            None => existing.status.clone(),
        };

        let content_changed = req.title.is_some() || req.content.is_some() || req.tags.is_some();
        let re_embedded = if content_changed {
            let embed_input = if new_tags.is_empty() {
                format!("{safe_title}\n{safe_content}")
            } else {
                format!("{safe_title}\n{safe_content}\n标签: {}", new_tags.join(", "))
            };
            Some(self.embedder.embed_text(&ctx.tenant_id, &embed_input).await)
        } else {
            None
        };

        let now = self.clock.now();
        let cjk_text = build_cjk_search_text(&safe_title, &safe_content, &new_tags);
        let content_hash = compute_content_hash(&safe_title, &safe_content);
        let tags_json = json!(new_tags);
        let tid = ctx.tenant_id.clone();
        let pid_opt = ctx.project_id.clone();
        let uid = ctx.user_id.clone();
        let mid = mem_id.to_string();

        let updated = run_in_tenant_tx(&self.pool, &db_scope, move |tx| {
            Box::pin(async move {
                if let Some(emb) = re_embedded {
                    let vec_lit = format_pgvector_literal(&emb.vector_1536);
                    sqlx::query(
                        "UPDATE long_term_memories
                         SET title = $3, content = $4, module = $5, memory_type = $6,
                             tags = $7, importance_score = $8, is_pinned = $9, status = $10,
                             cjk_search_text = $11, content_hash = $12,
                             embedding_model = $13, embedding_space_id = $14,
                             embedding_dimensions = $15, embedding_provider = $16,
                             embedding = $17::halfvec(1536),
                             updated_by = $18, updated_at = $19
                         WHERE tenant_id = $1 AND id = $2",
                    )
                    .bind(&tid)
                    .bind(&mid)
                    .bind(&safe_title)
                    .bind(&safe_content)
                    .bind(&new_module)
                    .bind(&new_type)
                    .bind(&tags_json)
                    .bind(new_importance)
                    .bind(new_pinned)
                    .bind(&new_status)
                    .bind(&cjk_text)
                    .bind(&content_hash)
                    .bind(&emb.model_name)
                    .bind(&emb.embedding_space_id)
                    .bind(emb.original_dimensions)
                    .bind(&emb.provider_kind)
                    .bind(&vec_lit)
                    .bind(&uid)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;
                } else {
                    sqlx::query(
                        "UPDATE long_term_memories
                         SET module = $3, memory_type = $4, importance_score = $5,
                             is_pinned = $6, status = $7, updated_by = $8, updated_at = $9
                         WHERE tenant_id = $1 AND id = $2",
                    )
                    .bind(&tid)
                    .bind(&mid)
                    .bind(&new_module)
                    .bind(&new_type)
                    .bind(new_importance)
                    .bind(new_pinned)
                    .bind(&new_status)
                    .bind(&uid)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;
                }

                let row: MemoryRow = sqlx::query_as(
                    "SELECT m.id, m.tenant_id, m.scope, m.scope_id, m.module, m.memory_type,
                            m.title, m.content, m.tags, m.source_run_id, m.source_run_type,
                            m.embedding_model, m.embedding_space_id, m.embedding_dimensions,
                            m.embedding_provider, m.importance_score, m.is_pinned, m.status,
                            m.superseded_by, m.access_count, m.last_accessed_at,
                            m.created_by, u.display_name AS created_by_name,
                            m.created_at, m.updated_at
                     FROM long_term_memories m
                     LEFT JOIN users u ON u.id = m.created_by
                     WHERE m.tenant_id = $1 AND m.id = $2",
                )
                .bind(&tid)
                .bind(&mid)
                .fetch_one(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: pid_opt.as_deref(),
                        actor_id: &uid,
                        actor_type: "user",
                        action: "memory.update",
                        target_type: "long_term_memory",
                        target_id: &mid,
                        detail: json!({
                            "re_embedded": content_changed,
                            "is_pinned": new_pinned,
                            "status": new_status,
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(row)
            })
        })
        .await?;

        Ok(Self::row_to_dto(updated, &ctx))
    }

    pub async fn delete_memory(
        &self,
        actor: &ActorContext,
        project_id: Option<&str>,
        tenant_id_hdr: Option<&str>,
        mem_id: &str,
    ) -> Result<(), AppError> {
        let ctx = self.resolve_context(actor, project_id, tenant_id_hdr).await?;
        let existing = self.load_authorized_memory_for_write(&ctx, mem_id).await?;
        let db_scope = match ctx.project_id {
            Some(ref pid) => TenantScope::with_project(ctx.tenant_id.clone(), pid.clone()),
            None => TenantScope::tenant_only(ctx.tenant_id.clone()),
        };
        let tid = ctx.tenant_id.clone();
        let pid_opt = ctx.project_id.clone();
        let uid = ctx.user_id.clone();
        let mid = existing.id.clone();
        let scope_label = existing.scope.clone();

        run_in_tenant_tx(&self.pool, &db_scope, move |tx| {
            Box::pin(async move {
                sqlx::query("DELETE FROM long_term_memories WHERE tenant_id = $1 AND id = $2")
                    .bind(&tid)
                    .bind(&mid)
                    .execute(&mut **tx)
                    .await?;
                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: pid_opt.as_deref(),
                        actor_id: &uid,
                        actor_type: "user",
                        action: "memory.delete",
                        target_type: "long_term_memory",
                        target_id: &mid,
                        detail: json!({ "scope": scope_label }),
                        client_ip: None,
                    },
                )
                .await?;
                Ok(())
            })
        })
        .await
    }

    /// 显式共享：将本人私有记忆复制/去重沉淀到当前已授权项目共享记忆库（绝不隐式自动提升隐私范围）。
    pub async fn promote_memory_to_project(
        &self,
        actor: &ActorContext,
        project_id: &str,
        mem_id: &str,
    ) -> Result<CreateMemoryResultDto, AppError> {
        let ctx = self.resolve_context(actor, Some(project_id), None).await?;
        if !ctx.can_write_project {
            return Err(AppError::Forbidden(
                "project edit/run permission required to promote memory to project".to_string(),
            ));
        }
        let target_pid = ctx
            .project_id
            .clone()
            .ok_or_else(|| AppError::BadRequest("X-Project-Id is required".to_string()))?;

        let existing = self.load_authorized_memory_for_write(&ctx, mem_id).await?;
        if existing.scope != "user" || existing.scope_id != ctx.user_id {
            return Err(AppError::BadRequest(
                "only your own private user memories can be promoted to project scope".to_string(),
            ));
        }

        let tags: Vec<String> = serde_json::from_value(existing.tags).unwrap_or_default();
        let embed_input = if tags.is_empty() {
            format!("{}\n{}", existing.title, existing.content)
        } else {
            format!(
                "{}\n{}\n标签: {}",
                existing.title,
                existing.content,
                tags.join(", ")
            )
        };
        let embedded = self.embedder.embed_text(&ctx.tenant_id, &embed_input).await;
        let mem_type = MemoryType::parse(&existing.memory_type).unwrap_or(MemoryType::Episodic);

        let (row, dedup_action, superseded_id, dedup_sim) = self
            .persist_memory_with_dedup(
                &ctx.tenant_id,
                Some(&target_pid),
                MemoryScope::Project,
                &target_pid,
                &existing.module,
                mem_type,
                &existing.title,
                &existing.content,
                &tags,
                existing.importance_score,
                false,
                existing.source_run_id.as_deref(),
                existing.source_run_type.as_deref(),
                &ctx.user_id,
                true,
                embedded,
            )
            .await?;

        Ok(CreateMemoryResultDto {
            memory: Self::row_to_dto(row, &ctx),
            dedup_action,
            superseded_memory_id: superseded_id,
            dedup_similarity: dedup_sim,
            secret_redacted: false,
        })
    }

    async fn load_authorized_memory_for_write(
        &self,
        ctx: &ResolvedMemoryContext,
        mem_id: &str,
    ) -> Result<MemoryRow, AppError> {
        let db_scope = match ctx.project_id {
            Some(ref pid) => TenantScope::with_project(ctx.tenant_id.clone(), pid.clone()),
            None => TenantScope::tenant_only(ctx.tenant_id.clone()),
        };
        let tid = ctx.tenant_id.clone();
        let mid = mem_id.to_string();

        let row: Option<MemoryRow> = run_in_tenant_tx(&self.pool, &db_scope, move |tx| {
            Box::pin(async move {
                sqlx::query_as(
                    "SELECT m.id, m.tenant_id, m.scope, m.scope_id, m.module, m.memory_type,
                            m.title, m.content, m.tags, m.source_run_id, m.source_run_type,
                            m.embedding_model, m.embedding_space_id, m.embedding_dimensions,
                            m.embedding_provider, m.importance_score, m.is_pinned, m.status,
                            m.superseded_by, m.access_count, m.last_accessed_at,
                            m.created_by, u.display_name AS created_by_name,
                            m.created_at, m.updated_at
                     FROM long_term_memories m
                     LEFT JOIN users u ON u.id = m.created_by
                     WHERE m.tenant_id = $1 AND m.id = $2",
                )
                .bind(&tid)
                .bind(&mid)
                .fetch_optional(&mut **tx)
                .await
                .map_err(AppError::from)
            })
        })
        .await?;

        let Some(r) = row else {
            return Err(AppError::NotFound);
        };

        // 严格防越权：不可见的他人私有记忆或未授权项目记忆统一返回 NotFound（不泄露标题或存在性）
        match r.scope.as_str() {
            "user" => {
                if r.scope_id != ctx.user_id {
                    return Err(AppError::NotFound);
                }
            }
            "project" => {
                if ctx.project_id.as_deref() != Some(r.scope_id.as_str()) || !ctx.can_read_project {
                    return Err(AppError::NotFound);
                }
                let allowed = ctx.is_project_maintainer
                    || (ctx.can_write_project
                        && r.created_by.as_deref() == Some(ctx.user_id.as_str()));
                if !allowed {
                    return Err(AppError::Forbidden(
                        "only project maintainer or the creator can modify this project memory"
                            .to_string(),
                    ));
                }
            }
            "tenant" => {
                if !ctx.is_tenant_admin {
                    return Err(AppError::Forbidden(
                        "tenant owner or admin permission required to modify tenant global memory"
                            .to_string(),
                    ));
                }
            }
            _ => return Err(AppError::NotFound),
        }

        Ok(r)
    }

    /// 供云端 Agent（真机执行 / Agent Studio 调试 / 需求拆分）在启动瞬间执行严格授权的长期记忆混合召回：
    /// 仅检索 `(当前租户全局 + 当前已授权项目 + 当前操作者本人私有)`，并异步递增 `access_count`。
    pub async fn recall_for_agent_prompt(
        &self,
        tenant_id: &str,
        project_id: &str,
        user_id: &str,
        module: Option<&str>,
        query: &str,
        limit: usize,
    ) -> (Vec<String>, Vec<AgentRecalledMemorySummary>, String) {
        let q = query.trim();
        if q.is_empty() {
            return (Vec::new(), Vec::new(), String::new());
        }
        let ctx = ResolvedMemoryContext {
            tenant_id: tenant_id.to_string(),
            project_id: Some(project_id.to_string()),
            user_id: user_id.to_string(),
            is_tenant_admin: false,
            can_read_project: true,
            can_write_project: false,
            is_project_maintainer: false,
        };
        let query_emb = self.embedder.embed_text(tenant_id, q).await;
        let mod_filter = module.map(|m| normalize_module(Some(m)));
        let hits = match self
            .execute_hybrid_rrf(
                &ctx,
                q,
                &query_emb,
                None,
                mod_filter.as_deref(),
                None,
                limit.clamp(1, 8),
                true,
            )
            .await
        {
            Ok(h) => h,
            Err(err) => {
                warn!(error = ?err, "agent long-term memory recall failed; continuing without memory block");
                return (Vec::new(), Vec::new(), String::new());
            }
        };

        if hits.is_empty() {
            return (Vec::new(), Vec::new(), String::new());
        }

        let ids: Vec<String> = hits.iter().map(|(r, _)| r.id.clone()).collect();
        let summaries: Vec<AgentRecalledMemorySummary> = hits
            .iter()
            .map(|(r, sc)| AgentRecalledMemorySummary {
                id: r.id.clone(),
                scope: r.scope.clone(),
                memory_type: r.memory_type.clone(),
                title: r.title.clone(),
                final_score: sc.final_score,
                is_pinned: r.is_pinned,
            })
            .collect();
        let entries: Vec<RecalledMemoryPromptEntry> = hits
            .iter()
            .map(|(r, sc)| RecalledMemoryPromptEntry {
                id: r.id.clone(),
                scope: MemoryScope::parse(&r.scope).unwrap_or(MemoryScope::User),
                memory_type: MemoryType::parse(&r.memory_type).unwrap_or(MemoryType::Semantic),
                title: r.title.clone(),
                content: r.content.clone(),
                is_pinned: r.is_pinned,
                score: sc.final_score,
            })
            .collect();
        let prompt_block = format_long_term_memory_prompt(&entries);
        (ids, summaries, prompt_block)
    }

    /// 供前端/接口手动从某次已授权的设备 Agent 运行记录中提炼并入库长期记忆（默认落入个人私有记忆库）。
    pub async fn extract_from_device_run(
        &self,
        actor: &ActorContext,
        project_id: &str,
        req: ExtractFromRunRequest,
    ) -> Result<ExtractFromRunResultDto, AppError> {
        let ctx = self.resolve_context(actor, Some(project_id), None).await?;
        let target_scope = match req.scope.as_deref().and_then(MemoryScope::parse) {
            Some(MemoryScope::Project) if ctx.can_write_project => MemoryScope::Project,
            Some(MemoryScope::Tenant) if ctx.is_tenant_admin => MemoryScope::Tenant,
            _ => MemoryScope::User,
        };
        let target_scope_id = match target_scope {
            MemoryScope::User => ctx.user_id.clone(),
            MemoryScope::Project => project_id.to_string(),
            MemoryScope::Tenant => ctx.tenant_id.clone(),
        };

        let transcript = self
            .load_authorized_device_run_transcript(&ctx, project_id, &req.run_id)
            .await?;

        let candidates = self
            .embedder
            .extract_memories_from_transcript(&ctx.tenant_id, "test", &transcript)
            .await;

        let mut results = Vec::new();
        for cand in candidates {
            let embed_input = if cand.tags.is_empty() {
                format!("{}\n{}", cand.title, cand.content)
            } else {
                format!(
                    "{}\n{}\n标签: {}",
                    cand.title,
                    cand.content,
                    cand.tags.join(", ")
                )
            };
            let embedded = self.embedder.embed_text(&ctx.tenant_id, &embed_input).await;
            let (row, dedup_action, superseded_id, dedup_sim) = self
                .persist_memory_with_dedup(
                    &ctx.tenant_id,
                    Some(project_id),
                    target_scope,
                    &target_scope_id,
                    &cand.module,
                    cand.memory_type,
                    &cand.title,
                    &cand.content,
                    &cand.tags,
                    cand.importance_score,
                    false,
                    Some(&req.run_id),
                    Some("device_agent_run"),
                    &ctx.user_id,
                    true,
                    embedded,
                )
                .await?;
            results.push(CreateMemoryResultDto {
                memory: Self::row_to_dto(row, &ctx),
                dedup_action,
                superseded_memory_id: superseded_id,
                dedup_similarity: dedup_sim,
                secret_redacted: false,
            });
        }

        Ok(ExtractFromRunResultDto {
            run_id: req.run_id,
            extracted_count: results.len(),
            results,
        })
    }

    async fn load_authorized_device_run_transcript(
        &self,
        ctx: &ResolvedMemoryContext,
        project_id: &str,
        run_id: &str,
    ) -> Result<String, AppError> {
        let db_scope = TenantScope::with_project(ctx.tenant_id.clone(), project_id.to_string());
        let tid = ctx.tenant_id.clone();
        let pid = project_id.to_string();
        let uid = ctx.user_id.clone();
        let rid = run_id.to_string();

        #[derive(sqlx::FromRow)]
        struct RunHead {
            goal: String,
            status: String,
            verdict: Option<String>,
            mode: String,
            agent_name: Option<String>,
            test_case_title: Option<String>,
        }
        #[derive(sqlx::FromRow)]
        struct StepRow {
            step_index: i32,
            thought: String,
            receipt_summary: String,
            receipt_ok: bool,
        }

        run_in_tenant_tx(&self.pool, &db_scope, move |tx| {
            Box::pin(async move {
                let head: Option<RunHead> = sqlx::query_as(
                    "SELECT goal, status, verdict, mode, agent_name, test_case_title
                     FROM device_agent_runs
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3
                       AND (visibility_scope = 'project' OR owner_user_id = $4)",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&rid)
                .bind(&uid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(h) = head else {
                    return Err(AppError::NotFound);
                };

                let steps: Vec<StepRow> = sqlx::query_as(
                    "SELECT step_index, thought, receipt_summary, receipt_ok
                     FROM device_agent_steps
                     WHERE tenant_id = $1 AND run_id = $2
                     ORDER BY step_index ASC
                     LIMIT 25",
                )
                .bind(&tid)
                .bind(&rid)
                .fetch_all(&mut **tx)
                .await?;

                let mut lines = vec![
                    format!("任务目标：{}", h.goal),
                    format!("执行模式：{}，状态：{}", h.mode, h.status),
                ];
                if let Some(a) = h.agent_name {
                    lines.push(format!("执行智能体：{a}"));
                }
                if let Some(tc) = h.test_case_title {
                    lines.push(format!("关联测试用例：{tc}"));
                }
                if let Some(v) = h.verdict {
                    lines.push(format!("最终结论：{v}"));
                }
                for st in steps {
                    lines.push(format!(
                        "Step {} [{}]: {} -> {}",
                        st.step_index,
                        if st.receipt_ok { "OK" } else { "ERR" },
                        st.thought,
                        st.receipt_summary
                    ));
                }
                Ok(lines.join("\n"))
            })
        })
        .await
    }

    /// 供 `DeviceAgentService` 在运行结束时异步触发：仅写入任务归属者的个人私有记忆（`scope = 'user'`），
    /// 自动去重/覆盖（`cosine > 0.88`），绝不阻断主运行收尾，也不越权自动共享至项目。
    pub fn spawn_async_extract_from_run(
        &self,
        tenant_id: String,
        project_id: String,
        owner_user_id: String,
        run_id: String,
        transcript: String,
    ) {
        let svc = self.clone();
        tokio::spawn(async move {
            let candidates = svc
                .embedder
                .extract_memories_from_transcript(&tenant_id, "test", &transcript)
                .await;
            let mut saved = 0usize;
            for cand in candidates {
                let embed_input = format!("{}\n{}", cand.title, cand.content);
                let embedded = svc.embedder.embed_text(&tenant_id, &embed_input).await;
                match svc
                    .persist_memory_with_dedup(
                        &tenant_id,
                        Some(&project_id),
                        MemoryScope::User,
                        &owner_user_id,
                        &cand.module,
                        cand.memory_type,
                        &cand.title,
                        &cand.content,
                        &cand.tags,
                        cand.importance_score,
                        false,
                        Some(&run_id),
                        Some("device_agent_run"),
                        &owner_user_id,
                        true,
                        embedded,
                    )
                    .await
                {
                    Ok((row, action, _, _)) => {
                        saved += 1;
                        info!(
                            run_id = %run_id,
                            memory_id = %row.id,
                            action = %action,
                            "async extracted long-term memory from completed device agent run"
                        );
                    }
                    Err(err) => {
                        warn!(run_id = %run_id, error = ?err, "failed persisting extracted memory");
                    }
                }
            }
            if saved > 0 {
                info!(run_id = %run_id, saved, "completed post-run long-term memory extraction");
            }
        });
    }
}
