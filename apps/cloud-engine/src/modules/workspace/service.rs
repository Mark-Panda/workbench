use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;

use crate::error::AppError;
use crate::infra::db::{run_in_tenant_tx, TenantScope};
use crate::modules::authz::domain::PermissionKey;
use crate::modules::authz::service::AuthzService;
use crate::modules::feishu_bot::domain::format_intervention_etag;
use crate::modules::identity::domain::ActorContext;

#[derive(Debug, Clone, Serialize)]
pub struct ProjectOverviewDto {
    pub project_id: String,
    pub active_runs: i64,
    pub completed_runs: i64,
    pub open_interventions: i64,
    pub draft_prds: i64,
    pub approved_baselines: i64,
    pub total_candidates: i64,
    pub blocked_candidates: i64,
    pub registered_devices: i64,
    pub pending_discoveries: i64,
    pub enabled_agents: i64,
    pub enabled_skills: i64,
    pub enabled_mcps: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct InboxInterventionItemDto {
    pub id: String,
    pub project_id: String,
    pub test_run_id: String,
    pub run_name: String,
    pub reason_code: String,
    pub prompt_summary: String,
    pub allowed_choices: Value,
    pub etag: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InboxDraftPrdItemDto {
    pub prd_document_id: String,
    pub project_id: String,
    pub title: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InboxDeviceDiscoveryItemDto {
    pub discovery_id: String,
    pub edge_agent_id: String,
    pub display_name: String,
    pub platform: String,
    pub readiness: String,
    pub seen_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnifiedInboxDto {
    pub total_count: usize,
    pub interventions: Vec<InboxInterventionItemDto>,
    pub draft_prds: Vec<InboxDraftPrdItemDto>,
    pub pending_devices: Vec<InboxDeviceDiscoveryItemDto>,
}

#[derive(Clone)]
pub struct WorkspaceSummaryService {
    pool: PgPool,
    authz: AuthzService,
}

impl WorkspaceSummaryService {
    pub fn new(pool: PgPool, authz: AuthzService) -> Self {
        Self { pool, authz }
    }

    /// 严格按当前用户可见性与权限裁剪后的工作台概览计数（12 专册：绝不把无权私有资源计入统计）。
    pub async fn get_project_overview(
        &self,
        actor: &ActorContext,
        project_id: &str,
    ) -> Result<ProjectOverviewDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let tenant_authz = self.authz.authorize_tenant(actor, &authz.tenant_id).await?;
        let is_tenant_admin = matches!(tenant_authz.tenant_role.as_str(), "owner" | "admin");
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let (active_runs, completed_runs): (i64, i64) = sqlx::query_as(
                    "SELECT
                        COUNT(*) FILTER (WHERE status IN ('queued','running','pausing','paused_manual','paused_waiting_device','paused_waiting_model','waiting_user','waiting_reconcile','stopping')),
                        COUNT(*) FILTER (WHERE status = 'completed')
                     FROM test_runs
                     WHERE tenant_id = $1 AND project_id = $2
                       AND (visibility_scope = 'project' OR owner_user_id = $3)",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .fetch_one(&mut **tx)
                .await?;

                let open_interventions: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*)
                     FROM run_interventions ri
                     JOIN test_runs tr
                       ON tr.tenant_id = ri.tenant_id AND tr.project_id = ri.project_id AND tr.id = ri.test_run_id
                     WHERE ri.tenant_id = $1 AND ri.project_id = $2 AND ri.state = 'open'
                       AND (tr.visibility_scope = 'project' OR tr.owner_user_id = $3)",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .fetch_one(&mut **tx)
                .await?;

                let draft_prds: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*)
                     FROM prd_documents
                     WHERE tenant_id = $1 AND project_id = $2 AND status = 'draft'
                       AND (visibility_scope = 'project' OR owner_user_id = $3)",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .fetch_one(&mut **tx)
                .await?;

                let approved_baselines: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*)
                     FROM requirement_baselines
                     WHERE tenant_id = $1 AND project_id = $2 AND status = 'approved'",
                )
                .bind(&tid)
                .bind(&pid)
                .fetch_one(&mut **tx)
                .await?;

                let total_candidates: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM release_candidates
                     WHERE tenant_id = $1 AND project_id = $2 AND revoked_at IS NULL",
                )
                .bind(&tid)
                .bind(&pid)
                .fetch_one(&mut **tx)
                .await?;

                let blocked_candidates: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*)
                     FROM release_candidates rc
                     LEFT JOIN release_gate_evaluations ev
                       ON ev.tenant_id = rc.tenant_id AND ev.project_id = rc.project_id
                      AND ev.candidate_id = rc.id AND ev.evaluation_seq = rc.evaluation_seq
                     WHERE rc.tenant_id = $1 AND rc.project_id = $2 AND rc.revoked_at IS NULL
                       AND COALESCE(ev.status, 'blocked') = 'blocked'",
                )
                .bind(&tid)
                .bind(&pid)
                .fetch_one(&mut **tx)
                .await?;

                let registered_devices: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM devices
                     WHERE tenant_id = $1 AND registry_state IN ('registered', 'disabled')
                       AND (owner_user_id = $3 OR (visibility_scope = 'project' AND project_id = $2) OR visibility_scope = 'tenant')",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .fetch_one(&mut **tx)
                .await?;

                let pending_discoveries: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*)
                     FROM edge_device_observations o
                     JOIN edge_agents a
                       ON a.tenant_id = o.tenant_id AND a.id = o.edge_agent_id
                     LEFT JOIN devices d
                       ON d.tenant_id = o.tenant_id AND d.device_uid = o.device_uid
                     WHERE o.tenant_id = $1 AND o.present = TRUE AND o.dismissed = FALSE
                       AND a.status <> 'revoked'
                       AND (a.owner_user_id = $2 OR ($3 AND a.visibility_scope = 'tenant'))
                       AND (d.id IS NULL OR d.registry_state = 'deregistered')",
                )
                .bind(&tid)
                .bind(&uid)
                .bind(is_tenant_admin)
                .fetch_one(&mut **tx)
                .await?;

                let enabled_agents: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM agents
                     WHERE tenant_id = $1 AND enabled = TRUE
                       AND (project_id = $2 OR visibility_scope = 'tenant')
                       AND (visibility_scope IN ('project', 'tenant') OR created_by = $3)",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .fetch_one(&mut **tx)
                .await?;

                let enabled_skills: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM skills
                     WHERE tenant_id = $1 AND enabled = TRUE
                       AND (project_id = $2 OR visibility_scope = 'tenant')
                       AND (visibility_scope IN ('project', 'tenant') OR owner_user_id = $3)",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .fetch_one(&mut **tx)
                .await?;

                let enabled_mcps: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM mcp_servers
                     WHERE tenant_id = $1 AND enabled = TRUE
                       AND (project_id = $2 OR visibility_scope = 'tenant')
                       AND (visibility_scope IN ('project', 'tenant') OR owner_user_id = $3)",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .fetch_one(&mut **tx)
                .await?;

                Ok(ProjectOverviewDto {
                    project_id: pid,
                    active_runs,
                    completed_runs,
                    open_interventions: open_interventions.0,
                    draft_prds: draft_prds.0,
                    approved_baselines: approved_baselines.0,
                    total_candidates: total_candidates.0,
                    blocked_candidates: blocked_candidates.0,
                    registered_devices: registered_devices.0,
                    pending_discoveries: pending_discoveries.0,
                    enabled_agents: enabled_agents.0,
                    enabled_skills: enabled_skills.0,
                    enabled_mcps: enabled_mcps.0,
                })
            })
        })
        .await
    }

    /// 统一「我的待办」（02 专册 §1）：严格仅聚合当前用户有权处理的阻塞待办、待审 PRD 与待注册设备。
    pub async fn get_unified_inbox(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        project_id: Option<&str>,
    ) -> Result<UnifiedInboxDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let tenant_authz = self.authz.authorize_tenant(actor, tenant_id).await?;
        let is_tenant_admin = matches!(tenant_authz.tenant_role.as_str(), "owner" | "admin");

        let can_approve_baseline = if let Some(pid) = project_id {
            match self.authz.authorize_project(actor, pid).await {
                Ok(a) => a.has_action(PermissionKey::RequirementsBaselineApprove),
                Err(_) => false,
            }
        } else {
            false
        };

        let scope = TenantScope::tenant_only(tenant_authz.tenant_id.clone());
        let tid = tenant_authz.tenant_id;
        let uid = user.user_id.clone();
        let pid_filter = project_id.map(str::to_string);

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct IntvRow {
                    id: String,
                    project_id: String,
                    test_run_id: String,
                    run_name: String,
                    reason_code: String,
                    prompt_summary: String,
                    allowed_choices: Value,
                    version: i64,
                    created_at: DateTime<Utc>,
                }

                let intv_rows: Vec<IntvRow> = sqlx::query_as(
                    "SELECT ri.id, ri.project_id, ri.test_run_id, tr.name AS run_name,
                            ri.reason_code, ri.prompt_summary, ri.allowed_choices, ri.version, ri.created_at
                     FROM run_interventions ri
                     JOIN test_runs tr
                       ON tr.tenant_id = ri.tenant_id AND tr.project_id = ri.project_id AND tr.id = ri.test_run_id
                     JOIN project_members pm
                       ON pm.tenant_id = tr.tenant_id AND pm.project_id = tr.project_id AND pm.user_id = $2
                     WHERE ri.tenant_id = $1 AND ri.state = 'open'
                       AND ($3::TEXT IS NULL OR ri.project_id = $3)
                       AND (tr.visibility_scope = 'project' OR tr.owner_user_id = $2)
                       AND (ri.assignee_user_id IS NULL OR ri.assignee_user_id = $2)
                     ORDER BY ri.created_at DESC
                     LIMIT 30",
                )
                .bind(&tid)
                .bind(&uid)
                .bind(&pid_filter)
                .fetch_all(&mut **tx)
                .await?;

                let interventions: Vec<InboxInterventionItemDto> = intv_rows
                    .into_iter()
                    .map(|r| InboxInterventionItemDto {
                        etag: format_intervention_etag(&r.id, r.version),
                        id: r.id,
                        project_id: r.project_id,
                        test_run_id: r.test_run_id,
                        run_name: r.run_name,
                        reason_code: r.reason_code,
                        prompt_summary: r.prompt_summary,
                        allowed_choices: r.allowed_choices,
                        created_at: r.created_at,
                    })
                    .collect();

                let draft_prds: Vec<InboxDraftPrdItemDto> =
                    if let (true, Some(ref pid)) = (can_approve_baseline, &pid_filter) {
                        #[derive(sqlx::FromRow)]
                        struct PrdRow {
                            id: String,
                            project_id: String,
                            title: String,
                            updated_at: DateTime<Utc>,
                        }
                        let rows: Vec<PrdRow> = sqlx::query_as(
                            "SELECT id, project_id, title, updated_at
                             FROM prd_documents
                             WHERE tenant_id = $1 AND project_id = $2 AND status = 'draft'
                               AND (visibility_scope = 'project' OR owner_user_id = $3)
                             ORDER BY updated_at DESC
                             LIMIT 20",
                        )
                        .bind(&tid)
                        .bind(pid)
                        .bind(&uid)
                        .fetch_all(&mut **tx)
                        .await?;
                        rows.into_iter()
                            .map(|r| InboxDraftPrdItemDto {
                                prd_document_id: r.id,
                                project_id: r.project_id,
                                title: r.title,
                                updated_at: r.updated_at,
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };

                #[derive(sqlx::FromRow)]
                struct DiscRow {
                    id: String,
                    edge_agent_id: String,
                    readiness: String,
                    details: Value,
                    seen_at: DateTime<Utc>,
                }
                let disc_rows: Vec<DiscRow> = sqlx::query_as(
                    "SELECT o.id, o.edge_agent_id, o.readiness, o.details, o.seen_at
                     FROM edge_device_observations o
                     JOIN edge_agents a
                       ON a.tenant_id = o.tenant_id AND a.id = o.edge_agent_id
                     LEFT JOIN devices d
                       ON d.tenant_id = o.tenant_id AND d.device_uid = o.device_uid
                     WHERE o.tenant_id = $1 AND o.present = TRUE AND o.dismissed = FALSE
                       AND a.status <> 'revoked'
                       AND (a.owner_user_id = $2 OR ($3 AND a.visibility_scope = 'tenant'))
                       AND (d.id IS NULL OR d.registry_state = 'deregistered')
                     ORDER BY o.seen_at DESC
                     LIMIT 20",
                )
                .bind(&tid)
                .bind(&uid)
                .bind(is_tenant_admin)
                .fetch_all(&mut **tx)
                .await?;

                let pending_devices: Vec<InboxDeviceDiscoveryItemDto> = disc_rows
                    .into_iter()
                    .map(|r| InboxDeviceDiscoveryItemDto {
                        discovery_id: r.id,
                        edge_agent_id: r.edge_agent_id,
                        display_name: r
                            .details
                            .get("display_name")
                            .and_then(Value::as_str)
                            .unwrap_or("发现设备")
                            .to_string(),
                        platform: r
                            .details
                            .get("platform")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                            .to_string(),
                        readiness: r.readiness,
                        seen_at: r.seen_at,
                    })
                    .collect();

                let total_count = interventions.len() + draft_prds.len() + pending_devices.len();
                Ok(UnifiedInboxDto {
                    total_count,
                    interventions,
                    draft_prds,
                    pending_devices,
                })
            })
        })
        .await
    }
}
