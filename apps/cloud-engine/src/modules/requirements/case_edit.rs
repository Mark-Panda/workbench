use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Postgres, Transaction};

use crate::error::AppError;
use crate::infra::db::{run_in_tenant_tx, TenantScope};
use crate::modules::audit::{append_audit_log, NewAuditEntry};
use crate::modules::authz::domain::PermissionKey;
use crate::modules::identity::domain::{ActorContext, UserActor};
use crate::modules::requirements::case_edit_agent::{
    CaseEditAgentItem, CaseEditAgentRequest, CaseEditContextCase, CaseEditTurn,
};
use crate::modules::requirements::case_editing::{
    enqueue_case_sync_tx, has_unresolved_conflict_tx, insert_case_revision_tx, validate_platform,
    validate_steps_spec, validate_title, NewCaseRevision, PendingSync,
};
use crate::modules::requirements::connectors::{BaseRecordFields, ConnectorError};
use crate::modules::requirements::service::{BaseSyncItemStatusDto, RequirementsService};

const MAX_SCOPE_CASES: usize = 100;
const MAX_SESSION_MESSAGES: usize = 100;
const MAX_MESSAGE_CHARS: usize = 4_000;
const MAX_AGENT_ITEMS: usize = 50;
const MAX_CONTEXT_CASES: usize = 60;

#[derive(Debug, Clone, Deserialize)]
pub struct CreateCaseEditSessionRequest {
    #[serde(default)]
    pub case_ids: Vec<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SendCaseEditMessageRequest {
    pub content: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApplyCaseProposalRequest {
    #[serde(default)]
    pub item_ids: Option<Vec<String>>,
    #[serde(default)]
    pub allow_partial: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaseEditMessageDto {
    pub id: String,
    pub role: String,
    pub content: String,
    pub proposal_id: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CaseContentSnapshot {
    pub title: String,
    pub acceptance_id: Option<String>,
    pub module_path: Option<String>,
    pub platform: String,
    pub preconditions: Option<String>,
    pub steps_spec: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalItem {
    pub item_id: String,
    pub action: String,
    pub case_id: Option<String>,
    pub base_revision: Option<i32>,
    pub before: Option<CaseContentSnapshot>,
    pub after: Option<CaseContentSnapshot>,
    pub changed_fields: Vec<String>,
    pub change_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProposalItemDto {
    #[serde(flatten)]
    pub item: ProposalItem,
    pub current_revision: Option<i32>,
    pub stale: bool,
    pub case_title: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaseChangeProposalDto {
    pub id: String,
    pub session_id: String,
    pub status: String,
    pub summary: String,
    pub items: Vec<ProposalItemDto>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub applied_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaseEditSessionDto {
    pub id: String,
    pub prd_document_id: String,
    pub title: String,
    pub status: String,
    pub scope_case_ids: Vec<String>,
    pub agent_id: Option<String>,
    pub agent_name: Option<String>,
    pub messages: Vec<CaseEditMessageDto>,
    pub proposal: Option<CaseChangeProposalDto>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaseEditSessionSummaryDto {
    pub id: String,
    pub prd_document_id: String,
    pub title: String,
    pub status: String,
    pub agent_id: Option<String>,
    pub agent_name: Option<String>,
    pub scope_case_ids: Vec<String>,
    pub latest_proposal_status: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProposalConflictDto {
    pub item_id: String,
    pub case_id: Option<String>,
    pub reason: String,
    pub base_revision: Option<i32>,
    pub current_revision: Option<i32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProposalApplyResultDto {
    pub proposal: CaseChangeProposalDto,
    pub applied_item_ids: Vec<String>,
    pub conflicts: Vec<ProposalConflictDto>,
    pub sync_results: Vec<BaseSyncItemStatusDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaseChangeProposalRejectDto {
    pub proposal: CaseChangeProposalDto,
}

#[derive(sqlx::FromRow)]
struct SessionRow {
    id: String,
    prd_id: String,
    agent_id: Option<String>,
    agent_name: Option<String>,
    title: String,
    scope_case_ids: Value,
    status: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct MessageRow {
    id: String,
    role: String,
    content: String,
    proposal_id: Option<String>,
    created_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow, Clone)]
struct ProposalRow {
    id: String,
    session_id: String,
    status: String,
    summary: String,
    items: Value,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    applied_at: Option<DateTime<Utc>>,
}

#[derive(sqlx::FromRow)]
struct CaseRow {
    id: String,
    owner_user_id: Option<String>,
    visibility_scope: String,
    acceptance_id: Option<String>,
    title: String,
    module_path: Option<String>,
    platform: String,
    preconditions: Option<String>,
    steps_spec: Value,
    review_status: String,
    revision: i32,
    base_record_id: Option<String>,
    sync_status: String,
}

impl CaseRow {
    fn visible_to(&self, user_id: &str) -> bool {
        self.visibility_scope == "project" || self.owner_user_id.as_deref() == Some(user_id)
    }

    fn archived(&self) -> bool {
        self.review_status == "archived" || self.sync_status == "archived"
    }

    fn snapshot(&self) -> CaseContentSnapshot {
        CaseContentSnapshot {
            title: self.title.clone(),
            acceptance_id: self.acceptance_id.clone(),
            module_path: self.module_path.clone(),
            platform: self.platform.clone(),
            preconditions: self.preconditions.clone(),
            steps_spec: self.steps_spec.clone(),
        }
    }
}

struct PrdContext {
    id: String,
    title: String,
    acceptance_ids: Vec<String>,
}

struct ResolvedCaseEditAgent {
    id: String,
    name: String,
    system_prompt: String,
    temperature: f32,
    timeout_seconds: i32,
}

fn require_user(actor: &ActorContext) -> Result<&UserActor, AppError> {
    actor.as_user().ok_or_else(|| {
        AppError::Forbidden("human user identity required for case edit session".to_string())
    })
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn parse_scope_case_ids(raw: &Value) -> Vec<String> {
    match raw {
        Value::Array(items) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

fn normalize_optional_field(raw: Option<&str>) -> Option<Option<String>> {
    raw.map(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn normalize_reason(raw: Option<&str>, default: &str) -> String {
    let value = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default);
    truncate_chars(value, 500)
}

fn validate_acceptance_id(
    prd: &PrdContext,
    new_value: Option<&str>,
    old_value: Option<&str>,
) -> Result<(), AppError> {
    if let Some(acc) = new_value {
        if Some(acc) != old_value
            && !prd.acceptance_ids.is_empty()
            && !prd.acceptance_ids.iter().any(|id| id == acc)
        {
            return Err(AppError::BadRequest(
                "acceptance_id does not belong to the linked requirement".to_string(),
            ));
        }
    }
    Ok(())
}

async fn load_prd_visible_tx(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    prd_id: &str,
    user_id: &str,
) -> Result<PrdContext, AppError> {
    #[derive(sqlx::FromRow)]
    struct Row {
        id: String,
        title: String,
        parsed_features: Value,
        visibility_scope: String,
        owner_user_id: Option<String>,
    }
    let row: Option<Row> = sqlx::query_as(
        "SELECT id, title, COALESCE(parsed_features, '[]'::jsonb) AS parsed_features,
                visibility_scope, owner_user_id
         FROM prd_documents
         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(prd_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Err(AppError::NotFound);
    };
    if row.visibility_scope != "project" && row.owner_user_id.as_deref() != Some(user_id) {
        return Err(AppError::NotFound);
    }
    let acceptance_ids = match row.parsed_features {
        Value::Array(items) => items
            .into_iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    };
    Ok(PrdContext {
        id: row.id,
        title: row.title,
        acceptance_ids,
    })
}

async fn load_prd_cases_tx(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    prd_id: &str,
    user_id: &str,
    scope_case_ids: &[String],
) -> Result<Vec<CaseRow>, AppError> {
    let rows: Vec<CaseRow> = sqlx::query_as(
        "SELECT id, owner_user_id, visibility_scope, prd_id, acceptance_id, title, module_path,
                platform, preconditions, steps_spec, review_status, revision, base_record_id,
                sync_status
         FROM test_cases
         WHERE tenant_id = $1 AND project_id = $2 AND prd_id = $3
           AND review_status <> 'archived' AND sync_status <> 'archived'
           AND (visibility_scope = 'project' OR owner_user_id = $4)
         ORDER BY created_at ASC, id ASC",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(prd_id)
    .bind(user_id)
    .fetch_all(&mut **tx)
    .await?;
    if scope_case_ids.is_empty() {
        Ok(rows)
    } else {
        Ok(rows
            .into_iter()
            .filter(|row| scope_case_ids.iter().any(|id| id == &row.id))
            .collect())
    }
}

async fn enrich_proposal_tx(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    proposal: ProposalRow,
) -> Result<CaseChangeProposalDto, AppError> {
    let items: Vec<ProposalItem> = serde_json::from_value(proposal.items).unwrap_or_default();
    let case_ids: Vec<String> = items
        .iter()
        .filter_map(|item| item.case_id.clone())
        .collect();
    let mut current: std::collections::HashMap<String, (i32, String)> =
        std::collections::HashMap::new();
    if !case_ids.is_empty() {
        let rows: Vec<(String, i32, String)> = sqlx::query_as(
            "SELECT id, revision, title FROM test_cases
             WHERE tenant_id = $1 AND project_id = $2 AND id = ANY($3)",
        )
        .bind(tenant_id)
        .bind(project_id)
        .bind(&case_ids)
        .fetch_all(&mut **tx)
        .await?;
        for (id, revision, title) in rows {
            current.insert(id, (revision, title));
        }
    }

    let dto_items = items
        .into_iter()
        .map(|item| {
            let current_row = item
                .case_id
                .as_ref()
                .and_then(|id| current.get(id).cloned());
            let current_revision = current_row.as_ref().map(|(rev, _)| *rev);
            let stale = item.action != "create"
                && item.base_revision.is_some()
                && current_revision != item.base_revision;
            let case_title = current_row
                .map(|(_, title)| title)
                .or_else(|| item.before.as_ref().map(|b| b.title.clone()))
                .or_else(|| item.after.as_ref().map(|a| a.title.clone()));
            ProposalItemDto {
                item,
                current_revision,
                stale,
                case_title,
            }
        })
        .collect();

    Ok(CaseChangeProposalDto {
        id: proposal.id,
        session_id: proposal.session_id,
        status: proposal.status,
        summary: proposal.summary,
        items: dto_items,
        created_at: proposal.created_at,
        updated_at: proposal.updated_at,
        applied_at: proposal.applied_at,
    })
}

async fn load_session_dto_tx(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    owner_user_id: &str,
    session_id: &str,
) -> Result<Option<CaseEditSessionDto>, AppError> {
    let session: Option<SessionRow> = sqlx::query_as(
        "SELECT id, prd_id, owner_user_id, agent_id, agent_name, title, scope_case_ids,
                status, created_at, updated_at
         FROM case_edit_sessions
         WHERE tenant_id = $1 AND project_id = $2 AND id = $3 AND owner_user_id = $4",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(session_id)
    .bind(owner_user_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(session) = session else {
        return Ok(None);
    };

    let messages: Vec<MessageRow> = sqlx::query_as(
        "SELECT id, role, content, proposal_id, created_at
         FROM case_edit_messages
         WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3
         ORDER BY created_at ASC, id ASC",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(&session.id)
    .fetch_all(&mut **tx)
    .await?;

    let proposal: Option<ProposalRow> = sqlx::query_as(
        "SELECT id, session_id, status, summary, items, created_at, updated_at, applied_at
         FROM case_change_proposals
         WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3
         ORDER BY created_at DESC, id DESC
         LIMIT 1",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(&session.id)
    .fetch_optional(&mut **tx)
    .await?;
    let proposal = match proposal {
        Some(p) => Some(enrich_proposal_tx(tx, tenant_id, project_id, p).await?),
        None => None,
    };

    Ok(Some(CaseEditSessionDto {
        id: session.id,
        prd_document_id: session.prd_id,
        title: session.title,
        status: session.status,
        scope_case_ids: parse_scope_case_ids(&session.scope_case_ids),
        agent_id: session.agent_id,
        agent_name: session.agent_name,
        messages: messages
            .into_iter()
            .take(MAX_SESSION_MESSAGES)
            .map(|m| CaseEditMessageDto {
                id: m.id,
                role: m.role,
                content: m.content,
                proposal_id: m.proposal_id,
                created_at: m.created_at,
            })
            .collect(),
        proposal,
        created_at: session.created_at,
        updated_at: session.updated_at,
    }))
}

impl RequirementsService {
    async fn resolve_case_edit_agent(
        &self,
        tenant_id: &str,
        project_id: &str,
        user_id: &str,
        requested_agent_id: Option<&str>,
    ) -> Result<Option<ResolvedCaseEditAgent>, AppError> {
        let scope = TenantScope::with_project(tenant_id.to_string(), project_id.to_string());
        let tid = tenant_id.to_string();
        let pid = project_id.to_string();
        let uid = user_id.to_string();
        let requested = requested_agent_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct Row {
                    id: String,
                    name: String,
                    system_prompt: String,
                    temperature: f32,
                    timeout_seconds: i32,
                    model_mode: String,
                }
                let row: Option<Row> = if let Some(aid) = requested {
                    let found: Option<Row> = sqlx::query_as(
                        "SELECT id, name, system_prompt, temperature, timeout_seconds, model_mode
                         FROM agents
                         WHERE tenant_id = $1 AND id = $2 AND enabled = TRUE
                           AND (project_id IS NULL OR project_id = $3)
                           AND (
                               visibility_scope = 'tenant'
                               OR (visibility_scope = 'project' AND project_id = $3)
                               OR (visibility_scope = 'private' AND created_by = $4)
                           )",
                    )
                    .bind(&tid)
                    .bind(&aid)
                    .bind(&pid)
                    .bind(&uid)
                    .fetch_optional(&mut **tx)
                    .await?;
                    if found.is_none() {
                        return Err(AppError::BadRequest(
                            "指定的用例修改 Agent 不存在、未启用或无权访问".to_string(),
                        ));
                    }
                    found
                } else {
                    sqlx::query_as(
                        "SELECT id, name, system_prompt, temperature, timeout_seconds, model_mode
                         FROM agents
                         WHERE tenant_id = $1 AND enabled = TRUE
                           AND (project_id IS NULL OR project_id = $2)
                           AND (id = 'agt_builtin_case_editor' OR category = 'case_edit')
                           AND (
                               visibility_scope = 'tenant'
                               OR (visibility_scope = 'project' AND project_id = $2)
                               OR (visibility_scope = 'private' AND created_by = $3)
                           )
                         ORDER BY (id = 'agt_builtin_case_editor') DESC, is_builtin DESC, updated_at DESC
                         LIMIT 1",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&uid)
                    .fetch_optional(&mut **tx)
                    .await?
                };

                match row {
                    Some(r) if r.model_mode == "explicit" => Err(AppError::BadRequest(
                        "用例修改连接器暂不支持显式模型绑定，请使用默认模型".to_string(),
                    )),
                    Some(r) => Ok(Some(ResolvedCaseEditAgent {
                        id: r.id,
                        name: r.name,
                        system_prompt: r.system_prompt,
                        temperature: r.temperature,
                        timeout_seconds: r.timeout_seconds,
                    })),
                    None => Ok(None),
                }
            })
        })
        .await
    }

    pub async fn create_case_edit_session(
        &self,
        actor: &ActorContext,
        project_id: &str,
        prd_id: &str,
        req: CreateCaseEditSessionRequest,
    ) -> Result<CaseEditSessionDto, AppError> {
        let user = require_user(actor)?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::RequirementsEdit)?;

        let mut scope_case_ids: Vec<String> = req
            .case_ids
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        scope_case_ids.sort();
        scope_case_ids.dedup();
        if scope_case_ids.len() > MAX_SCOPE_CASES {
            return Err(AppError::BadRequest(format!(
                "at most {MAX_SCOPE_CASES} cases can be scoped in one session"
            )));
        }
        let requested_title = req.title.unwrap_or_default().trim().to_string();
        if requested_title.chars().count() > 200 {
            return Err(AppError::BadRequest(
                "title must be at most 200 characters".to_string(),
            ));
        }
        let agent = self
            .resolve_case_edit_agent(
                &authz.tenant_id,
                &authz.project_id,
                &user.user_id,
                req.agent_id.as_deref(),
            )
            .await?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let uid = user.user_id.clone();
        let prd_id_owned = prd_id.to_string();
        let now = self.clock.now();
        let agent_id = agent.as_ref().map(|a| a.id.clone());
        let agent_name = agent.as_ref().map(|a| a.name.clone());
        let scope_ids_for_tx = scope_case_ids.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let prd = load_prd_visible_tx(tx, &tid, &pid, &prd_id_owned, &uid).await?;
                if !scope_ids_for_tx.is_empty() {
                    let allowed: Vec<CaseRow> =
                        load_prd_cases_tx(tx, &tid, &pid, &prd_id_owned, &uid, &scope_ids_for_tx)
                            .await?;
                    if allowed.len() != scope_ids_for_tx.len() {
                        return Err(AppError::NotFound);
                    }
                }
                let session_id = format!("ces_{}", ulid::Ulid::generate());
                let title = if requested_title.is_empty() {
                    format!("{} 用例修改对话", prd.title)
                } else {
                    requested_title.clone()
                };
                sqlx::query(
                    "INSERT INTO case_edit_sessions
                        (id, tenant_id, project_id, prd_id, owner_user_id, agent_id, agent_name,
                         title, scope_case_ids, status, created_at, updated_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'active', $10, $10)",
                )
                .bind(&session_id)
                .bind(&tid)
                .bind(&pid)
                .bind(&prd_id_owned)
                .bind(&uid)
                .bind(&agent_id)
                .bind(&agent_name)
                .bind(&title)
                .bind(json!(scope_ids_for_tx))
                .bind(now)
                .execute(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: &uid,
                        actor_type: "user",
                        action: "case_edit.session.create",
                        target_type: "case_edit_session",
                        target_id: &session_id,
                        detail: json!({
                            "prd_document_id": prd_id_owned,
                            "agent_id": agent_id,
                            "scope_case_count": scope_ids_for_tx.len(),
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                load_session_dto_tx(tx, &tid, &pid, &uid, &session_id)
                    .await?
                    .ok_or(AppError::NotFound)
            })
        })
        .await
    }

    pub async fn list_case_edit_sessions(
        &self,
        actor: &ActorContext,
        project_id: &str,
        prd_id: &str,
    ) -> Result<Vec<CaseEditSessionSummaryDto>, AppError> {
        let user = require_user(actor)?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::RequirementsRead)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let uid = user.user_id.clone();
        let prd_id_owned = prd_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let _prd = load_prd_visible_tx(tx, &tid, &pid, &prd_id_owned, &uid).await?;
                #[derive(sqlx::FromRow)]
                struct SummaryRow {
                    id: String,
                    prd_id: String,
                    title: String,
                    status: String,
                    agent_id: Option<String>,
                    agent_name: Option<String>,
                    scope_case_ids: Value,
                    latest_proposal_status: Option<String>,
                    created_at: DateTime<Utc>,
                    updated_at: DateTime<Utc>,
                }
                let rows: Vec<SummaryRow> = sqlx::query_as(
                    "SELECT s.id, s.prd_id, s.title, s.status, s.agent_id, s.agent_name,
                            s.scope_case_ids,
                            (SELECT p.status FROM case_change_proposals p
                              WHERE p.tenant_id = s.tenant_id AND p.project_id = s.project_id
                                AND p.session_id = s.id
                              ORDER BY p.created_at DESC, p.id DESC LIMIT 1) AS latest_proposal_status,
                            s.created_at, s.updated_at
                     FROM case_edit_sessions s
                     WHERE s.tenant_id = $1 AND s.project_id = $2 AND s.prd_id = $3
                       AND s.owner_user_id = $4
                     ORDER BY s.updated_at DESC, s.id DESC
                     LIMIT 20",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&prd_id_owned)
                .bind(&uid)
                .fetch_all(&mut **tx)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| CaseEditSessionSummaryDto {
                        id: row.id,
                        prd_document_id: row.prd_id,
                        title: row.title,
                        status: row.status,
                        agent_id: row.agent_id,
                        agent_name: row.agent_name,
                        scope_case_ids: parse_scope_case_ids(&row.scope_case_ids),
                        latest_proposal_status: row.latest_proposal_status,
                        created_at: row.created_at,
                        updated_at: row.updated_at,
                    })
                    .collect())
            })
        })
        .await
    }

    pub async fn get_case_edit_session(
        &self,
        actor: &ActorContext,
        project_id: &str,
        session_id: &str,
    ) -> Result<CaseEditSessionDto, AppError> {
        let user = require_user(actor)?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::RequirementsRead)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let uid = user.user_id.clone();
        let sid = session_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                load_session_dto_tx(tx, &tid, &pid, &uid, &sid)
                    .await?
                    .ok_or(AppError::NotFound)
            })
        })
        .await
    }

    pub async fn send_case_edit_message(
        &self,
        actor: &ActorContext,
        project_id: &str,
        session_id: &str,
        req: SendCaseEditMessageRequest,
    ) -> Result<CaseEditSessionDto, AppError> {
        let user = require_user(actor)?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::RequirementsEdit)?;

        let content = req.content.trim().to_string();
        if content.is_empty() {
            return Err(AppError::BadRequest(
                "message content must not be empty".to_string(),
            ));
        }
        if content.chars().count() > MAX_MESSAGE_CHARS {
            return Err(AppError::BadRequest(format!(
                "message content must be at most {MAX_MESSAGE_CHARS} characters"
            )));
        }

        struct PreparedTurn {
            prd_id: String,
            prd_title: String,
            acceptance_ids: Vec<String>,
            scope_cases: Vec<CaseEditContextCase>,
            conversation: Vec<CaseEditTurn>,
            agent_id: Option<String>,
            scope_case_ids: Vec<String>,
        }

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let uid = user.user_id.clone();
        let sid = session_id.to_string();
        let now = self.clock.now();

        let prepared = run_in_tenant_tx(&self.pool, &scope, {
            let tid = tid.clone();
            let pid = pid.clone();
            let uid = uid.clone();
            let sid = sid.clone();
            let content = content.clone();
            move |tx| {
                Box::pin(async move {
                    let session: Option<SessionRow> = sqlx::query_as(
                        "SELECT id, prd_id, owner_user_id, agent_id, agent_name, title,
                                scope_case_ids, status, created_at, updated_at
                         FROM case_edit_sessions
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3 AND owner_user_id = $4
                         FOR UPDATE",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&sid)
                    .bind(&uid)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let Some(session) = session else {
                        return Err(AppError::NotFound);
                    };
                    if session.status != "active" {
                        return Err(AppError::Conflict(
                            "case edit session is closed".to_string(),
                        ));
                    }
                    let prd = load_prd_visible_tx(tx, &tid, &pid, &session.prd_id, &uid).await?;
                    let scope_case_ids = parse_scope_case_ids(&session.scope_case_ids);
                    let cases =
                        load_prd_cases_tx(tx, &tid, &pid, &session.prd_id, &uid, &scope_case_ids)
                            .await?;

                    let message_id = format!("cem_{}", ulid::Ulid::generate());
                    sqlx::query(
                        "INSERT INTO case_edit_messages
                            (id, tenant_id, project_id, session_id, role, content, created_at)
                         VALUES ($1, $2, $3, $4, 'user', $5, $6)",
                    )
                    .bind(&message_id)
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&sid)
                    .bind(&content)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;
                    sqlx::query(
                        "UPDATE case_edit_sessions SET updated_at = $4
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&sid)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;

                    let messages: Vec<MessageRow> = sqlx::query_as(
                        "SELECT id, role, content, proposal_id, created_at
                         FROM case_edit_messages
                         WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3
                         ORDER BY created_at ASC, id ASC",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&sid)
                    .fetch_all(&mut **tx)
                    .await?;
                    let conversation: Vec<CaseEditTurn> = messages
                        .iter()
                        .rev()
                        .take(20)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .map(|m| CaseEditTurn {
                            role: m.role.clone(),
                            content: truncate_chars(&m.content, 2_000),
                        })
                        .collect();
                    let scope_cases: Vec<CaseEditContextCase> = cases
                        .iter()
                        .take(MAX_CONTEXT_CASES)
                        .map(|c| CaseEditContextCase {
                            case_id: c.id.clone(),
                            revision: c.revision,
                            title: c.title.clone(),
                            acceptance_id: c.acceptance_id.clone(),
                            module_path: c.module_path.clone(),
                            platform: c.platform.clone(),
                            preconditions: c.preconditions.clone(),
                            steps_spec: c.steps_spec.clone(),
                            review_status: c.review_status.clone(),
                        })
                        .collect();

                    Ok(PreparedTurn {
                        prd_id: prd.id.clone(),
                        prd_title: prd.title.clone(),
                        acceptance_ids: prd.acceptance_ids.clone(),
                        scope_cases,
                        conversation,
                        agent_id: session.agent_id.clone(),
                        scope_case_ids,
                    })
                })
            }
        })
        .await?;

        let agent = self
            .resolve_case_edit_agent(
                &authz.tenant_id,
                &authz.project_id,
                &user.user_id,
                prepared.agent_id.as_deref(),
            )
            .await?;
        let agent_request = CaseEditAgentRequest {
            instruction: content.clone(),
            prd_id: prepared.prd_id.clone(),
            prd_title: prepared.prd_title.clone(),
            acceptance_ids: prepared.acceptance_ids.clone(),
            scope_cases: prepared.scope_cases.clone(),
            conversation: prepared.conversation.clone(),
            agent_system_prompt: agent.as_ref().map(|a| a.system_prompt.clone()),
            temperature: agent.as_ref().map(|a| a.temperature),
        };
        let timeout_secs = agent
            .as_ref()
            .map(|a| a.timeout_seconds.clamp(10, 120))
            .unwrap_or(60) as u64;
        let output = tokio::time::timeout(
            Duration::from_secs(timeout_secs),
            self.case_edit_agent.propose(agent_request),
        )
        .await
        .map_err(|_| AppError::ServiceUnavailable("用例修改 Agent 调用超时".to_string()))?
        .map_err(|err| {
            let msg = match err {
                ConnectorError::Unavailable(m) | ConnectorError::TimeoutOutcomeUnknown(m) => m,
            };
            AppError::ServiceUnavailable(msg)
        })?;

        let tid2 = authz.tenant_id.clone();
        let pid2 = authz.project_id.clone();
        let uid2 = user.user_id.clone();
        let sid2 = session_id.to_string();
        let agent_id2 = agent.as_ref().map(|a| a.id.clone());
        let agent_name2 = agent.as_ref().map(|a| a.name.clone());
        let now2 = self.clock.now();

        run_in_tenant_tx(&self.pool, &scope, {
            let tid = tid2.clone();
            let pid = pid2.clone();
            let uid = uid2.clone();
            let sid = sid2.clone();
            let agent_id = agent_id2.clone();
            let agent_name = agent_name2.clone();
            let scope_case_ids = prepared.scope_case_ids.clone();
            let output = output.clone();
            let now = now2;
            move |tx| {
                Box::pin(async move {
                    let session: Option<SessionRow> = sqlx::query_as(
                        "SELECT id, prd_id, owner_user_id, agent_id, agent_name, title,
                                scope_case_ids, status, created_at, updated_at
                         FROM case_edit_sessions
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3 AND owner_user_id = $4
                         FOR UPDATE",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&sid)
                    .bind(&uid)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let Some(session) = session else {
                        return Err(AppError::NotFound);
                    };
                    if session.status != "active" {
                        return Err(AppError::Conflict(
                            "case edit session is closed".to_string(),
                        ));
                    }
                    let prd = load_prd_visible_tx(tx, &tid, &pid, &session.prd_id, &uid).await?;
                    let current_cases = load_prd_cases_tx(
                        tx,
                        &tid,
                        &pid,
                        &session.prd_id,
                        &uid,
                        &scope_case_ids,
                    )
                    .await?;
                    let allowed_ids: std::collections::HashSet<String> = current_cases
                        .iter()
                        .map(|c| c.id.clone())
                        .collect();
                    let case_map: std::collections::HashMap<String, &CaseRow> =
                        current_cases.iter().map(|c| (c.id.clone(), c)).collect();

                    let mut proposal_items: Vec<ProposalItem> = Vec::new();
                    let mut skipped = 0usize;
                    for raw_item in output.items.iter().take(MAX_AGENT_ITEMS) {
                        match normalize_proposal_item(
                            raw_item,
                            &prd,
                            &allowed_ids,
                            &case_map,
                        ) {
                            Ok(Some(item)) => proposal_items.push(item),
                            Ok(None) => skipped += 1,
                            Err(_) => skipped += 1,
                        }
                    }

                    let mut summary = if output.summary.trim().is_empty() {
                        format!("已生成 {} 条用例修改提案。", proposal_items.len())
                    } else {
                        truncate_chars(output.summary.trim(), 2_000)
                    };
                    if skipped > 0 {
                        summary.push_str(&format!("（已忽略 {skipped} 条无效修改项）"));
                    }
                    if proposal_items.is_empty() {
                        summary.push_str(" 未生成可应用的修改项。");
                    }

                    sqlx::query(
                        "UPDATE case_change_proposals
                         SET status = 'superseded', updated_at = $4
                         WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3
                           AND status IN ('pending', 'partially_applied')",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&sid)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;

                    let proposal_id = format!("ccp_{}", ulid::Ulid::generate());
                    let items_json = serde_json::to_value(&proposal_items)
                        .map_err(|e| AppError::Internal(e.into()))?;
                    sqlx::query(
                        "INSERT INTO case_change_proposals
                            (id, tenant_id, project_id, prd_id, session_id, owner_user_id,
                             status, summary, items, model_info, created_at, updated_at)
                         VALUES ($1, $2, $3, $4, $5, $6, 'pending', $7, $8, $9, $10, $10)",
                    )
                    .bind(&proposal_id)
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&session.prd_id)
                    .bind(&sid)
                    .bind(&uid)
                    .bind(&summary)
                    .bind(&items_json)
                    .bind(&output.model_info)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;

                    sqlx::query(
                        "INSERT INTO usage_ledger
                            (id, tenant_id, project_id, resource_kind, quantity,
                             unit_cost_usd, ref_run_id, recorded_at)
                         VALUES ($1, $2, $3, 'llm.case_edit', 1, 0, NULL, $4)",
                    )
                    .bind(format!("usg_{}", ulid::Ulid::generate()))
                    .bind(&tid)
                    .bind(&pid)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;

                    let message_id = format!("cem_{}", ulid::Ulid::generate());
                    sqlx::query(
                        "INSERT INTO case_edit_messages
                            (id, tenant_id, project_id, session_id, role, content, proposal_id, created_at)
                         VALUES ($1, $2, $3, $4, 'assistant', $5, $6, $7)",
                    )
                    .bind(&message_id)
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&sid)
                    .bind(&summary)
                    .bind(&proposal_id)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;

                    sqlx::query(
                        "UPDATE case_edit_sessions
                         SET agent_id = COALESCE(agent_id, $4),
                             agent_name = COALESCE(agent_name, $5),
                             updated_at = $6
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&sid)
                    .bind(&agent_id)
                    .bind(&agent_name)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;

                    load_session_dto_tx(tx, &tid, &pid, &uid, &sid)
                        .await?
                        .ok_or(AppError::NotFound)
                })
            }
        })
        .await
    }

    pub async fn apply_case_change_proposal(
        &self,
        actor: &ActorContext,
        project_id: &str,
        proposal_id: &str,
        req: ApplyCaseProposalRequest,
    ) -> Result<ProposalApplyResultDto, AppError> {
        let user = require_user(actor)?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::RequirementsEdit)?;

        let selected_ids: Option<Vec<String>> = req.item_ids.map(|ids| {
            ids.into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        });
        if selected_ids.as_ref().is_some_and(|ids| ids.is_empty()) {
            return Err(AppError::BadRequest(
                "item_ids must not be empty when provided".to_string(),
            ));
        }
        let allow_partial = req.allow_partial;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let uid = user.user_id.clone();
        let proposal_id_owned = proposal_id.to_string();
        let now = self.clock.now();
        let default_target = self.default_base_target.clone();

        struct ApplyTxOutcome {
            proposal: CaseChangeProposalDto,
            applied_item_ids: Vec<String>,
            conflicts: Vec<ProposalConflictDto>,
            syncs: Vec<(String, PendingSync)>,
        }

        let outcome = run_in_tenant_tx(&self.pool, &scope, {
            let tid = tid.clone();
            let pid = pid.clone();
            let uid = uid.clone();
            let proposal_id_owned = proposal_id_owned.clone();
            let selected_ids = selected_ids.clone();
            let default_target = default_target.clone();
            move |tx| {
                Box::pin(async move {
                    let proposal: Option<ProposalRow> = sqlx::query_as(
                        "SELECT id, session_id, status, summary, items, created_at, updated_at, applied_at
                         FROM case_change_proposals
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3 AND owner_user_id = $4
                         FOR UPDATE",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&proposal_id_owned)
                    .bind(&uid)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let Some(proposal) = proposal else {
                        return Err(AppError::NotFound);
                    };
                    if !matches!(proposal.status.as_str(), "pending" | "partially_applied") {
                        return Err(AppError::Conflict(
                            "proposal is not pending or partially applied".to_string(),
                        ));
                    }

                    let prd_id: String = sqlx::query_scalar(
                        "SELECT prd_id FROM case_change_proposals
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&proposal.id)
                    .fetch_one(&mut **tx)
                    .await?;
                    let prd = load_prd_visible_tx(tx, &tid, &pid, &prd_id, &uid).await?;

                    let items: Vec<ProposalItem> = serde_json::from_value(proposal.items.clone())
                        .map_err(|e| {
                            AppError::Internal(anyhow::anyhow!(
                                "invalid proposal items payload: {e}"
                            ))
                        })?;
                    let selected: Vec<&ProposalItem> = match &selected_ids {
                        Some(ids) => items
                            .iter()
                            .filter(|item| ids.iter().any(|id| id == &item.item_id))
                            .collect(),
                        None => items.iter().collect(),
                    };
                    if selected.is_empty() {
                        return Err(AppError::BadRequest(
                            "no matching proposal items to apply".to_string(),
                        ));
                    }

                    let mut applied_item_ids: Vec<String> = Vec::new();
                    let mut conflicts: Vec<ProposalConflictDto> = Vec::new();
                    let mut syncs: Vec<(String, PendingSync)> = Vec::new();

                    for item in selected {
                        match item.action.as_str() {
                            "update" => {
                                let Some(case_id) = item.case_id.as_deref() else {
                                    conflicts.push(ProposalConflictDto {
                                        item_id: item.item_id.clone(),
                                        case_id: None,
                                        reason: "missing_case_id".to_string(),
                                        base_revision: item.base_revision,
                                        current_revision: None,
                                    });
                                    continue;
                                };
                                let row: Option<CaseRow> = sqlx::query_as(
                                    "SELECT id, owner_user_id, visibility_scope, prd_id, acceptance_id,
                                            title, module_path, platform, preconditions, steps_spec,
                                            review_status, revision, base_record_id, sync_status
                                     FROM test_cases
                                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3
                                     FOR UPDATE",
                                )
                                .bind(&tid)
                                .bind(&pid)
                                .bind(case_id)
                                .fetch_optional(&mut **tx)
                                .await?;
                                let Some(row) = row else {
                                    conflicts.push(ProposalConflictDto {
                                        item_id: item.item_id.clone(),
                                        case_id: Some(case_id.to_string()),
                                        reason: "case_not_found".to_string(),
                                        base_revision: item.base_revision,
                                        current_revision: None,
                                    });
                                    continue;
                                };
                                if !row.visible_to(&uid) {
                                    conflicts.push(ProposalConflictDto {
                                        item_id: item.item_id.clone(),
                                        case_id: Some(case_id.to_string()),
                                        reason: "case_not_visible".to_string(),
                                        base_revision: item.base_revision,
                                        current_revision: Some(row.revision),
                                    });
                                    continue;
                                }
                                if row.archived() {
                                    conflicts.push(ProposalConflictDto {
                                        item_id: item.item_id.clone(),
                                        case_id: Some(case_id.to_string()),
                                        reason: "case_archived".to_string(),
                                        base_revision: item.base_revision,
                                        current_revision: Some(row.revision),
                                    });
                                    continue;
                                }
                                if item.base_revision != Some(row.revision) {
                                    conflicts.push(ProposalConflictDto {
                                        item_id: item.item_id.clone(),
                                        case_id: Some(case_id.to_string()),
                                        reason: "revision_mismatch".to_string(),
                                        base_revision: item.base_revision,
                                        current_revision: Some(row.revision),
                                    });
                                    continue;
                                }
                                if has_unresolved_conflict_tx(tx, &tid, &pid, &row.id).await? {
                                    conflicts.push(ProposalConflictDto {
                                        item_id: item.item_id.clone(),
                                        case_id: Some(case_id.to_string()),
                                        reason: "unresolved_sync_conflict".to_string(),
                                        base_revision: item.base_revision,
                                        current_revision: Some(row.revision),
                                    });
                                    continue;
                                }
                                let Some(after) = item.after.as_ref() else {
                                    conflicts.push(ProposalConflictDto {
                                        item_id: item.item_id.clone(),
                                        case_id: Some(case_id.to_string()),
                                        reason: "missing_after_payload".to_string(),
                                        base_revision: item.base_revision,
                                        current_revision: Some(row.revision),
                                    });
                                    continue;
                                };
                                let title = after.title.trim().to_string();
                                validate_title(&title)?;
                                let platform = validate_platform(&after.platform)?;
                                validate_steps_spec(&after.steps_spec)?;
                                validate_acceptance_id(
                                    &prd,
                                    after.acceptance_id.as_deref(),
                                    row.acceptance_id.as_deref(),
                                )?;

                                let new_revision = row.revision + 1;
                                let updated = sqlx::query(
                                    "UPDATE test_cases
                                     SET title = $4, acceptance_id = $5, module_path = $6,
                                         platform = $7, preconditions = $8, steps_spec = $9,
                                         revision = $10, updated_at = $11
                                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3
                                       AND revision = $12",
                                )
                                .bind(&tid)
                                .bind(&pid)
                                .bind(&row.id)
                                .bind(&title)
                                .bind(&after.acceptance_id)
                                .bind(&after.module_path)
                                .bind(&platform)
                                .bind(&after.preconditions)
                                .bind(&after.steps_spec)
                                .bind(new_revision)
                                .bind(now)
                                .bind(row.revision)
                                .execute(&mut **tx)
                                .await?;
                                if updated.rows_affected() == 0 {
                                    conflicts.push(ProposalConflictDto {
                                        item_id: item.item_id.clone(),
                                        case_id: Some(row.id.clone()),
                                        reason: "revision_mismatch".to_string(),
                                        base_revision: item.base_revision,
                                        current_revision: Some(row.revision),
                                    });
                                    continue;
                                }
                                let change_reason =
                                    normalize_reason(item.change_reason.as_deref(), "agent edit");
                                insert_case_revision_tx(
                                    tx,
                                    NewCaseRevision {
                                        tenant_id: &tid,
                                        project_id: &pid,
                                        case_id: &row.id,
                                        revision: new_revision,
                                        title: &title,
                                        acceptance_id: after.acceptance_id.as_deref(),
                                        module_path: after.module_path.as_deref(),
                                        platform: &platform,
                                        preconditions: after.preconditions.as_deref(),
                                        steps_spec: &after.steps_spec,
                                        source: "agent_edit",
                                        change_reason: Some(&change_reason),
                                        created_by: Some(&uid),
                                        agent_run_id: Some(&proposal.id),
                                        created_at: now,
                                    },
                                )
                                .await?;

                                let pending = enqueue_case_sync_tx(
                                    tx,
                                    &tid,
                                    &pid,
                                    &row.id,
                                    new_revision,
                                    row.base_record_id.as_deref(),
                                    BaseRecordFields {
                                        case_id: row.id.clone(),
                                        acceptance_id: after
                                            .acceptance_id
                                            .clone()
                                            .unwrap_or_default(),
                                        title: title.clone(),
                                        revision: new_revision,
                                        steps_spec: after.steps_spec.clone(),
                                    },
                                    default_target.as_ref(),
                                    "agent_edit",
                                    now,
                                )
                                .await?;
                                if let Some(pending) = pending {
                                    syncs.push((row.id.clone(), pending));
                                }

                                append_audit_log(
                                    tx,
                                    NewAuditEntry {
                                        tenant_id: &tid,
                                        project_id: Some(&pid),
                                        actor_id: &uid,
                                        actor_type: "user",
                                        action: "test_case.agent_edit_applied",
                                        target_type: "test_case",
                                        target_id: &row.id,
                                        detail: json!({
                                            "proposal_id": proposal.id,
                                            "item_id": item.item_id,
                                            "revision_before": row.revision,
                                            "revision_after": new_revision,
                                            "changed_fields": item.changed_fields,
                                            "change_reason": change_reason,
                                        }),
                                        client_ip: None,
                                    },
                                )
                                .await?;
                                applied_item_ids.push(item.item_id.clone());
                            }
                            "create" => {
                                let Some(after) = item.after.as_ref() else {
                                    conflicts.push(ProposalConflictDto {
                                        item_id: item.item_id.clone(),
                                        case_id: None,
                                        reason: "missing_after_payload".to_string(),
                                        base_revision: None,
                                        current_revision: None,
                                    });
                                    continue;
                                };
                                let title = after.title.trim().to_string();
                                validate_title(&title)?;
                                validate_steps_spec(&after.steps_spec)?;
                                let platform = validate_platform(&after.platform)?;
                                validate_acceptance_id(&prd, after.acceptance_id.as_deref(), None)?;
                                let new_case_id = format!("tc_{}", ulid::Ulid::generate());
                                sqlx::query(
                                    "INSERT INTO test_cases
                                        (id, tenant_id, project_id, owner_user_id, visibility_scope,
                                         prd_id, title, module_path, platform, preconditions,
                                         steps_spec, review_status, revision, acceptance_id,
                                         created_at, updated_at)
                                     VALUES ($1, $2, $3, $4, 'private', $5, $6, $7, $8, $9, $10,
                                             'draft', 1, $11, $12, $12)",
                                )
                                .bind(&new_case_id)
                                .bind(&tid)
                                .bind(&pid)
                                .bind(&uid)
                                .bind(&prd.id)
                                .bind(&title)
                                .bind(&after.module_path)
                                .bind(&platform)
                                .bind(&after.preconditions)
                                .bind(&after.steps_spec)
                                .bind(&after.acceptance_id)
                                .bind(now)
                                .execute(&mut **tx)
                                .await?;
                                let change_reason =
                                    normalize_reason(item.change_reason.as_deref(), "agent create");
                                insert_case_revision_tx(
                                    tx,
                                    NewCaseRevision {
                                        tenant_id: &tid,
                                        project_id: &pid,
                                        case_id: &new_case_id,
                                        revision: 1,
                                        title: &title,
                                        acceptance_id: after.acceptance_id.as_deref(),
                                        module_path: after.module_path.as_deref(),
                                        platform: &platform,
                                        preconditions: after.preconditions.as_deref(),
                                        steps_spec: &after.steps_spec,
                                        source: "agent_edit",
                                        change_reason: Some(&change_reason),
                                        created_by: Some(&uid),
                                        agent_run_id: Some(&proposal.id),
                                        created_at: now,
                                    },
                                )
                                .await?;
                                append_audit_log(
                                    tx,
                                    NewAuditEntry {
                                        tenant_id: &tid,
                                        project_id: Some(&pid),
                                        actor_id: &uid,
                                        actor_type: "user",
                                        action: "test_case.agent_created",
                                        target_type: "test_case",
                                        target_id: &new_case_id,
                                        detail: json!({
                                            "proposal_id": proposal.id,
                                            "item_id": item.item_id,
                                            "title": title,
                                            "platform": platform,
                                        }),
                                        client_ip: None,
                                    },
                                )
                                .await?;
                                applied_item_ids.push(item.item_id.clone());
                            }
                            "archive" => {
                                let Some(case_id) = item.case_id.as_deref() else {
                                    conflicts.push(ProposalConflictDto {
                                        item_id: item.item_id.clone(),
                                        case_id: None,
                                        reason: "missing_case_id".to_string(),
                                        base_revision: item.base_revision,
                                        current_revision: None,
                                    });
                                    continue;
                                };
                                let row: Option<CaseRow> = sqlx::query_as(
                                    "SELECT id, owner_user_id, visibility_scope, prd_id, acceptance_id,
                                            title, module_path, platform, preconditions, steps_spec,
                                            review_status, revision, base_record_id, sync_status
                                     FROM test_cases
                                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3
                                     FOR UPDATE",
                                )
                                .bind(&tid)
                                .bind(&pid)
                                .bind(case_id)
                                .fetch_optional(&mut **tx)
                                .await?;
                                let Some(row) = row else {
                                    conflicts.push(ProposalConflictDto {
                                        item_id: item.item_id.clone(),
                                        case_id: Some(case_id.to_string()),
                                        reason: "case_not_found".to_string(),
                                        base_revision: item.base_revision,
                                        current_revision: None,
                                    });
                                    continue;
                                };
                                if !row.visible_to(&uid) {
                                    conflicts.push(ProposalConflictDto {
                                        item_id: item.item_id.clone(),
                                        case_id: Some(case_id.to_string()),
                                        reason: "case_not_visible".to_string(),
                                        base_revision: item.base_revision,
                                        current_revision: Some(row.revision),
                                    });
                                    continue;
                                }
                                if row.archived() {
                                    conflicts.push(ProposalConflictDto {
                                        item_id: item.item_id.clone(),
                                        case_id: Some(case_id.to_string()),
                                        reason: "case_archived".to_string(),
                                        base_revision: item.base_revision,
                                        current_revision: Some(row.revision),
                                    });
                                    continue;
                                }
                                if item.base_revision != Some(row.revision) {
                                    conflicts.push(ProposalConflictDto {
                                        item_id: item.item_id.clone(),
                                        case_id: Some(case_id.to_string()),
                                        reason: "revision_mismatch".to_string(),
                                        base_revision: item.base_revision,
                                        current_revision: Some(row.revision),
                                    });
                                    continue;
                                }
                                if has_unresolved_conflict_tx(tx, &tid, &pid, &row.id).await? {
                                    conflicts.push(ProposalConflictDto {
                                        item_id: item.item_id.clone(),
                                        case_id: Some(case_id.to_string()),
                                        reason: "unresolved_sync_conflict".to_string(),
                                        base_revision: item.base_revision,
                                        current_revision: Some(row.revision),
                                    });
                                    continue;
                                }
                                sqlx::query(
                                    "UPDATE test_cases
                                     SET review_status = 'archived', sync_status = 'archived',
                                         updated_at = $4
                                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                                )
                                .bind(&tid)
                                .bind(&pid)
                                .bind(&row.id)
                                .bind(now)
                                .execute(&mut **tx)
                                .await?;
                                append_audit_log(
                                    tx,
                                    NewAuditEntry {
                                        tenant_id: &tid,
                                        project_id: Some(&pid),
                                        actor_id: &uid,
                                        actor_type: "user",
                                        action: "test_case.agent_archived",
                                        target_type: "test_case",
                                        target_id: &row.id,
                                        detail: json!({
                                            "proposal_id": proposal.id,
                                            "item_id": item.item_id,
                                            "revision": row.revision,
                                        }),
                                        client_ip: None,
                                    },
                                )
                                .await?;
                                applied_item_ids.push(item.item_id.clone());
                            }
                            other => {
                                conflicts.push(ProposalConflictDto {
                                    item_id: item.item_id.clone(),
                                    case_id: item.case_id.clone(),
                                    reason: format!("unsupported_action:{other}"),
                                    base_revision: item.base_revision,
                                    current_revision: None,
                                });
                            }
                        }
                    }

                    if !allow_partial && !conflicts.is_empty() {
                        return Err(AppError::Conflict(format!(
                            "{} proposal item(s) are stale or conflicted; reload and retry",
                            conflicts.len()
                        )));
                    }

                    let remaining: Vec<ProposalItem> = items
                        .into_iter()
                        .filter(|item| !applied_item_ids.iter().any(|id| id == &item.item_id))
                        .collect();
                    let new_status = if !applied_item_ids.is_empty() && remaining.is_empty() {
                        "applied"
                    } else if !applied_item_ids.is_empty() {
                        "partially_applied"
                    } else {
                        proposal.status.as_str()
                    };
                    let remaining_json = serde_json::to_value(&remaining)
                        .map_err(|e| AppError::Internal(e.into()))?;
                    let applied_at = if new_status == "applied" {
                        Some(now)
                    } else {
                        proposal.applied_at
                    };
                    sqlx::query(
                        "UPDATE case_change_proposals
                         SET items = $5, status = $6, updated_at = $7, applied_at = $8,
                             applied_by = CASE WHEN $6 <> 'pending' THEN $9 ELSE applied_by END
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3 AND owner_user_id = $4",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&proposal.id)
                    .bind(&uid)
                    .bind(&remaining_json)
                    .bind(new_status)
                    .bind(now)
                    .bind(applied_at)
                    .bind(&uid)
                    .execute(&mut **tx)
                    .await?;

                    if !applied_item_ids.is_empty() {
                        append_audit_log(
                            tx,
                            NewAuditEntry {
                                tenant_id: &tid,
                                project_id: Some(&pid),
                                actor_id: &uid,
                                actor_type: "user",
                                action: "case_change_proposal.applied",
                                target_type: "case_change_proposal",
                                target_id: &proposal.id,
                                detail: json!({
                                    "applied_item_ids": applied_item_ids,
                                    "remaining_item_count": remaining.len(),
                                    "status": new_status,
                                }),
                                client_ip: None,
                            },
                        )
                        .await?;
                    }

                    let proposal_dto = enrich_proposal_tx(
                        tx,
                        &tid,
                        &pid,
                        ProposalRow {
                            items: remaining_json,
                            status: new_status.to_string(),
                            updated_at: now,
                            applied_at,
                            ..proposal
                        },
                    )
                    .await?;

                    Ok(ApplyTxOutcome {
                        proposal: proposal_dto,
                        applied_item_ids,
                        conflicts,
                        syncs,
                    })
                })
            }
        })
        .await?;

        let mut sync_results = Vec::with_capacity(outcome.syncs.len());
        for (case_id, pending) in outcome.syncs {
            let status = self
                .flush_pending_sync(&authz.tenant_id, &authz.project_id, &case_id, pending)
                .await?;
            sync_results.push(status);
        }

        Ok(ProposalApplyResultDto {
            proposal: outcome.proposal,
            applied_item_ids: outcome.applied_item_ids,
            conflicts: outcome.conflicts,
            sync_results,
        })
    }

    pub async fn reject_case_change_proposal(
        &self,
        actor: &ActorContext,
        project_id: &str,
        proposal_id: &str,
    ) -> Result<CaseChangeProposalRejectDto, AppError> {
        let user = require_user(actor)?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::RequirementsEdit)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let uid = user.user_id.clone();
        let proposal_id_owned = proposal_id.to_string();
        let now = self.clock.now();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let proposal: Option<ProposalRow> = sqlx::query_as(
                    "SELECT id, session_id, status, summary, items, created_at, updated_at, applied_at
                     FROM case_change_proposals
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3 AND owner_user_id = $4
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&proposal_id_owned)
                .bind(&uid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(proposal) = proposal else {
                    return Err(AppError::NotFound);
                };
                if !matches!(proposal.status.as_str(), "pending" | "partially_applied") {
                    return Err(AppError::Conflict(
                        "proposal is not pending or partially applied".to_string(),
                    ));
                }
                sqlx::query(
                    "UPDATE case_change_proposals
                     SET status = 'rejected', updated_at = $4
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&proposal_id_owned)
                .bind(now)
                .execute(&mut **tx)
                .await?;
                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: &uid,
                        actor_type: "user",
                        action: "case_change_proposal.rejected",
                        target_type: "case_change_proposal",
                        target_id: &proposal_id_owned,
                        detail: json!({ "item_count": proposal.items.as_array().map(|a| a.len()).unwrap_or(0) }),
                        client_ip: None,
                    },
                )
                .await?;
                let dto = enrich_proposal_tx(
                    tx,
                    &tid,
                    &pid,
                    ProposalRow {
                        status: "rejected".to_string(),
                        updated_at: now,
                        ..proposal
                    },
                )
                .await?;
                Ok(CaseChangeProposalRejectDto { proposal: dto })
            })
        })
        .await
    }

    /// 用例修改 Agent 黄金用例集评估：使用固定输入对比当前连接器/提示的输出，不写业务数据。
    pub async fn evaluate_case_edit_agent(
        &self,
        actor: &ActorContext,
        project_id: &str,
    ) -> Result<crate::modules::requirements::case_edit_eval::CaseEditEvalSummary, AppError> {
        let user = require_user(actor)?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::RequirementsEdit)?;
        let agent = self
            .resolve_case_edit_agent(&authz.tenant_id, &authz.project_id, &user.user_id, None)
            .await?;
        crate::modules::requirements::case_edit_eval::evaluate_case_edit_agent(
            self.case_edit_agent.as_ref(),
            agent.as_ref().map(|a| a.system_prompt.as_str()),
            agent.as_ref().map(|a| a.temperature),
        )
        .await
    }

    /// 执行失败归因后自动生成用例修改提案（仅由 `script_issue` 失败触发，等待人工确认，不自动应用）。
    #[allow(clippy::too_many_arguments)]
    pub async fn create_failure_fix_proposal(
        &self,
        tenant_id: &str,
        project_id: &str,
        owner_user_id: &str,
        case_id: &str,
        case_revision: i32,
        verdict_reason: &str,
    ) -> Result<Option<String>, AppError> {
        let summary_key = format!(
            "执行失败自动提案：用例 {} 修订 {} 脚本问题：{}",
            case_id,
            case_revision,
            truncate_chars(verdict_reason.trim(), 300)
        );
        let scope = TenantScope::with_project(tenant_id.to_string(), project_id.to_string());

        struct FailureContext {
            prd: PrdContext,
            case: CaseRow,
        }

        let context = run_in_tenant_tx(&self.pool, &scope, {
            let tid = tenant_id.to_string();
            let pid = project_id.to_string();
            let uid = owner_user_id.to_string();
            let cid = case_id.to_string();
            let summary_key = summary_key.clone();
            move |tx| {
                Box::pin(async move {
                    let existing: Option<i32> = sqlx::query_scalar(
                        "SELECT 1 FROM case_change_proposals
                         WHERE tenant_id = $1 AND project_id = $2 AND owner_user_id = $3
                           AND status IN ('pending', 'partially_applied') AND summary = $4
                         LIMIT 1",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&uid)
                    .bind(&summary_key)
                    .fetch_optional(&mut **tx)
                    .await?;
                    if existing.is_some() {
                        return Ok(None);
                    }
                    let case: Option<CaseRow> = sqlx::query_as(
                        "SELECT id, owner_user_id, visibility_scope, acceptance_id, title,
                                module_path, platform, preconditions, steps_spec, review_status,
                                revision, base_record_id, sync_status
                         FROM test_cases
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&cid)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let Some(case) = case else { return Ok(None) };
                    if !case.visible_to(&uid) || case.archived() {
                        return Ok(None);
                    }
                    let prd_id: Option<String> = sqlx::query_scalar(
                        "SELECT prd_id FROM test_cases
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&cid)
                    .fetch_one(&mut **tx)
                    .await?;
                    let Some(prd_id) = prd_id else {
                        return Ok(None);
                    };
                    let prd = load_prd_visible_tx(tx, &tid, &pid, &prd_id, &uid).await?;
                    Ok(Some(FailureContext { prd, case }))
                })
            }
        })
        .await?;
        let Some(context) = context else {
            return Ok(None);
        };

        let agent = self
            .resolve_case_edit_agent(tenant_id, project_id, owner_user_id, None)
            .await?;
        let instruction = format!(
            "自动修复用例脚本：测试执行失败，失败归因=用例脚本问题。失败原因：{}。请仅修改用例 {}，修正步骤或断言使其可执行。",
            truncate_chars(verdict_reason.trim(), 500),
            context.case.id
        );
        let scope_case = CaseEditContextCase {
            case_id: context.case.id.clone(),
            revision: context.case.revision,
            title: context.case.title.clone(),
            acceptance_id: context.case.acceptance_id.clone(),
            module_path: context.case.module_path.clone(),
            platform: context.case.platform.clone(),
            preconditions: context.case.preconditions.clone(),
            steps_spec: context.case.steps_spec.clone(),
            review_status: context.case.review_status.clone(),
        };
        let request = CaseEditAgentRequest {
            instruction,
            prd_id: context.prd.id.clone(),
            prd_title: context.prd.title.clone(),
            acceptance_ids: context.prd.acceptance_ids.clone(),
            scope_cases: vec![scope_case],
            conversation: Vec::new(),
            agent_system_prompt: agent.as_ref().map(|a| a.system_prompt.clone()),
            temperature: agent.as_ref().map(|a| a.temperature),
        };
        let timeout_secs = agent
            .as_ref()
            .map(|a| a.timeout_seconds.clamp(10, 120))
            .unwrap_or(60) as u64;
        let output = match tokio::time::timeout(
            Duration::from_secs(timeout_secs),
            self.case_edit_agent.propose(request),
        )
        .await
        {
            Ok(Ok(output)) => output,
            Ok(Err(err)) => {
                tracing::warn!(error = %format_connector_error(&err), "auto case fix agent unavailable");
                return Ok(None);
            }
            Err(_) => {
                tracing::warn!("auto case fix agent timed out");
                return Ok(None);
            }
        };

        let proposal_id = run_in_tenant_tx(&self.pool, &scope, {
            let tid = tenant_id.to_string();
            let pid = project_id.to_string();
            let uid = owner_user_id.to_string();
            let cid = case_id.to_string();
            let summary_key = summary_key.clone();
            let agent_id = agent.as_ref().map(|a| a.id.clone());
            let agent_name = agent.as_ref().map(|a| a.name.clone());
            let now = self.clock.now();
            move |tx| {
                Box::pin(async move {
                    let existing: Option<i32> = sqlx::query_scalar(
                        "SELECT 1 FROM case_change_proposals
                         WHERE tenant_id = $1 AND project_id = $2 AND owner_user_id = $3
                           AND status IN ('pending', 'partially_applied') AND summary = $4
                         LIMIT 1",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&uid)
                    .bind(&summary_key)
                    .fetch_optional(&mut **tx)
                    .await?;
                    if existing.is_some() {
                        return Ok(None);
                    }
                    let case: Option<CaseRow> = sqlx::query_as(
                        "SELECT id, owner_user_id, visibility_scope, acceptance_id, title,
                                module_path, platform, preconditions, steps_spec, review_status,
                                revision, base_record_id, sync_status
                         FROM test_cases
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&cid)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let Some(case) = case else { return Ok(None) };
                    if !case.visible_to(&uid) || case.archived() {
                        return Ok(None);
                    }
                    let prd_id: Option<String> = sqlx::query_scalar(
                        "SELECT prd_id FROM test_cases
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&cid)
                    .fetch_one(&mut **tx)
                    .await?;
                    let Some(prd_id) = prd_id else {
                        return Ok(None);
                    };
                    let prd = load_prd_visible_tx(tx, &tid, &pid, &prd_id, &uid).await?;

                    let allowed: std::collections::HashSet<String> =
                        [case.id.clone()].into_iter().collect();
                    let mut case_map: std::collections::HashMap<String, &CaseRow> =
                        std::collections::HashMap::new();
                    case_map.insert(case.id.clone(), &case);
                    let mut items: Vec<ProposalItem> = Vec::new();
                    for raw in output.items.iter().take(MAX_AGENT_ITEMS) {
                        if let Ok(Some(item)) =
                            normalize_proposal_item(raw, &prd, &allowed, &case_map)
                        {
                            if item.action == "update"
                                && item.case_id.as_deref() == Some(case.id.as_str())
                            {
                                items.push(item);
                            }
                        }
                    }
                    if items.is_empty() {
                        return Ok(None);
                    }

                    let session_id = format!("ces_{}", ulid::Ulid::generate());
                    let session_title =
                        format!("执行失败自动修复：{}", truncate_chars(&case.title, 80));
                    sqlx::query(
                        "INSERT INTO case_edit_sessions
                            (id, tenant_id, project_id, prd_id, owner_user_id, agent_id, agent_name,
                             title, scope_case_ids, status, created_at, updated_at)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'active', $10, $10)",
                    )
                    .bind(&session_id)
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&prd.id)
                    .bind(&uid)
                    .bind(&agent_id)
                    .bind(&agent_name)
                    .bind(&session_title)
                    .bind(json!([case.id]))
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;

                    let proposal_id = format!("ccp_{}", ulid::Ulid::generate());
                    let items_json = serde_json::to_value(&items)
                        .map_err(|e| AppError::Internal(e.into()))?;
                    sqlx::query(
                        "INSERT INTO case_change_proposals
                            (id, tenant_id, project_id, prd_id, session_id, owner_user_id,
                             status, summary, items, model_info, created_at, updated_at)
                         VALUES ($1, $2, $3, $4, $5, $6, 'pending', $7, $8, $9, $10, $10)",
                    )
                    .bind(&proposal_id)
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&prd.id)
                    .bind(&session_id)
                    .bind(&uid)
                    .bind(&summary_key)
                    .bind(&items_json)
                    .bind(&output.model_info)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;

                    sqlx::query(
                        "INSERT INTO case_edit_messages
                            (id, tenant_id, project_id, session_id, role, content, proposal_id, created_at)
                         VALUES ($1, $2, $3, $4, 'assistant', $5, $6, $7)",
                    )
                    .bind(format!("cem_{}", ulid::Ulid::generate()))
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&session_id)
                    .bind(&summary_key)
                    .bind(&proposal_id)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;

                    append_audit_log(
                        tx,
                        NewAuditEntry {
                            tenant_id: &tid,
                            project_id: Some(&pid),
                            actor_id: &uid,
                            actor_type: "system",
                            action: "case_change_proposal.auto_created",
                            target_type: "case_change_proposal",
                            target_id: &proposal_id,
                            detail: json!({
                                "case_id": case.id,
                                "case_revision": case.revision,
                                "item_count": items.len(),
                            }),
                            client_ip: None,
                        },
                    )
                    .await?;

                    Ok(Some(proposal_id))
                })
            }
        })
        .await?;
        Ok(proposal_id)
    }
}

fn format_connector_error(err: &ConnectorError) -> String {
    match err {
        ConnectorError::Unavailable(message) | ConnectorError::TimeoutOutcomeUnknown(message) => {
            message.clone()
        }
    }
}

fn normalize_proposal_item(
    raw: &CaseEditAgentItem,
    prd: &PrdContext,
    allowed_ids: &std::collections::HashSet<String>,
    case_map: &std::collections::HashMap<String, &CaseRow>,
) -> Result<Option<ProposalItem>, AppError> {
    let action = raw.action.trim().to_ascii_lowercase();
    let item_id = format!("itm_{}", ulid::Ulid::generate());
    let change_reason = Some(normalize_reason(
        raw.change_reason.as_deref(),
        "agent proposal",
    ));
    match action.as_str() {
        "update" => {
            let Some(case_id) = raw
                .case_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Ok(None);
            };
            if !allowed_ids.contains(case_id) {
                return Ok(None);
            }
            let Some(current) = case_map.get(case_id) else {
                return Ok(None);
            };
            let before = current.snapshot();

            let title = raw
                .title
                .as_deref()
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|| current.title.clone());
            validate_title(&title)?;
            let platform = raw
                .platform
                .as_deref()
                .map(validate_platform)
                .transpose()?
                .unwrap_or_else(|| current.platform.clone());
            let acceptance_id = raw
                .acceptance_id
                .as_deref()
                .map(|value| {
                    let trimmed = value.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                })
                .unwrap_or_else(|| current.acceptance_id.clone());
            validate_acceptance_id(
                prd,
                acceptance_id.as_deref(),
                current.acceptance_id.as_deref(),
            )?;
            let module_path = normalize_optional_field(raw.module_path.as_deref())
                .unwrap_or_else(|| current.module_path.clone());
            let preconditions = normalize_optional_field(raw.preconditions.as_deref())
                .unwrap_or_else(|| current.preconditions.clone());
            let steps_spec = raw
                .steps_spec
                .clone()
                .unwrap_or_else(|| current.steps_spec.clone());
            validate_steps_spec(&steps_spec)?;

            let after = CaseContentSnapshot {
                title,
                acceptance_id,
                module_path,
                platform,
                preconditions,
                steps_spec,
            };
            let changed_fields = diff_fields(&before, &after);
            if changed_fields.is_empty() {
                return Ok(None);
            }
            Ok(Some(ProposalItem {
                item_id,
                action: "update".to_string(),
                case_id: Some(current.id.clone()),
                base_revision: Some(current.revision),
                before: Some(before),
                after: Some(after),
                changed_fields,
                change_reason,
            }))
        }
        "create" => {
            let title = raw
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| AppError::BadRequest("create item requires title".to_string()))?
                .to_string();
            validate_title(&title)?;
            let platform = validate_platform(raw.platform.as_deref().unwrap_or("web"))?;
            let steps_spec = raw.steps_spec.clone().ok_or_else(|| {
                AppError::BadRequest("create item requires steps_spec".to_string())
            })?;
            validate_steps_spec(&steps_spec)?;
            let acceptance_id = raw.acceptance_id.as_deref().and_then(|value| {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            });
            validate_acceptance_id(prd, acceptance_id.as_deref(), None)?;
            let module_path = normalize_optional_field(raw.module_path.as_deref()).flatten();
            let preconditions = normalize_optional_field(raw.preconditions.as_deref()).flatten();
            let after = CaseContentSnapshot {
                title,
                acceptance_id,
                module_path,
                platform,
                preconditions,
                steps_spec,
            };
            Ok(Some(ProposalItem {
                item_id,
                action: "create".to_string(),
                case_id: None,
                base_revision: None,
                before: None,
                after: Some(after),
                changed_fields: vec!["create".to_string()],
                change_reason,
            }))
        }
        "archive" => {
            let Some(case_id) = raw
                .case_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Ok(None);
            };
            if !allowed_ids.contains(case_id) {
                return Ok(None);
            }
            let Some(current) = case_map.get(case_id) else {
                return Ok(None);
            };
            Ok(Some(ProposalItem {
                item_id,
                action: "archive".to_string(),
                case_id: Some(current.id.clone()),
                base_revision: Some(current.revision),
                before: Some(current.snapshot()),
                after: None,
                changed_fields: vec!["archived".to_string()],
                change_reason,
            }))
        }
        _ => Ok(None),
    }
}

fn diff_fields(before: &CaseContentSnapshot, after: &CaseContentSnapshot) -> Vec<String> {
    let mut fields: Vec<String> = Vec::new();
    if before.title != after.title {
        fields.push("title".to_string());
    }
    if before.acceptance_id != after.acceptance_id {
        fields.push("acceptance_id".to_string());
    }
    if before.module_path != after.module_path {
        fields.push("module_path".to_string());
    }
    if before.platform != after.platform {
        fields.push("platform".to_string());
    }
    if before.preconditions != after.preconditions {
        fields.push("preconditions".to_string());
    }
    if before.steps_spec != after.steps_spec {
        fields.push("steps_spec".to_string());
    }
    fields
}
