use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};
use shared_protocol::{
    ActiveStepDto, EvidenceItemDto, FrozenItemReportDto, RunStatus, VisibilityScope,
};
use sqlx::{Postgres, Transaction};

use crate::error::AppError;
use crate::modules::identity::domain::ActorContext;
use crate::modules::test_runs::domain::{RunProjectionRow, StopReason, P0_CLEANUP_WINDOW_SECONDS};

#[derive(Debug, Clone)]
pub struct ArtifactWithRunRow {
    pub artifact_id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub test_run_id: String,
    pub object_key: String,
    pub content_type: String,
    pub size_bytes: i64,
    pub run_visibility: VisibilityScope,
    pub run_owner_user_id: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct IdempotencyLedgerRow {
    pub request_fingerprint: String,
    pub http_status: i16,
    pub test_run_id: Option<String>,
    pub control_etag: Option<String>,
    pub response_body: Value,
}

#[derive(Debug, Clone)]
pub struct IdempotencyKeyScope<'a> {
    pub tenant_id: &'a str,
    pub project_id: &'a str,
    pub actor_kind: &'a str,
    pub actor_id: &'a str,
    pub operation: &'a str,
    pub target: &'a str,
    pub idempotency_key: &'a str,
}

#[derive(Debug, Clone)]
pub struct IdempotencyInsert<'a> {
    pub scope: IdempotencyKeyScope<'a>,
    pub request_fingerprint: &'a str,
    pub http_status: i16,
    pub test_run_id: Option<&'a str>,
    pub control_etag: Option<&'a str>,
    pub response_body: &'a Value,
    pub retain_until: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ReviewedCaseRow {
    pub id: String,
    pub title: String,
    pub platform: String,
    pub steps_spec: Value,
    pub revision: i32,
    pub base_record_id: Option<String>,
    pub acceptance_id: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct WorkflowLockedRow {
    pub workflow_id: String,
    pub test_run_id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub owner_user_id: Option<String>,
    pub visibility_scope: String,
    pub status: String,
    pub control_version: i64,
    pub projection_version: i64,
    pub lease_epoch: i64,
    pub lease_owner_pod: Option<String>,
    pub lease_expires_at: Option<DateTime<Utc>>,
    pub accepted_at: Option<DateTime<Utc>>,
    pub deadline_at: Option<DateTime<Utc>>,
    pub initial_queue_deadline_at: Option<DateTime<Utc>>,
    pub first_step_at: Option<DateTime<Utc>>,
    pub pause_after_reconcile: bool,
    pub stop_reason: Option<String>,
    pub stop_requested_at: Option<DateTime<Utc>>,
    pub cleanup_deadline_at: Option<DateTime<Utc>>,
    pub cleanup_pending: bool,
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct FrozenItemRow {
    pub id: String,
    pub item_index: i32,
    pub test_case_id: String,
    pub case_record_id: String,
    pub case_revision: i32,
    pub acceptance_id: Option<String>,
    pub title: String,
    pub frozen_steps: Value,
    pub state: String,
    pub current_step: i32,
    pub total_steps: i32,
    pub first_outcome: Option<String>,
    pub latest_outcome: Option<String>,
    pub attempt_count: i32,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct StepJournalRow {
    pub workflow_id: String,
    pub call_uid: String,
    pub execution_epoch: i64,
    pub state: String,
    pub command_ref: String,
    pub outcome_ref: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CreateRunTxParams<'a> {
    pub run_id: &'a str,
    pub workflow_id: &'a str,
    pub tenant_id: &'a str,
    pub project_id: &'a str,
    pub suite_id: Option<&'a str>,
    pub release_candidate_id: Option<&'a str>,
    pub input_snapshot_ref: Option<&'a str>,
    pub name: &'a str,
    pub owner_user_id: Option<&'a str>,
    pub visibility_scope: VisibilityScope,
    pub trigger_type: &'a str,
    pub driver_config: &'a Value,
    pub grant_hash: &'a str,
    pub accepted_at: DateTime<Utc>,
    pub deadline_at: DateTime<Utc>,
    pub initial_queue_deadline_at: DateTime<Utc>,
    pub reviewed_cases: &'a [ReviewedCaseRow],
}

#[derive(Debug, sqlx::FromRow)]
struct RawRunDbRow {
    id: String,
    tenant_id: String,
    project_id: String,
    name: String,
    owner_user_id: Option<String>,
    visibility_scope: String,
    effective_status: String,
    summary_metrics: Value,
    created_at: DateTime<Utc>,
    deadline_at: Option<DateTime<Utc>>,
    control_version: Option<i64>,
    projection_version: Option<i64>,
    stop_reason: Option<String>,
    cleanup_pending: Option<bool>,
    updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, sqlx::FromRow)]
struct ArtifactWithRunDbRow {
    artifact_id: String,
    tenant_id: String,
    project_id: String,
    test_run_id: String,
    object_key: String,
    content_type: String,
    size_bytes: i64,
    visibility_scope: String,
    owner_user_id: Option<String>,
}

#[derive(Debug, sqlx::FromRow)]
struct ActiveStepDbRow {
    execution_id: String,
    case_id: String,
    current_step: i32,
    total_steps: i32,
}

fn map_run_db_row(r: RawRunDbRow) -> Result<RunProjectionRow, AppError> {
    let visibility_scope = VisibilityScope::parse(&r.visibility_scope).ok_or_else(|| {
        AppError::Internal(anyhow::anyhow!(
            "invalid visibility_scope '{}'",
            r.visibility_scope
        ))
    })?;
    let status = RunStatus::parse(&r.effective_status).unwrap_or(RunStatus::Queued);
    Ok(RunProjectionRow {
        test_run_id: r.id,
        tenant_id: r.tenant_id,
        project_id: r.project_id,
        name: r.name,
        owner_user_id: r.owner_user_id,
        visibility_scope,
        status,
        summary_metrics: r.summary_metrics,
        created_at: r.created_at,
        deadline_at: r.deadline_at,
        control_version: r.control_version.unwrap_or(1),
        projection_version: r.projection_version.unwrap_or(1),
        stop_reason: r.stop_reason,
        cleanup_pending: r.cleanup_pending.unwrap_or(false),
        updated_at: r.updated_at.unwrap_or(r.created_at),
    })
}

pub async fn lookup_idempotency(
    tx: &mut Transaction<'static, Postgres>,
    scope: &IdempotencyKeyScope<'_>,
) -> Result<Option<IdempotencyLedgerRow>, AppError> {
    let row: Option<IdempotencyLedgerRow> = sqlx::query_as(
        "SELECT request_fingerprint, http_status, test_run_id, control_etag, response_body
         FROM request_idempotency_ledger
         WHERE tenant_id = $1
           AND project_id = $2
           AND actor_kind = $3
           AND actor_id = $4
           AND operation = $5
           AND target = $6
           AND idempotency_key = $7",
    )
    .bind(scope.tenant_id)
    .bind(scope.project_id)
    .bind(scope.actor_kind)
    .bind(scope.actor_id)
    .bind(scope.operation)
    .bind(scope.target)
    .bind(scope.idempotency_key)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row)
}

pub async fn insert_idempotency(
    tx: &mut Transaction<'static, Postgres>,
    entry: IdempotencyInsert<'_>,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO request_idempotency_ledger
            (tenant_id, project_id, actor_kind, actor_id, operation, target, idempotency_key,
             request_fingerprint, http_status, test_run_id, control_etag, response_body, retain_until)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
    )
    .bind(entry.scope.tenant_id)
    .bind(entry.scope.project_id)
    .bind(entry.scope.actor_kind)
    .bind(entry.scope.actor_id)
    .bind(entry.scope.operation)
    .bind(entry.scope.target)
    .bind(entry.scope.idempotency_key)
    .bind(entry.request_fingerprint)
    .bind(entry.http_status)
    .bind(entry.test_run_id)
    .bind(entry.control_etag)
    .bind(entry.response_body)
    .bind(entry.retain_until)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[derive(Debug, Clone, serde::Serialize, sqlx::FromRow)]
pub struct ReviewedCaseListItemDto {
    pub id: String,
    pub title: String,
    pub revision: i32,
    pub base_record_id: Option<String>,
    pub acceptance_id: Option<String>,
}

pub async fn list_reviewed_cases_in_project(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
) -> Result<Vec<ReviewedCaseListItemDto>, AppError> {
    let rows: Vec<ReviewedCaseListItemDto> = sqlx::query_as(
        "SELECT id, title, revision, base_record_id, acceptance_id
         FROM test_cases
         WHERE tenant_id = $1
           AND project_id = $2
           AND review_status = 'reviewed'
           AND visibility_scope = 'project'
         ORDER BY created_at DESC, id ASC
         LIMIT 100",
    )
    .bind(tenant_id)
    .bind(project_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows)
}

pub async fn load_reviewed_cases_by_ids(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    case_ids: &[String],
) -> Result<Vec<ReviewedCaseRow>, AppError> {
    let rows: Vec<ReviewedCaseRow> = sqlx::query_as(
        "SELECT id, title, platform, steps_spec, revision, base_record_id, acceptance_id
         FROM test_cases
         WHERE tenant_id = $1
           AND project_id = $2
           AND review_status = 'reviewed'
           AND id = ANY($3)
         ORDER BY id ASC",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(case_ids)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows)
}

pub async fn load_suite_case_ids(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    suite_id: &str,
) -> Result<Option<Vec<String>>, AppError> {
    let row: Option<(Value,)> = sqlx::query_as(
        "SELECT case_ids
         FROM test_suites
         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(suite_id)
    .fetch_optional(&mut **tx)
    .await?;

    Ok(row.map(|(v,)| serde_json::from_value::<Vec<String>>(v).unwrap_or_default()))
}

/// 同事务写入 `test_runs`、`durable_workflows`（policy v1）与 `test_run_frozen_items`（冻结不可变清单）。
pub async fn create_run_with_workflow_and_frozen_items(
    tx: &mut Transaction<'static, Postgres>,
    params: CreateRunTxParams<'_>,
) -> Result<(), AppError> {
    let total = params.reviewed_cases.len() as u64;
    let initial_metrics = json!({
        "total": total,
        "passed": 0,
        "failed": 0,
        "completed": 0,
        "unknown": 0
    });

    sqlx::query(
        "INSERT INTO test_runs
            (id, tenant_id, project_id, suite_id, release_candidate_id, input_snapshot_ref,
             name, owner_user_id, visibility_scope, trigger_type, driver_mode, driver_config,
             status, summary_metrics, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'cached_self_healing', $11,
                 'queued', $12, $13)",
    )
    .bind(params.run_id)
    .bind(params.tenant_id)
    .bind(params.project_id)
    .bind(params.suite_id)
    .bind(params.release_candidate_id)
    .bind(params.input_snapshot_ref)
    .bind(params.name)
    .bind(params.owner_user_id)
    .bind(params.visibility_scope.as_str())
    .bind(params.trigger_type)
    .bind(params.driver_config)
    .bind(&initial_metrics)
    .bind(params.accepted_at)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "INSERT INTO durable_workflows
            (id, tenant_id, project_id, workflow_kind, ref_target_id, status, run_grant_hash,
             lifecycle_policy_version, test_run_id, accepted_at, deadline_at, initial_queue_deadline_at,
             control_version, projection_version, lease_epoch, started_at, updated_at)
         VALUES ($1, $2, $3, 'test_campaign', $4, 'queued', $5,
                 1, $4, $6, $7, $8,
                 1, 1, 0, $6, $6)",
    )
    .bind(params.workflow_id)
    .bind(params.tenant_id)
    .bind(params.project_id)
    .bind(params.run_id)
    .bind(params.grant_hash)
    .bind(params.accepted_at)
    .bind(params.deadline_at)
    .bind(params.initial_queue_deadline_at)
    .execute(&mut **tx)
    .await?;

    for (idx, case_row) in params.reviewed_cases.iter().enumerate() {
        let item_id = format!("exec_{}", ulid::Ulid::generate());
        let record_id = case_row
            .base_record_id
            .clone()
            .unwrap_or_else(|| case_row.id.clone());
        let total_steps = case_row
            .steps_spec
            .as_array()
            .map(|a| a.len().max(1) as i32)
            .unwrap_or(1);

        sqlx::query(
            "INSERT INTO test_run_frozen_items
                (id, tenant_id, project_id, test_run_id, item_index, test_case_id,
                 case_record_id, case_revision, acceptance_id, title, frozen_steps,
                 state, current_step, total_steps, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 'pending', 0, $12, $13)",
        )
        .bind(&item_id)
        .bind(params.tenant_id)
        .bind(params.project_id)
        .bind(params.run_id)
        .bind(idx as i32)
        .bind(&case_row.id)
        .bind(&record_id)
        .bind(case_row.revision)
        .bind(&case_row.acceptance_id)
        .bind(&case_row.title)
        .bind(&case_row.steps_spec)
        .bind(total_steps)
        .bind(params.accepted_at)
        .execute(&mut **tx)
        .await?;
    }

    Ok(())
}

pub async fn lock_workflow_by_run_id(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    run_id: &str,
) -> Result<Option<WorkflowLockedRow>, AppError> {
    let row: Option<WorkflowLockedRow> = sqlx::query_as(
        "SELECT
            dw.id AS workflow_id,
            tr.id AS test_run_id,
            tr.tenant_id,
            tr.project_id,
            tr.owner_user_id,
            tr.visibility_scope,
            dw.status,
            dw.control_version,
            dw.projection_version,
            dw.lease_epoch,
            dw.lease_owner_pod,
            dw.lease_expires_at,
            dw.accepted_at,
            dw.deadline_at,
            dw.initial_queue_deadline_at,
            dw.first_step_at,
            dw.pause_after_reconcile,
            dw.stop_reason,
            dw.stop_requested_at,
            dw.cleanup_deadline_at,
            dw.cleanup_pending,
            dw.finished_at
         FROM durable_workflows dw
         JOIN test_runs tr
           ON tr.tenant_id = dw.tenant_id
          AND tr.project_id = dw.project_id
          AND tr.id = dw.test_run_id
         WHERE dw.tenant_id = $1
           AND dw.project_id = $2
           AND dw.test_run_id = $3
         FOR UPDATE OF dw",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(run_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row)
}

pub async fn count_active_or_unknown_journals(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    workflow_id: &str,
) -> Result<i64, AppError> {
    let row: (i64,) = sqlx::query_as(
        "SELECT COUNT(*)
         FROM workflow_step_journals
         WHERE tenant_id = $1
           AND project_id = $2
           AND workflow_id = $3
           AND state IN ('dispatching', 'unknown')",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(workflow_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.0)
}

pub async fn count_active_resource_leases(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    workflow_id: &str,
) -> Result<i64, AppError> {
    let row: (i64,) = sqlx::query_as(
        "SELECT COUNT(*)
         FROM workflow_resource_leases
         WHERE tenant_id = $1
           AND project_id = $2
           AND workflow_id = $3
           AND state IN ('held', 'releasing')",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(workflow_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.0)
}

#[derive(Debug, Clone)]
pub struct PauseUpdateParams<'a> {
    pub tenant_id: &'a str,
    pub project_id: &'a str,
    pub workflow_id: &'a str,
    pub run_id: &'a str,
    pub next_status: RunStatus,
    pub pause_after_reconcile: bool,
    pub release_slots: bool,
    pub now: DateTime<Utc>,
}

pub async fn apply_pause_update(
    tx: &mut Transaction<'static, Postgres>,
    p: PauseUpdateParams<'_>,
) -> Result<(i64, i64), AppError> {
    let (ctrl_ver, proj_ver): (i64, i64) = sqlx::query_as(
        "UPDATE durable_workflows
         SET status = $4,
             pause_after_reconcile = $5,
             control_version = control_version + 1,
             projection_version = projection_version + 1,
             lease_owner_pod = CASE WHEN $6 THEN NULL ELSE lease_owner_pod END,
             lease_expires_at = CASE WHEN $6 THEN NULL ELSE lease_expires_at END,
             updated_at = $7
         WHERE tenant_id = $1 AND project_id = $2 AND id = $3
         RETURNING control_version, projection_version",
    )
    .bind(p.tenant_id)
    .bind(p.project_id)
    .bind(p.workflow_id)
    .bind(p.next_status.as_str())
    .bind(p.pause_after_reconcile)
    .bind(p.release_slots)
    .bind(p.now)
    .fetch_one(&mut **tx)
    .await?;

    sqlx::query(
        "UPDATE test_runs SET status = $4 WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
    )
    .bind(p.tenant_id)
    .bind(p.project_id)
    .bind(p.run_id)
    .bind(p.next_status.as_str())
    .execute(&mut **tx)
    .await?;

    if p.release_slots {
        release_workflow_resources(tx, p.tenant_id, p.project_id, p.workflow_id, p.now).await?;
    }

    Ok((ctrl_ver, proj_ver))
}

pub async fn apply_resume_update(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    workflow_id: &str,
    run_id: &str,
    now: DateTime<Utc>,
) -> Result<(i64, i64), AppError> {
    let (ctrl_ver, proj_ver): (i64, i64) = sqlx::query_as(
        "UPDATE durable_workflows
         SET status = 'queued',
             pause_after_reconcile = FALSE,
             control_version = control_version + 1,
             projection_version = projection_version + 1,
             lease_owner_pod = NULL,
             lease_expires_at = NULL,
             updated_at = $4
         WHERE tenant_id = $1 AND project_id = $2 AND id = $3
         RETURNING control_version, projection_version",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(workflow_id)
    .bind(now)
    .fetch_one(&mut **tx)
    .await?;

    sqlx::query(
        "UPDATE test_runs SET status = 'queued' WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(run_id)
    .execute(&mut **tx)
    .await?;

    Ok((ctrl_ver, proj_ver))
}

#[derive(Debug, Clone)]
pub struct StopUpdateParams<'a> {
    pub tenant_id: &'a str,
    pub project_id: &'a str,
    pub workflow_id: &'a str,
    pub run_id: &'a str,
    pub next_status: RunStatus,
    pub stop_reason: StopReason,
    pub immediate_finish: bool,
    pub bump_control_version: bool,
    pub now: DateTime<Utc>,
}

pub async fn apply_stop_update(
    tx: &mut Transaction<'static, Postgres>,
    p: StopUpdateParams<'_>,
) -> Result<(i64, i64), AppError> {
    let cleanup_deadline = p.now + Duration::seconds(P0_CLEANUP_WINDOW_SECONDS);
    let finished_at = if p.immediate_finish {
        Some(p.now)
    } else {
        None
    };
    let ctrl_inc: i64 = if p.bump_control_version { 1 } else { 0 };

    let (ctrl_ver, proj_ver): (i64, i64) = sqlx::query_as(
        "UPDATE durable_workflows
         SET status = $4,
             stop_reason = COALESCE(stop_reason, $5),
             stop_requested_at = COALESCE(stop_requested_at, $6),
             cleanup_deadline_at = COALESCE(cleanup_deadline_at, $7),
             finished_at = $8,
             cleanup_pending = FALSE,
             control_version = control_version + $9,
             projection_version = projection_version + 1,
             lease_owner_pod = CASE WHEN $8 IS NOT NULL THEN NULL ELSE lease_owner_pod END,
             lease_expires_at = CASE WHEN $8 IS NOT NULL THEN NULL ELSE lease_expires_at END,
             updated_at = $6
         WHERE tenant_id = $1 AND project_id = $2 AND id = $3
         RETURNING control_version, projection_version",
    )
    .bind(p.tenant_id)
    .bind(p.project_id)
    .bind(p.workflow_id)
    .bind(p.next_status.as_str())
    .bind(p.stop_reason.as_str())
    .bind(p.now)
    .bind(cleanup_deadline)
    .bind(finished_at)
    .bind(ctrl_inc)
    .fetch_one(&mut **tx)
    .await?;

    sqlx::query(
        "UPDATE test_runs
         SET status = $4,
             finished_at = COALESCE($5, finished_at)
         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
    )
    .bind(p.tenant_id)
    .bind(p.project_id)
    .bind(p.run_id)
    .bind(p.next_status.as_str())
    .bind(finished_at)
    .execute(&mut **tx)
    .await?;

    if p.immediate_finish {
        mark_pending_items_not_executed(tx, p.tenant_id, p.project_id, p.run_id, p.now).await?;
    } else {
        sqlx::query(
            "UPDATE workflow_resource_leases
             SET state = 'releasing', updated_at = $4
             WHERE tenant_id = $1 AND project_id = $2 AND workflow_id = $3 AND state = 'held'",
        )
        .bind(p.tenant_id)
        .bind(p.project_id)
        .bind(p.workflow_id)
        .bind(p.now)
        .execute(&mut **tx)
        .await?;
    }

    Ok((ctrl_ver, proj_ver))
}

pub async fn mark_pending_items_not_executed(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    run_id: &str,
    now: DateTime<Utc>,
) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE test_run_frozen_items
         SET state = 'not_executed', updated_at = $4
         WHERE tenant_id = $1 AND project_id = $2 AND test_run_id = $3 AND state = 'pending'",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(run_id)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn release_workflow_resources(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    workflow_id: &str,
    now: DateTime<Utc>,
) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE workflow_resource_leases
         SET state = 'released', updated_at = $4
         WHERE tenant_id = $1 AND project_id = $2 AND workflow_id = $3 AND state IN ('held', 'releasing')",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(workflow_id)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn quarantine_workflow_resources(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    workflow_id: &str,
    now: DateTime<Utc>,
) -> Result<u64, AppError> {
    let res = sqlx::query(
        "UPDATE workflow_resource_leases
         SET state = 'quarantined', updated_at = $4
         WHERE tenant_id = $1 AND project_id = $2 AND workflow_id = $3 AND state IN ('held', 'releasing')",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(workflow_id)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(res.rows_affected())
}

pub async fn try_acquire_resource_lease(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    resource_key: &str,
    workflow_id: &str,
    execution_epoch: i64,
    now: DateTime<Utc>,
) -> Result<bool, AppError> {
    // 尝试占位；若存在其他工作流处于 held/releasing/quarantined，唯一部分索引会拒绝
    let existing_other: Option<(String, String)> = sqlx::query_as(
        "SELECT workflow_id, state
         FROM workflow_resource_leases
         WHERE tenant_id = $1
           AND project_id = $2
           AND resource_key = $3
           AND state IN ('held', 'releasing', 'quarantined')
           AND workflow_id <> $4
         LIMIT 1",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(resource_key)
    .bind(workflow_id)
    .fetch_optional(&mut **tx)
    .await?;

    if existing_other.is_some() {
        return Ok(false);
    }

    sqlx::query(
        "INSERT INTO workflow_resource_leases
            (tenant_id, project_id, resource_key, workflow_id, execution_epoch, state, updated_at)
         VALUES ($1, $2, $3, $4, $5, 'held', $6)
         ON CONFLICT (tenant_id, project_id, resource_key, workflow_id)
         DO UPDATE SET execution_epoch = EXCLUDED.execution_epoch, state = 'held', updated_at = EXCLUDED.updated_at",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(resource_key)
    .bind(workflow_id)
    .bind(execution_epoch)
    .bind(now)
    .execute(&mut **tx)
    .await?;

    Ok(true)
}

pub async fn confirm_quarantined_resource_released(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    resource_key: &str,
    workflow_id: &str,
    now: DateTime<Utc>,
) -> Result<bool, AppError> {
    let res = sqlx::query(
        "UPDATE workflow_resource_leases
         SET state = 'released', updated_at = $5
         WHERE tenant_id = $1
           AND project_id = $2
           AND resource_key = $3
           AND workflow_id = $4
           AND state = 'quarantined'",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(resource_key)
    .bind(workflow_id)
    .bind(now)
    .execute(&mut **tx)
    .await?;

    if res.rows_affected() > 0 {
        let remaining_quarantined: (i64,) = sqlx::query_as(
            "SELECT COUNT(*)
             FROM workflow_resource_leases
             WHERE tenant_id = $1 AND project_id = $2 AND workflow_id = $3 AND state = 'quarantined'",
        )
        .bind(tenant_id)
        .bind(project_id)
        .bind(workflow_id)
        .fetch_one(&mut **tx)
        .await?;

        if remaining_quarantined.0 == 0 {
            sqlx::query(
                "UPDATE durable_workflows
                 SET cleanup_pending = FALSE, projection_version = projection_version + 1, updated_at = $4
                 WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
            )
            .bind(tenant_id)
            .bind(project_id)
            .bind(workflow_id)
            .bind(now)
            .execute(&mut **tx)
            .await?;
        }
        Ok(true)
    } else {
        Ok(false)
    }
}

pub async fn list_frozen_items(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    run_id: &str,
) -> Result<Vec<FrozenItemRow>, AppError> {
    let rows: Vec<FrozenItemRow> = sqlx::query_as(
        "SELECT id, item_index, test_case_id, case_record_id, case_revision, acceptance_id,
                title, frozen_steps, state, current_step, total_steps,
                first_outcome, latest_outcome, attempt_count
         FROM test_run_frozen_items
         WHERE tenant_id = $1 AND project_id = $2 AND test_run_id = $3
         ORDER BY item_index ASC",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(run_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows)
}

pub async fn list_active_steps(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    run_id: &str,
) -> Result<Vec<ActiveStepDto>, AppError> {
    let rows: Vec<ActiveStepDbRow> = sqlx::query_as(
        "SELECT id AS execution_id, test_case_id AS case_id,
                GREATEST(current_step, 1) AS current_step, total_steps
         FROM test_run_frozen_items
         WHERE tenant_id = $1 AND project_id = $2 AND test_run_id = $3 AND state = 'running'
         ORDER BY item_index ASC",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(run_id)
    .fetch_all(&mut **tx)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| ActiveStepDto {
            execution_id: r.execution_id,
            case_id: r.case_id,
            current_step: r.current_step.max(1) as u32,
            total_steps: r.total_steps.max(1) as u32,
        })
        .collect())
}

pub async fn list_frozen_item_reports(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    run_id: &str,
) -> Result<Vec<FrozenItemReportDto>, AppError> {
    #[derive(sqlx::FromRow)]
    struct ReportItemRow {
        id: String,
        test_case_id: String,
        case_record_id: String,
        case_revision: i32,
        acceptance_id: Option<String>,
        title: String,
        frozen_steps: Value,
        state: String,
        first_outcome: Option<String>,
        latest_outcome: Option<String>,
        attempt_count: i32,
        verdict_reason: Option<String>,
        execution_path: Option<String>,
        environment_fingerprint: Option<Value>,
        artifact_id: Option<String>,
        executed_at: Option<DateTime<Utc>>,
    }

    let rows: Vec<ReportItemRow> = sqlx::query_as(
        "SELECT fi.id, fi.test_case_id, fi.case_record_id, fi.case_revision,
                fi.acceptance_id, fi.title, fi.frozen_steps, fi.state,
                fi.first_outcome, fi.latest_outcome, fi.attempt_count,
                att.verdict_reason, att.execution_path, att.environment_fingerprint,
                att.artifact_id, att.created_at AS executed_at
         FROM test_run_frozen_items fi
         LEFT JOIN LATERAL (
             SELECT verdict_reason, execution_path, environment_fingerprint, artifact_id, created_at
             FROM test_run_item_attempts a
             WHERE a.tenant_id = fi.tenant_id
               AND a.project_id = fi.project_id
               AND a.frozen_item_id = fi.id
             ORDER BY a.attempt_no DESC, a.created_at DESC
             LIMIT 1
         ) att ON TRUE
         WHERE fi.tenant_id = $1 AND fi.project_id = $2 AND fi.test_run_id = $3
         ORDER BY fi.item_index ASC",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(run_id)
    .fetch_all(&mut **tx)
    .await?;

    Ok(rows
        .into_iter()
        .map(|i| {
            let failure_category = if i.latest_outcome.as_deref() == Some("failed") {
                i.verdict_reason.as_deref().map(|reason| {
                    crate::modules::test_runs::preflight::classify_verdict_reason(reason)
                        .as_str()
                        .to_string()
                })
            } else {
                None
            };
            FrozenItemReportDto {
                execution_id: i.id,
                case_id: i.test_case_id,
                case_record_id: i.case_record_id,
                case_revision: i.case_revision,
                title: i.title,
                state: i.state,
                first_outcome: i.first_outcome,
                latest_outcome: i.latest_outcome,
                attempt_count: i.attempt_count,
                acceptance_id: i.acceptance_id,
                frozen_steps: i.frozen_steps,
                verdict_reason: i.verdict_reason,
                failure_category,
                execution_path: i.execution_path,
                environment_fingerprint: i.environment_fingerprint,
                artifact_id: i.artifact_id,
                executed_at: i.executed_at,
            }
        })
        .collect())
}

/// 依据 `test_run_frozen_items` 重算运行聚合计数（分母始终是冻结项数，重试绝不增加分母）。
pub async fn recompute_run_summary_metrics(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    run_id: &str,
) -> Result<Value, AppError> {
    let items = list_frozen_items(tx, tenant_id, project_id, run_id).await?;
    let total = items.len() as u64;
    let mut passed = 0u64;
    let mut failed = 0u64;
    let mut unknown = 0u64;
    let mut completed = 0u64;

    for item in &items {
        match item.state.as_str() {
            "passed" => {
                passed += 1;
                completed += 1;
            }
            "failed" => {
                failed += 1;
                completed += 1;
            }
            "unknown" => {
                unknown += 1;
            }
            _ => {}
        }
    }

    let metrics = json!({
        "total": total,
        "passed": passed,
        "failed": failed,
        "completed": completed,
        "unknown": unknown
    });

    sqlx::query(
        "UPDATE test_runs
         SET summary_metrics = $4
         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(run_id)
    .bind(&metrics)
    .execute(&mut **tx)
    .await?;

    Ok(metrics)
}

#[derive(Debug, Clone)]
pub struct NewRunArtifact<'a> {
    pub artifact_id: &'a str,
    pub tenant_id: &'a str,
    pub project_id: &'a str,
    pub run_id: &'a str,
    pub object_key: &'a str,
    pub content_type: &'a str,
    pub size_bytes: i64,
    pub sha256: &'a str,
}

pub async fn insert_run_artifact(
    tx: &mut Transaction<'static, Postgres>,
    art: NewRunArtifact<'_>,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO run_artifacts
            (id, tenant_id, project_id, test_run_id, object_key, content_type, size_bytes, sha256)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(art.artifact_id)
    .bind(art.tenant_id)
    .bind(art.project_id)
    .bind(art.run_id)
    .bind(art.object_key)
    .bind(art.content_type)
    .bind(art.size_bytes)
    .bind(art.sha256)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn find_step_journal(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    workflow_id: &str,
    call_uid: &str,
) -> Result<Option<StepJournalRow>, AppError> {
    let row: Option<StepJournalRow> = sqlx::query_as(
        "SELECT workflow_id, call_uid, execution_epoch, state, command_ref, outcome_ref
         FROM workflow_step_journals
         WHERE tenant_id = $1 AND project_id = $2 AND workflow_id = $3 AND call_uid = $4
         FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(workflow_id)
    .bind(call_uid)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row)
}

/// 在 SQL 查询阶段直接施加租户、项目和用户级可见性谓词（严禁拉取后再内存过滤）。
pub async fn list_visible_runs(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    actor: &ActorContext,
    after: Option<(DateTime<Utc>, String)>,
    limit: i64,
) -> Result<Vec<RunProjectionRow>, AppError> {
    let caller_uid: Option<&str> = match actor {
        ActorContext::User(u) => Some(u.user_id.as_str()),
        ActorContext::Ci(_) => None,
    };

    let rows: Vec<RawRunDbRow> = match after {
        Some((cursor_ts, cursor_id)) => {
            sqlx::query_as(
                "SELECT
                    tr.id,
                    tr.tenant_id,
                    tr.project_id,
                    tr.name,
                    tr.owner_user_id,
                    tr.visibility_scope,
                    COALESCE(dw.status, tr.status) AS effective_status,
                    tr.summary_metrics,
                    tr.created_at,
                    dw.deadline_at,
                    dw.control_version,
                    dw.projection_version,
                    dw.stop_reason,
                    dw.cleanup_pending,
                    dw.updated_at
                 FROM test_runs tr
                 LEFT JOIN durable_workflows dw
                   ON dw.tenant_id = tr.tenant_id
                  AND dw.project_id = tr.project_id
                  AND dw.test_run_id = tr.id
                 WHERE tr.tenant_id = $1
                   AND tr.project_id = $2
                   AND (
                       tr.visibility_scope = 'project'
                       OR ($3::TEXT IS NOT NULL AND tr.visibility_scope = 'private' AND tr.owner_user_id = $3)
                   )
                   AND (tr.created_at, tr.id) < ($4, $5)
                 ORDER BY tr.created_at DESC, tr.id DESC
                 LIMIT $6",
            )
            .bind(tenant_id)
            .bind(project_id)
            .bind(caller_uid)
            .bind(cursor_ts)
            .bind(cursor_id)
            .bind(limit)
            .fetch_all(&mut **tx)
            .await?
        }
        None => {
            sqlx::query_as(
                "SELECT
                    tr.id,
                    tr.tenant_id,
                    tr.project_id,
                    tr.name,
                    tr.owner_user_id,
                    tr.visibility_scope,
                    COALESCE(dw.status, tr.status) AS effective_status,
                    tr.summary_metrics,
                    tr.created_at,
                    dw.deadline_at,
                    dw.control_version,
                    dw.projection_version,
                    dw.stop_reason,
                    dw.cleanup_pending,
                    dw.updated_at
                 FROM test_runs tr
                 LEFT JOIN durable_workflows dw
                   ON dw.tenant_id = tr.tenant_id
                  AND dw.project_id = tr.project_id
                  AND dw.test_run_id = tr.id
                 WHERE tr.tenant_id = $1
                   AND tr.project_id = $2
                   AND (
                       tr.visibility_scope = 'project'
                       OR ($3::TEXT IS NOT NULL AND tr.visibility_scope = 'private' AND tr.owner_user_id = $3)
                   )
                 ORDER BY tr.created_at DESC, tr.id DESC
                 LIMIT $4",
            )
            .bind(tenant_id)
            .bind(project_id)
            .bind(caller_uid)
            .bind(limit)
            .fetch_all(&mut **tx)
            .await?
        }
    };

    rows.into_iter().map(map_run_db_row).collect()
}

pub async fn find_visible_run(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    run_id: &str,
    actor: &ActorContext,
) -> Result<Option<RunProjectionRow>, AppError> {
    let caller_uid: Option<&str> = match actor {
        ActorContext::User(u) => Some(u.user_id.as_str()),
        ActorContext::Ci(_) => None,
    };

    let row: Option<RawRunDbRow> = sqlx::query_as(
        "SELECT
            tr.id,
            tr.tenant_id,
            tr.project_id,
            tr.name,
            tr.owner_user_id,
            tr.visibility_scope,
            COALESCE(dw.status, tr.status) AS effective_status,
            tr.summary_metrics,
            tr.created_at,
            dw.deadline_at,
            dw.control_version,
            dw.projection_version,
            dw.stop_reason,
            dw.cleanup_pending,
            dw.updated_at
         FROM test_runs tr
         LEFT JOIN durable_workflows dw
           ON dw.tenant_id = tr.tenant_id
          AND dw.project_id = tr.project_id
          AND dw.test_run_id = tr.id
         WHERE tr.tenant_id = $1
           AND tr.project_id = $2
           AND tr.id = $3
           AND (
               tr.visibility_scope = 'project'
               OR ($4::TEXT IS NOT NULL AND tr.visibility_scope = 'private' AND tr.owner_user_id = $4)
           )",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(run_id)
    .bind(caller_uid)
    .fetch_optional(&mut **tx)
    .await?;

    match row {
        Some(r) => Ok(Some(map_run_db_row(r)?)),
        None => Ok(None),
    }
}

pub async fn find_run_projection_internal(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    run_id: &str,
) -> Result<Option<RunProjectionRow>, AppError> {
    let row: Option<RawRunDbRow> = sqlx::query_as(
        "SELECT
            tr.id,
            tr.tenant_id,
            tr.project_id,
            tr.name,
            tr.owner_user_id,
            tr.visibility_scope,
            COALESCE(dw.status, tr.status) AS effective_status,
            tr.summary_metrics,
            tr.created_at,
            dw.deadline_at,
            dw.control_version,
            dw.projection_version,
            dw.stop_reason,
            dw.cleanup_pending,
            dw.updated_at
         FROM test_runs tr
         LEFT JOIN durable_workflows dw
           ON dw.tenant_id = tr.tenant_id
          AND dw.project_id = tr.project_id
          AND dw.test_run_id = tr.id
         WHERE tr.tenant_id = $1
           AND tr.project_id = $2
           AND tr.id = $3",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(run_id)
    .fetch_optional(&mut **tx)
    .await?;

    match row {
        Some(r) => Ok(Some(map_run_db_row(r)?)),
        None => Ok(None),
    }
}

pub async fn list_run_artifacts(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    run_id: &str,
) -> Result<Vec<EvidenceItemDto>, AppError> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, content_type
         FROM run_artifacts
         WHERE tenant_id = $1 AND project_id = $2 AND test_run_id = $3
         ORDER BY created_at ASC, id ASC",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(run_id)
    .fetch_all(&mut **tx)
    .await?;

    Ok(rows
        .into_iter()
        .map(|(artifact_id, content_type)| EvidenceItemDto {
            artifact_id,
            content_type,
        })
        .collect())
}

pub async fn find_artifact_with_parent_run(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    artifact_id: &str,
) -> Result<Option<ArtifactWithRunRow>, AppError> {
    let row: Option<ArtifactWithRunDbRow> = sqlx::query_as(
        "SELECT
            ra.id AS artifact_id,
            ra.tenant_id,
            ra.project_id,
            ra.test_run_id,
            ra.object_key,
            ra.content_type,
            ra.size_bytes,
            tr.visibility_scope,
            tr.owner_user_id
         FROM run_artifacts ra
         JOIN test_runs tr
           ON tr.tenant_id = ra.tenant_id
          AND tr.project_id = ra.project_id
          AND tr.id = ra.test_run_id
         WHERE ra.tenant_id = $1
           AND ra.project_id = $2
           AND ra.id = $3",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(artifact_id)
    .fetch_optional(&mut **tx)
    .await?;

    match row {
        Some(r) => {
            let run_visibility = VisibilityScope::parse(&r.visibility_scope).ok_or_else(|| {
                AppError::Internal(anyhow::anyhow!(
                    "invalid visibility_scope '{}'",
                    r.visibility_scope
                ))
            })?;
            Ok(Some(ArtifactWithRunRow {
                artifact_id: r.artifact_id,
                tenant_id: r.tenant_id,
                project_id: r.project_id,
                test_run_id: r.test_run_id,
                object_key: r.object_key,
                content_type: r.content_type,
                size_bytes: r.size_bytes,
                run_visibility,
                run_owner_user_id: r.owner_user_id,
            }))
        }
        None => Ok(None),
    }
}
