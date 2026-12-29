use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use shared_protocol::{
    AcceptedRunDto, EvidenceItemDto, LiveMatrixDto, ProgressEventDto, ResyncEventDto, ResyncReason,
    RunListDto, RunReportDto, RunStatus, VisibilityScope,
};
use sqlx::PgPool;

use crate::config::AppConfig;
use crate::error::AppError;
use crate::infra::clock::Clock;
use crate::infra::db::{run_in_tenant_tx, TenantScope};
use crate::infra::events::{EventBus, RunStreamFrame, StreamReplayResult};
use crate::infra::storage::{ByteRange, ObjectBytes, ObjectStorage};
use crate::modules::audit::{append_audit_log, NewAuditEntry};
use crate::modules::authz::domain::{BoundListCursor, PermissionKey, ResourceAccessError};
use crate::modules::authz::service::AuthzService;
use crate::modules::identity::domain::{sha256_hex, ActorContext};
use crate::modules::requirements::service::RequirementsService;
use crate::modules::test_runs::domain::{
    canonical_fingerprint, compute_initial_clocks, format_control_etag, format_stream_cursor,
    is_terminal_status, parse_control_etag, parse_stream_cursor, plan_cancel_transition,
    plan_pause_transition, validate_create_run, validate_resume_transition, CreateRunRequest,
    CreateRunSelection, ReconcileDecision, StopReason, IDEMPOTENCY_RETENTION_AFTER_DEADLINE_HOURS,
};
use crate::modules::test_runs::executor::{
    StepExecFault, StepExecInput, StepExecOutcome, WebStepExecutor,
};
use crate::modules::test_runs::healer::{HealRequest, StubWebStepHealer, WebStepHealer};
use crate::modules::test_runs::repo::{
    self, CreateRunTxParams, IdempotencyInsert, IdempotencyKeyScope, NewRunArtifact,
    PauseUpdateParams, StopUpdateParams,
};

#[derive(Debug, Clone)]
pub struct AuthorizedStreamContext {
    pub tenant_id: String,
    pub project_id: String,
    pub run_id: String,
    pub actor: ActorContext,
    pub initial_authz_revision: i64,
    pub initial_projection_version: i64,
    pub replay_events: Vec<(String, ProgressEventDto)>,
    pub initial_resync: Option<ResyncEventDto>,
}

#[derive(Debug, Clone)]
pub struct ClaimedWorkflow {
    pub tenant_id: String,
    pub project_id: String,
    pub workflow_id: String,
    pub run_id: String,
    pub worker_id: String,
    pub execution_epoch: i64,
    pub resource_key: String,
    pub deadline_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepDispatchResult {
    StepCompleted {
        frozen_item_id: String,
        call_uid: String,
        outcome: String,
        artifact_id: Option<String>,
        run_status: RunStatus,
    },
    WaitingReconcile {
        frozen_item_id: String,
        call_uid: String,
    },
    NotExecuted {
        frozen_item_id: String,
        call_uid: String,
    },
    RunNotDispatchable {
        status: RunStatus,
    },
    RunCompleted,
}

#[derive(Debug, Clone, Serialize)]
pub struct CacheMetricsDto {
    pub total_rows: i64,
    pub valid_rows: i64,
    pub total_hits: i64,
    pub total_heals: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExecutionPathCountDto {
    pub execution_path: String,
    pub attempts: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LlmUsageMetricDto {
    pub resource_kind: String,
    pub calls: f64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExecutionMetricsDto {
    pub cache: CacheMetricsDto,
    pub attempts_by_path: Vec<ExecutionPathCountDto>,
    pub llm_usage: Vec<LlmUsageMetricDto>,
}

/// 单次运行内 LLM 自愈兜底的最大调用次数，超过后保持确定性失败，不无限消耗模型预算。
pub const MAX_LLM_HEALS_PER_RUN: i64 = 5;

#[derive(Clone)]
pub struct TestRunService {
    pool: PgPool,
    config: AppConfig,
    authz: AuthzService,
    storage: ObjectStorage,
    events: EventBus,
    clock: Arc<dyn Clock>,
    requirements: Option<RequirementsService>,
    web_healer: Arc<dyn WebStepHealer>,
}

impl TestRunService {
    pub fn new(
        pool: PgPool,
        config: AppConfig,
        authz: AuthzService,
        storage: ObjectStorage,
        events: EventBus,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            pool,
            config,
            authz,
            storage,
            events,
            clock,
            requirements: None,
            web_healer: Arc::new(StubWebStepHealer),
        }
    }

    pub fn with_requirements(mut self, requirements: RequirementsService) -> Self {
        self.requirements = Some(requirements);
        self
    }

    pub fn with_web_healer(mut self, web_healer: Arc<dyn WebStepHealer>) -> Self {
        self.web_healer = web_healer;
        self
    }

    pub fn events(&self) -> &EventBus {
        &self.events
    }

    pub fn authz(&self) -> &AuthzService {
        &self.authz
    }

    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// 发起测试运行（`POST /api/v1/test/runs`）。
    /// - 授权检查优先于幂等账本；
    /// - 用户发起恒为 `private`、CI 发起恒为 `project`；
    /// - 在同一短事务内完成冻结清单、`test_runs`、`durable_workflows(v1)`、幂等入账与审计。
    pub async fn create_run(
        &self,
        actor: &ActorContext,
        project_id: &str,
        idempotency_key: &str,
        req: CreateRunRequest,
    ) -> Result<(String, AcceptedRunDto), AppError> {
        let idem_key = idempotency_key.trim();
        if idem_key.is_empty() || idem_key.len() > 128 {
            return Err(AppError::InvalidRunInput(
                "Idempotency-Key header must be 1..=128 characters".to_string(),
            ));
        }

        // 1. 授权检查优先
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRun)?;

        // 2. 校验 OpenAPI 互斥输入与时长范围
        let validated = validate_create_run(&req)?;
        let fingerprint = canonical_fingerprint(
            "create_test_run",
            &serde_json::to_value(&req).unwrap_or_else(|_| json!({})),
        );

        let now = self.clock.now();
        let clocks = compute_initial_clocks(now, validated.max_duration_seconds);
        let retain_until =
            clocks.deadline_at + Duration::hours(IDEMPOTENCY_RETENTION_AFTER_DEADLINE_HOURS);

        let (visibility_scope, owner_user_id, trigger_type) = match actor {
            ActorContext::User(u) => (
                VisibilityScope::Private,
                Some(u.user_id.clone()),
                "manual".to_string(),
            ),
            ActorContext::Ci(_) => (VisibilityScope::Project, None, "ci_webhook".to_string()),
        };

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let actor_kind = actor.actor_kind().to_string();
        let actor_id = actor.actor_id().to_string();
        let idem_key_owned = idem_key.to_string();

        let (etag, dto, created_fresh) = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let idem_scope = IdempotencyKeyScope {
                    tenant_id: &tid,
                    project_id: &pid,
                    actor_kind: &actor_kind,
                    actor_id: &actor_id,
                    operation: "create_test_run",
                    target: "test_runs_collection",
                    idempotency_key: &idem_key_owned,
                };

                if let Some(existing) = repo::lookup_idempotency(tx, &idem_scope).await? {
                    if existing.request_fingerprint != fingerprint {
                        return Err(AppError::IdempotencyConflict(
                            "Idempotency-Key reused with different request payload".to_string(),
                        ));
                    }
                    let replay: AcceptedRunDto = serde_json::from_value(existing.response_body)
                        .map_err(|e| AppError::Internal(e.into()))?;
                    let etag = existing
                        .control_etag
                        .unwrap_or_else(|| format_control_etag(1));
                    return Ok((etag, replay, false));
                }

                // 解析已审阅用例清单并冻结
                let (suite_id, rc_id, snapshot_ref, env_ver, reviewed_cases) = match validated
                    .selection
                {
                    CreateRunSelection::Cases {
                        case_ids,
                        environment_version,
                    } => {
                        let cases =
                            repo::load_reviewed_cases_by_ids(tx, &tid, &pid, &case_ids).await?;
                        if cases.len() != case_ids.len() {
                            return Err(AppError::InvalidRunInput(
                                "all requested case_ids must exist and be in 'reviewed' status"
                                    .to_string(),
                            ));
                        }
                        (
                            None,
                            None::<String>,
                            None::<String>,
                            Some(environment_version),
                            cases,
                        )
                    }
                    CreateRunSelection::Suite {
                        suite_id,
                        environment_version,
                    } => {
                        let Some(case_ids) =
                            repo::load_suite_case_ids(tx, &tid, &pid, &suite_id).await?
                        else {
                            return Err(AppError::InvalidRunInput(
                                "suite_id not found in project".to_string(),
                            ));
                        };
                        if case_ids.is_empty() {
                            return Err(AppError::InvalidRunInput(
                                "suite has no cases to freeze".to_string(),
                            ));
                        }
                        let cases =
                            repo::load_reviewed_cases_by_ids(tx, &tid, &pid, &case_ids).await?;
                        if cases.len() != case_ids.len() {
                            return Err(AppError::InvalidRunInput(
                                "suite contains unreviewed or missing cases".to_string(),
                            ));
                        }
                        (
                            Some(suite_id),
                            None::<String>,
                            None::<String>,
                            Some(environment_version),
                            cases,
                        )
                    }
                    CreateRunSelection::ReleaseCandidate {
                        release_candidate_id,
                    } => {
                        #[derive(sqlx::FromRow)]
                        struct RcBindRow {
                            environment_version: String,
                            required_case_ids: serde_json::Value,
                            manifest_ref: String,
                            revoked_at: Option<DateTime<Utc>>,
                            baseline_status: String,
                        }

                        let rc: Option<RcBindRow> = sqlx::query_as(
                            "SELECT rc.environment_version, rc.required_case_ids, rc.manifest_ref,
                                        rc.revoked_at, bl.status AS baseline_status
                                 FROM release_candidates rc
                                 JOIN requirement_baselines bl
                                   ON bl.tenant_id = rc.tenant_id
                                  AND bl.project_id = rc.project_id
                                  AND bl.id = rc.baseline_id
                                 WHERE rc.tenant_id = $1 AND rc.project_id = $2 AND rc.id = $3",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&release_candidate_id)
                        .fetch_optional(&mut **tx)
                        .await?;

                        let Some(rc) = rc else {
                            return Err(AppError::NotFound);
                        };
                        if rc.revoked_at.is_some() || rc.baseline_status != "approved" {
                            return Err(AppError::GateBlocked(
                                "release candidate is revoked or baseline is withdrawn".to_string(),
                            ));
                        }
                        let req_case_ids: Vec<String> =
                            serde_json::from_value(rc.required_case_ids).unwrap_or_default();
                        if req_case_ids.is_empty() {
                            return Err(AppError::InvalidRunInput(
                                "release candidate has empty required_case_ids".to_string(),
                            ));
                        }
                        let cases =
                            repo::load_reviewed_cases_by_ids(tx, &tid, &pid, &req_case_ids).await?;
                        if cases.len() != req_case_ids.len() {
                            return Err(AppError::InvalidRunInput(
                                "release candidate references missing or unreviewed cases"
                                    .to_string(),
                            ));
                        }
                        (
                            None,
                            Some(release_candidate_id),
                            Some(rc.manifest_ref),
                            Some(rc.environment_version),
                            cases,
                        )
                    }
                };

                let run_id = format!("trun_{}", ulid::Ulid::generate());
                let wf_id = format!("dwf_{}", ulid::Ulid::generate());
                let grant_hash = sha256_hex(&format!("grant:{tid}:{pid}:{wf_id}:{actor_id}"));
                let driver_config = json!({
                    "environment_version": env_ver,
                    "max_duration_seconds": validated.max_duration_seconds
                });

                // 执行前用例可执行性校验：不可执行的用例不进入冻结清单，避免排队后才失败。
                let mut preflight_failures: Vec<String> = Vec::new();
                for case in &reviewed_cases {
                    let result = crate::modules::test_runs::preflight::validate_case_steps(
                        &case.platform,
                        &case.steps_spec,
                    );
                    if !result.executable {
                        let detail = result
                            .errors
                            .iter()
                            .map(|issue| issue.message.as_str())
                            .collect::<Vec<_>>()
                            .join("; ");
                        preflight_failures.push(format!("{}: {detail}", case.id));
                    }
                }
                if !preflight_failures.is_empty() {
                    return Err(AppError::InvalidRunInput(format!(
                        "test case preflight failed: {}",
                        preflight_failures.join(" | ")
                    )));
                }

                repo::create_run_with_workflow_and_frozen_items(
                    tx,
                    CreateRunTxParams {
                        run_id: &run_id,
                        workflow_id: &wf_id,
                        tenant_id: &tid,
                        project_id: &pid,
                        suite_id: suite_id.as_deref(),
                        release_candidate_id: rc_id.as_deref(),
                        input_snapshot_ref: snapshot_ref.as_deref(),
                        name: &validated.name,
                        owner_user_id: owner_user_id.as_deref(),
                        visibility_scope,
                        trigger_type: &trigger_type,
                        driver_config: &driver_config,
                        grant_hash: &grant_hash,
                        accepted_at: clocks.accepted_at,
                        deadline_at: clocks.deadline_at,
                        initial_queue_deadline_at: clocks.initial_queue_deadline_at,
                        reviewed_cases: &reviewed_cases,
                    },
                )
                .await?;

                let accepted = AcceptedRunDto {
                    test_run_id: run_id.clone(),
                    status: RunStatus::Queued,
                };
                let etag = format_control_etag(1);
                let resp_val =
                    serde_json::to_value(&accepted).map_err(|e| AppError::Internal(e.into()))?;

                repo::insert_idempotency(
                    tx,
                    IdempotencyInsert {
                        scope: idem_scope,
                        request_fingerprint: &fingerprint,
                        http_status: 202,
                        test_run_id: Some(&run_id),
                        control_etag: Some(&etag),
                        response_body: &resp_val,
                        retain_until,
                    },
                )
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: &actor_id,
                        actor_type: &actor_kind,
                        action: "test_run.create",
                        target_type: "test_run",
                        target_id: &run_id,
                        detail: json!({
                            "visibility_scope": visibility_scope.as_str(),
                            "frozen_item_count": reviewed_cases.len(),
                            "max_duration_seconds": validated.max_duration_seconds
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok((etag, accepted, true))
            })
        })
        .await?;

        if created_fresh {
            self.publish_snapshot_frame(&authz.tenant_id, &authz.project_id, &dto.test_run_id)
                .await;
        }

        Ok((etag, dto))
    }

    /// 暂停测试运行（`POST /api/v1/test/runs/{run_id}/pause`）。
    /// 不延长 `deadline_at`；若存在在途或未核实动作进入 `pausing` 并置 `pause_after_reconcile = true`。
    pub async fn pause_run(
        &self,
        actor: &ActorContext,
        project_id: &str,
        run_id: &str,
        idempotency_key: &str,
        if_match: Option<&str>,
    ) -> Result<(String, AcceptedRunDto), AppError> {
        let idem_key = validate_idem_key(idempotency_key)?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let now = self.clock.now();
        let fingerprint = canonical_fingerprint("pause_test_run", &json!({ "run_id": run_id }));

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let rid = run_id.to_string();
        let actor_clone = actor.clone();
        let authz_clone = authz.clone();
        let if_match_owned = if_match.map(|s| s.to_string());

        let (etag, dto, changed) = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let Some(wf) = repo::lock_workflow_by_run_id(tx, &tid, &pid, &rid).await? else {
                    return Err(AppError::NotFound);
                };
                let vis = VisibilityScope::parse(&wf.visibility_scope)
                    .unwrap_or(VisibilityScope::Private);
                check_discover_and_action(
                    &authz_clone,
                    &actor_clone,
                    vis,
                    wf.owner_user_id.as_deref(),
                    PermissionKey::TestRunPause,
                )?;

                let idem_scope = IdempotencyKeyScope {
                    tenant_id: &tid,
                    project_id: &pid,
                    actor_kind: actor_clone.actor_kind(),
                    actor_id: actor_clone.actor_id(),
                    operation: "pause_test_run",
                    target: &rid,
                    idempotency_key: &idem_key,
                };
                if let Some(existing) = repo::lookup_idempotency(tx, &idem_scope).await? {
                    if existing.request_fingerprint != fingerprint {
                        return Err(AppError::IdempotencyConflict(
                            "Idempotency-Key payload mismatch".to_string(),
                        ));
                    }
                    let replay: AcceptedRunDto = serde_json::from_value(existing.response_body)
                        .map_err(|e| AppError::Internal(e.into()))?;
                    return Ok((
                        existing
                            .control_etag
                            .unwrap_or_else(|| format_control_etag(wf.control_version)),
                        replay,
                        false,
                    ));
                }

                // 新请求必须校验 If-Match 强 ETag
                let expected_cv = require_matching_control_version(
                    if_match_owned.as_deref(),
                    wf.control_version,
                )?;
                let _ = expected_cv;

                // 优先应用已到期截止（14 专册 §2：多原因同时观察时先应用截止）
                if let Some(deadline) = wf.deadline_at {
                    if now >= deadline && !is_terminal_status(parse_status(&wf.status)) {
                        let active_res =
                            repo::count_active_resource_leases(tx, &tid, &pid, &wf.workflow_id)
                                .await?
                                + repo::count_active_or_unknown_journals(
                                    tx,
                                    &tid,
                                    &pid,
                                    &wf.workflow_id,
                                )
                                .await?;
                        let next = if active_res > 0 {
                            RunStatus::Stopping
                        } else {
                            RunStatus::TimedOut
                        };
                        repo::apply_stop_update(
                            tx,
                            StopUpdateParams {
                                tenant_id: &tid,
                                project_id: &pid,
                                workflow_id: &wf.workflow_id,
                                run_id: &rid,
                                next_status: next,
                                stop_reason: StopReason::DeadlineExceeded,
                                immediate_finish: active_res == 0,
                                bump_control_version: false,
                                now,
                            },
                        )
                        .await?;
                        return Err(AppError::RunStateConflict(
                            "run already exceeded deadline_at".to_string(),
                        ));
                    }
                }

                let current = parse_status(&wf.status);
                let inflight =
                    repo::count_active_or_unknown_journals(tx, &tid, &pid, &wf.workflow_id).await?;
                let decision = plan_pause_transition(current, inflight > 0)?;

                let (new_cv, _) = repo::apply_pause_update(
                    tx,
                    PauseUpdateParams {
                        tenant_id: &tid,
                        project_id: &pid,
                        workflow_id: &wf.workflow_id,
                        run_id: &rid,
                        next_status: decision.next_status,
                        pause_after_reconcile: decision.pause_after_reconcile,
                        release_slots: decision.release_safe_slots,
                        now,
                    },
                )
                .await?;

                let etag = format_control_etag(new_cv);
                let accepted = AcceptedRunDto {
                    test_run_id: rid.clone(),
                    status: decision.next_status,
                };
                let resp_val =
                    serde_json::to_value(&accepted).map_err(|e| AppError::Internal(e.into()))?;
                let retain_until = wf.deadline_at.unwrap_or(now)
                    + Duration::hours(IDEMPOTENCY_RETENTION_AFTER_DEADLINE_HOURS);

                repo::insert_idempotency(
                    tx,
                    IdempotencyInsert {
                        scope: idem_scope,
                        request_fingerprint: &fingerprint,
                        http_status: 202,
                        test_run_id: Some(&rid),
                        control_etag: Some(&etag),
                        response_body: &resp_val,
                        retain_until,
                    },
                )
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: actor_clone.actor_id(),
                        actor_type: actor_clone.actor_kind(),
                        action: "test_run.pause",
                        target_type: "test_run",
                        target_id: &rid,
                        detail: json!({
                            "from_status": current.as_str(),
                            "to_status": decision.next_status.as_str(),
                            "control_version": new_cv
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok((etag, accepted, true))
            })
        })
        .await?;

        if changed {
            self.publish_snapshot_frame(&authz.tenant_id, &authz.project_id, run_id)
                .await;
        }
        Ok((etag, dto))
    }

    /// 续跑已人工暂停的运行（`POST /api/v1/test/runs/{run_id}/resume`）。
    /// 不改变冻结输入、不延长 `deadline_at`；到期后拒绝续跑。
    pub async fn resume_run(
        &self,
        actor: &ActorContext,
        project_id: &str,
        run_id: &str,
        idempotency_key: &str,
        if_match: Option<&str>,
    ) -> Result<(String, AcceptedRunDto), AppError> {
        let idem_key = validate_idem_key(idempotency_key)?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let now = self.clock.now();
        let fingerprint = canonical_fingerprint("resume_test_run", &json!({ "run_id": run_id }));

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let rid = run_id.to_string();
        let actor_clone = actor.clone();
        let authz_clone = authz.clone();
        let if_match_owned = if_match.map(|s| s.to_string());

        let (etag, dto, changed) = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let Some(wf) = repo::lock_workflow_by_run_id(tx, &tid, &pid, &rid).await? else {
                    return Err(AppError::NotFound);
                };
                let vis = VisibilityScope::parse(&wf.visibility_scope)
                    .unwrap_or(VisibilityScope::Private);
                check_discover_and_action(
                    &authz_clone,
                    &actor_clone,
                    vis,
                    wf.owner_user_id.as_deref(),
                    PermissionKey::TestRunResume,
                )?;

                let idem_scope = IdempotencyKeyScope {
                    tenant_id: &tid,
                    project_id: &pid,
                    actor_kind: actor_clone.actor_kind(),
                    actor_id: actor_clone.actor_id(),
                    operation: "resume_test_run",
                    target: &rid,
                    idempotency_key: &idem_key,
                };
                if let Some(existing) = repo::lookup_idempotency(tx, &idem_scope).await? {
                    if existing.request_fingerprint != fingerprint {
                        return Err(AppError::IdempotencyConflict(
                            "Idempotency-Key payload mismatch".to_string(),
                        ));
                    }
                    let replay: AcceptedRunDto = serde_json::from_value(existing.response_body)
                        .map_err(|e| AppError::Internal(e.into()))?;
                    return Ok((
                        existing
                            .control_etag
                            .unwrap_or_else(|| format_control_etag(wf.control_version)),
                        replay,
                        false,
                    ));
                }

                let _ = require_matching_control_version(
                    if_match_owned.as_deref(),
                    wf.control_version,
                )?;

                let current = parse_status(&wf.status);
                validate_resume_transition(current, wf.deadline_at, now)?;

                // 不允许在存在未核实动作时强行续跑
                let unresolved =
                    repo::count_active_or_unknown_journals(tx, &tid, &pid, &wf.workflow_id).await?;
                if unresolved > 0 {
                    return Err(AppError::RunStateConflict(
                        "cannot resume while unresolved step journals exist".to_string(),
                    ));
                }

                let (new_cv, _) =
                    repo::apply_resume_update(tx, &tid, &pid, &wf.workflow_id, &rid, now).await?;

                let etag = format_control_etag(new_cv);
                let accepted = AcceptedRunDto {
                    test_run_id: rid.clone(),
                    status: RunStatus::Queued,
                };
                let resp_val =
                    serde_json::to_value(&accepted).map_err(|e| AppError::Internal(e.into()))?;
                let retain_until = wf.deadline_at.unwrap_or(now)
                    + Duration::hours(IDEMPOTENCY_RETENTION_AFTER_DEADLINE_HOURS);

                repo::insert_idempotency(
                    tx,
                    IdempotencyInsert {
                        scope: idem_scope,
                        request_fingerprint: &fingerprint,
                        http_status: 202,
                        test_run_id: Some(&rid),
                        control_etag: Some(&etag),
                        response_body: &resp_val,
                        retain_until,
                    },
                )
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: actor_clone.actor_id(),
                        actor_type: actor_clone.actor_kind(),
                        action: "test_run.resume",
                        target_type: "test_run",
                        target_id: &rid,
                        detail: json!({
                            "control_version": new_cv
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok((etag, accepted, true))
            })
        })
        .await?;

        if changed {
            self.publish_snapshot_frame(&authz.tenant_id, &authz.project_id, run_id)
                .await;
        }
        Ok((etag, dto))
    }

    /// 取消运行（`POST /api/v1/test/runs/{run_id}/cancel`）。
    /// 不允许取消已完成任务；持有资源或存在在途动作时进入 `stopping` 收尾窗口，否则直接 `cancelled`。
    pub async fn cancel_run(
        &self,
        actor: &ActorContext,
        project_id: &str,
        run_id: &str,
        idempotency_key: &str,
        if_match: Option<&str>,
    ) -> Result<(String, AcceptedRunDto), AppError> {
        let idem_key = validate_idem_key(idempotency_key)?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let now = self.clock.now();
        let fingerprint = canonical_fingerprint("cancel_test_run", &json!({ "run_id": run_id }));

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let rid = run_id.to_string();
        let actor_clone = actor.clone();
        let authz_clone = authz.clone();
        let if_match_owned = if_match.map(|s| s.to_string());

        let (etag, dto, changed) = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let Some(wf) = repo::lock_workflow_by_run_id(tx, &tid, &pid, &rid).await? else {
                    return Err(AppError::NotFound);
                };
                let vis = VisibilityScope::parse(&wf.visibility_scope)
                    .unwrap_or(VisibilityScope::Private);
                check_discover_and_action(
                    &authz_clone,
                    &actor_clone,
                    vis,
                    wf.owner_user_id.as_deref(),
                    PermissionKey::TestRunCancel,
                )?;

                let idem_scope = IdempotencyKeyScope {
                    tenant_id: &tid,
                    project_id: &pid,
                    actor_kind: actor_clone.actor_kind(),
                    actor_id: actor_clone.actor_id(),
                    operation: "cancel_test_run",
                    target: &rid,
                    idempotency_key: &idem_key,
                };
                if let Some(existing) = repo::lookup_idempotency(tx, &idem_scope).await? {
                    if existing.request_fingerprint != fingerprint {
                        return Err(AppError::IdempotencyConflict(
                            "Idempotency-Key payload mismatch".to_string(),
                        ));
                    }
                    let replay: AcceptedRunDto = serde_json::from_value(existing.response_body)
                        .map_err(|e| AppError::Internal(e.into()))?;
                    return Ok((
                        existing
                            .control_etag
                            .unwrap_or_else(|| format_control_etag(wf.control_version)),
                        replay,
                        false,
                    ));
                }

                let _ = require_matching_control_version(
                    if_match_owned.as_deref(),
                    wf.control_version,
                )?;

                let current = parse_status(&wf.status);
                let active_res =
                    repo::count_active_resource_leases(tx, &tid, &pid, &wf.workflow_id).await?;
                let active_journals =
                    repo::count_active_or_unknown_journals(tx, &tid, &pid, &wf.workflow_id).await?;
                let decision = plan_cancel_transition(current, (active_res + active_journals) > 0)?;

                let (new_cv, _) = repo::apply_stop_update(
                    tx,
                    StopUpdateParams {
                        tenant_id: &tid,
                        project_id: &pid,
                        workflow_id: &wf.workflow_id,
                        run_id: &rid,
                        next_status: decision.next_status,
                        stop_reason: decision.stop_reason,
                        immediate_finish: decision.immediate_finish,
                        bump_control_version: true,
                        now,
                    },
                )
                .await?;

                let etag = format_control_etag(new_cv);
                let accepted = AcceptedRunDto {
                    test_run_id: rid.clone(),
                    status: decision.next_status,
                };
                let resp_val =
                    serde_json::to_value(&accepted).map_err(|e| AppError::Internal(e.into()))?;
                let retain_until = wf.deadline_at.unwrap_or(now)
                    + Duration::hours(IDEMPOTENCY_RETENTION_AFTER_DEADLINE_HOURS);

                repo::insert_idempotency(
                    tx,
                    IdempotencyInsert {
                        scope: idem_scope,
                        request_fingerprint: &fingerprint,
                        http_status: 202,
                        test_run_id: Some(&rid),
                        control_etag: Some(&etag),
                        response_body: &resp_val,
                        retain_until,
                    },
                )
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: actor_clone.actor_id(),
                        actor_type: actor_clone.actor_kind(),
                        action: "test_run.cancel",
                        target_type: "test_run",
                        target_id: &rid,
                        detail: json!({
                            "from_status": current.as_str(),
                            "to_status": decision.next_status.as_str(),
                            "control_version": new_cv
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok((etag, accepted, true))
            })
        })
        .await?;

        if changed {
            self.publish_snapshot_frame(&authz.tenant_id, &authz.project_id, run_id)
                .await;
        }
        Ok((etag, dto))
    }

    /// 核对待确认动作（`POST /api/v1/test/runs/{run_id}/reconcile`）。
    /// - 若确认已完成（`confirmed`）：按原回执收敛该步骤，绝不重复下发；
    /// - 若确认未执行（`not_executed`）：允许按原策略重新排队执行；
    /// - 若先前存在暂停意图（`pause_after_reconcile = true`）：核对后回到 `paused_manual`，绝不偷偷续跑；
    /// - 晚到回执到达已终态任务：仅写入动作账本对账记录，不把终态改回进行中。
    pub async fn reconcile_action(
        &self,
        actor: &ActorContext,
        project_id: &str,
        run_id: &str,
        call_uid: &str,
        decision: ReconcileDecision,
    ) -> Result<AcceptedRunDto, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let now = self.clock.now();
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let rid = run_id.to_string();
        let call_uid_owned = call_uid.to_string();
        let actor_clone = actor.clone();
        let authz_clone = authz.clone();

        let dto = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let Some(wf) = repo::lock_workflow_by_run_id(tx, &tid, &pid, &rid).await? else {
                    return Err(AppError::NotFound);
                };
                let vis = VisibilityScope::parse(&wf.visibility_scope)
                    .unwrap_or(VisibilityScope::Private);
                check_discover_and_action(
                    &authz_clone,
                    &actor_clone,
                    vis,
                    wf.owner_user_id.as_deref(),
                    PermissionKey::TestRunResume,
                )?;

                let Some(journal) =
                    repo::find_step_journal(tx, &tid, &pid, &wf.workflow_id, &call_uid_owned)
                        .await?
                else {
                    return Err(AppError::NotFound);
                };

                let current = parse_status(&wf.status);
                // 晚到有效回执：任务已处于终态时只补记对账记录，绝不改回进行中
                if is_terminal_status(current) {
                    if let ReconcileDecision::Confirmed {
                        outcome,
                        verdict_reason,
                    } = &decision
                    {
                        sqlx::query(
                            "UPDATE workflow_step_journals
                             SET state = 'confirmed', outcome_ref = $5, updated_at = $6
                             WHERE tenant_id = $1 AND project_id = $2 AND workflow_id = $3 AND call_uid = $4",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&wf.workflow_id)
                        .bind(&call_uid_owned)
                        .bind(format!("late_receipt:{outcome}:{verdict_reason}"))
                        .bind(now)
                        .execute(&mut **tx)
                        .await?;
                    }
                    return Ok(AcceptedRunDto {
                        test_run_id: rid,
                        status: current,
                    });
                }

                if journal.state != "unknown" {
                    return Err(AppError::RunStateConflict(format!(
                        "step journal '{}' is in state '{}', not 'unknown'",
                        call_uid_owned, journal.state
                    )));
                }

                let frozen_item_id = journal.command_ref.clone();
                match decision {
                    ReconcileDecision::Confirmed {
                        outcome,
                        verdict_reason,
                    } => {
                        let normalized = if outcome == "passed" {
                            "passed"
                        } else {
                            "failed"
                        };
                        sqlx::query(
                            "UPDATE workflow_step_journals
                             SET state = 'confirmed', outcome_ref = $5, updated_at = $6
                             WHERE tenant_id = $1 AND project_id = $2 AND workflow_id = $3 AND call_uid = $4",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&wf.workflow_id)
                        .bind(&call_uid_owned)
                        .bind(&verdict_reason)
                        .bind(now)
                        .execute(&mut **tx)
                        .await?;

                        let attempt_no: i32 = sqlx::query_scalar(
                            "SELECT attempt_count + 1
                             FROM test_run_frozen_items
                             WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&frozen_item_id)
                        .fetch_one(&mut **tx)
                        .await?;

                        sqlx::query(
                            "INSERT INTO test_run_item_attempts
                                (id, tenant_id, project_id, test_run_id, frozen_item_id, attempt_no, call_uid, outcome, verdict_reason, created_at)
                             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
                        )
                        .bind(format!("att_{}", ulid::Ulid::generate()))
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&rid)
                        .bind(&frozen_item_id)
                        .bind(attempt_no)
                        .bind(&call_uid_owned)
                        .bind(normalized)
                        .bind(&verdict_reason)
                        .bind(now)
                        .execute(&mut **tx)
                        .await?;

                        sqlx::query(
                            "UPDATE test_run_frozen_items
                             SET state = $4,
                                 first_outcome = COALESCE(first_outcome, $4),
                                 latest_outcome = $4,
                                 attempt_count = attempt_count + 1,
                                 updated_at = $5
                             WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&frozen_item_id)
                        .bind(normalized)
                        .bind(now)
                        .execute(&mut **tx)
                        .await?;
                    }
                    ReconcileDecision::NotExecuted { reason } => {
                        sqlx::query(
                            "UPDATE workflow_step_journals
                             SET state = 'not_executed', outcome_ref = $5, updated_at = $6
                             WHERE tenant_id = $1 AND project_id = $2 AND workflow_id = $3 AND call_uid = $4",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&wf.workflow_id)
                        .bind(&call_uid_owned)
                        .bind(&reason)
                        .bind(now)
                        .execute(&mut **tx)
                        .await?;

                        sqlx::query(
                            "UPDATE test_run_frozen_items
                             SET state = 'pending', current_step = 0, updated_at = $4
                             WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&frozen_item_id)
                        .bind(now)
                        .execute(&mut **tx)
                        .await?;
                    }
                }

                let _ = repo::recompute_run_summary_metrics(tx, &tid, &pid, &rid).await?;
                let remaining_unknown =
                    repo::count_active_or_unknown_journals(tx, &tid, &pid, &wf.workflow_id).await?;

                let next_status = if remaining_unknown > 0 {
                    RunStatus::WaitingReconcile
                } else if wf.pause_after_reconcile {
                    // 保留的暂停意图生效：返回 paused_manual，不偷偷续跑
                    RunStatus::PausedManual
                } else {
                    let items = repo::list_frozen_items(tx, &tid, &pid, &rid).await?;
                    let all_done = !items.is_empty()
                        && items.iter().all(|i| i.state == "passed" || i.state == "failed");
                    if all_done {
                        RunStatus::Completed
                    } else if wf.deadline_at.is_some_and(|d| now >= d) {
                        RunStatus::TimedOut
                    } else {
                        RunStatus::Queued
                    }
                };

                let finished_at = if is_terminal_status(next_status) {
                    Some(now)
                } else {
                    None
                };

                if next_status == RunStatus::TimedOut {
                    repo::apply_stop_update(
                        tx,
                        StopUpdateParams {
                            tenant_id: &tid,
                            project_id: &pid,
                            workflow_id: &wf.workflow_id,
                            run_id: &rid,
                            next_status: RunStatus::TimedOut,
                            stop_reason: StopReason::DeadlineExceeded,
                            immediate_finish: true,
                            bump_control_version: false,
                            now,
                        },
                    )
                    .await?;
                } else {
                    sqlx::query(
                        "UPDATE durable_workflows
                         SET status = $4,
                             pause_after_reconcile = CASE WHEN $4 = 'paused_manual' THEN FALSE ELSE pause_after_reconcile END,
                             finished_at = $5,
                             lease_owner_pod = NULL,
                             lease_expires_at = NULL,
                             control_version = control_version + 1,
                             projection_version = projection_version + 1,
                             updated_at = $6
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&wf.workflow_id)
                    .bind(next_status.as_str())
                    .bind(finished_at)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;

                    sqlx::query(
                        "UPDATE test_runs
                         SET status = $4, finished_at = COALESCE($5, finished_at)
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&rid)
                    .bind(next_status.as_str())
                    .bind(finished_at)
                    .execute(&mut **tx)
                    .await?;

                    if next_status == RunStatus::Completed || next_status == RunStatus::PausedManual
                    {
                        repo::release_workflow_resources(tx, &tid, &pid, &wf.workflow_id, now)
                            .await?;
                    }
                }

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: actor_clone.actor_id(),
                        actor_type: actor_clone.actor_kind(),
                        action: "test_run.reconcile",
                        target_type: "test_run",
                        target_id: &rid,
                        detail: json!({
                            "call_uid": call_uid_owned,
                            "next_status": next_status.as_str()
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(AcceptedRunDto {
                    test_run_id: rid,
                    status: next_status,
                })
            })
        })
        .await?;

        self.publish_snapshot_frame(&authz.tenant_id, &authz.project_id, run_id)
            .await;
        Ok(dto)
    }

    /// 安排单个失败冻结项重跑（AC-04：保留 `first_outcome`，不增加 `total` 分母）。
    pub async fn schedule_retry_for_failed_item(
        &self,
        tenant_id: &str,
        project_id: &str,
        run_id: &str,
        frozen_item_id: &str,
    ) -> Result<(), AppError> {
        let now = self.clock.now();
        let scope = TenantScope::with_project(tenant_id.to_string(), project_id.to_string());
        let tid = tenant_id.to_string();
        let pid = project_id.to_string();
        let rid = run_id.to_string();
        let item_id = frozen_item_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let Some(wf) = repo::lock_workflow_by_run_id(tx, &tid, &pid, &rid).await? else {
                    return Err(AppError::NotFound);
                };
                let status = parse_status(&wf.status);
                if is_terminal_status(status) {
                    return Err(AppError::RunStateConflict(
                        "cannot retry item on terminal run".to_string(),
                    ));
                }
                let updated = sqlx::query(
                    "UPDATE test_run_frozen_items
                     SET state = 'pending', current_step = 0, updated_at = $4
                     WHERE tenant_id = $1 AND project_id = $2 AND test_run_id = $3
                       AND id = $5 AND state = 'failed'",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&rid)
                .bind(now)
                .bind(&item_id)
                .execute(&mut **tx)
                .await?;

                if updated.rows_affected() == 0 {
                    return Err(AppError::RunStateConflict(
                        "frozen item is not in failed state".to_string(),
                    ));
                }

                let _ = repo::recompute_run_summary_metrics(tx, &tid, &pid, &rid).await?;
                sqlx::query(
                    "UPDATE durable_workflows
                     SET projection_version = projection_version + 1, updated_at = $4
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&wf.workflow_id)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                Ok(())
            })
        })
        .await?;

        self.publish_snapshot_frame(tenant_id, project_id, run_id)
            .await;
        Ok(())
    }

    /// 扫描并推进排队超时、端到端总截止、以及收尾超时后的资源隔离（AC-06）。
    pub async fn process_timeouts(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> Result<Vec<(String, RunStatus)>, AppError> {
        let now = self.clock.now();
        let scope = TenantScope::with_project(tenant_id.to_string(), project_id.to_string());
        let tid = tenant_id.to_string();
        let pid = project_id.to_string();

        let transitioned = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let mut changes = Vec::new();

                // 1. 正在 stopping 且超过 5 分钟收尾窗口 -> 进入终态并置 cleanup_pending = true，且隔离争议资源
                let stopping_expired: Vec<(String, String, String)> = sqlx::query_as(
                    "SELECT id, test_run_id, stop_reason
                     FROM durable_workflows
                     WHERE tenant_id = $1
                       AND project_id = $2
                       AND lifecycle_policy_version = 1
                       AND status = 'stopping'
                       AND cleanup_deadline_at <= $3
                     FOR UPDATE SKIP LOCKED",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(now)
                .fetch_all(&mut **tx)
                .await?;

                for (wf_id, run_id, reason_str) in stopping_expired {
                    let reason =
                        StopReason::parse(&reason_str).unwrap_or(StopReason::CancelRequested);
                    let terminal = reason.terminal_status();
                    let quarantined =
                        repo::quarantine_workflow_resources(tx, &tid, &pid, &wf_id, now).await?;
                    let active_journals =
                        repo::count_active_or_unknown_journals(tx, &tid, &pid, &wf_id).await?;
                    let cleanup_pending = quarantined > 0 || active_journals > 0;

                    sqlx::query(
                        "UPDATE durable_workflows
                         SET status = $4,
                             finished_at = $5,
                             cleanup_pending = $6,
                             lease_owner_pod = NULL,
                             lease_expires_at = NULL,
                             projection_version = projection_version + 1,
                             updated_at = $5
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&wf_id)
                    .bind(terminal.as_str())
                    .bind(now)
                    .bind(cleanup_pending)
                    .execute(&mut **tx)
                    .await?;

                    sqlx::query(
                        "UPDATE test_runs
                         SET status = $4, finished_at = $5
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&run_id)
                    .bind(terminal.as_str())
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;

                    repo::mark_pending_items_not_executed(tx, &tid, &pid, &run_id, now).await?;
                    changes.push((run_id, terminal));
                }

                // 2. 端到端总截止到期（覆盖 queued / running / pausing / paused_manual / waiting_*）
                let deadline_expired: Vec<(String, String)> = sqlx::query_as(
                    "SELECT id, test_run_id
                     FROM durable_workflows
                     WHERE tenant_id = $1
                       AND project_id = $2
                       AND lifecycle_policy_version = 1
                       AND finished_at IS NULL
                       AND status <> 'stopping'
                       AND deadline_at <= $3
                     FOR UPDATE SKIP LOCKED",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(now)
                .fetch_all(&mut **tx)
                .await?;

                for (wf_id, run_id) in deadline_expired {
                    let active_res =
                        repo::count_active_resource_leases(tx, &tid, &pid, &wf_id).await?;
                    let active_journals =
                        repo::count_active_or_unknown_journals(tx, &tid, &pid, &wf_id).await?;
                    let immediate = (active_res + active_journals) == 0;
                    let next = if immediate {
                        RunStatus::TimedOut
                    } else {
                        RunStatus::Stopping
                    };
                    repo::apply_stop_update(
                        tx,
                        StopUpdateParams {
                            tenant_id: &tid,
                            project_id: &pid,
                            workflow_id: &wf_id,
                            run_id: &run_id,
                            next_status: next,
                            stop_reason: StopReason::DeadlineExceeded,
                            immediate_finish: immediate,
                            bump_control_version: false,
                            now,
                        },
                    )
                    .await?;
                    changes.push((run_id, next));
                }

                // 3. 首次排队窗口耗尽（30 分钟内未取得首步执行）
                let queue_expired: Vec<(String, String)> = sqlx::query_as(
                    "SELECT id, test_run_id
                     FROM durable_workflows
                     WHERE tenant_id = $1
                       AND project_id = $2
                       AND lifecycle_policy_version = 1
                       AND status = 'queued'
                       AND first_step_at IS NULL
                       AND initial_queue_deadline_at <= $3
                     FOR UPDATE SKIP LOCKED",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(now)
                .fetch_all(&mut **tx)
                .await?;

                for (wf_id, run_id) in queue_expired {
                    repo::apply_stop_update(
                        tx,
                        StopUpdateParams {
                            tenant_id: &tid,
                            project_id: &pid,
                            workflow_id: &wf_id,
                            run_id: &run_id,
                            next_status: RunStatus::TimedOut,
                            stop_reason: StopReason::QueueTimeout,
                            immediate_finish: true,
                            bump_control_version: false,
                            now,
                        },
                    )
                    .await?;
                    changes.push((run_id, RunStatus::TimedOut));
                }

                Ok(changes)
            })
        })
        .await?;

        for (run_id, _) in &transitioned {
            self.publish_snapshot_frame(tenant_id, project_id, run_id)
                .await;
        }
        Ok(transitioned)
    }

    /// Worker 原子认领工作流（递增 `lease_epoch` 并获取独占执行槽；被隔离资源数据库级禁止借用）。
    pub async fn worker_claim_run(
        &self,
        tenant_id: &str,
        project_id: &str,
        target_run_id: Option<&str>,
        worker_id: &str,
        resource_key: &str,
        lease_ttl: Duration,
    ) -> Result<Option<ClaimedWorkflow>, AppError> {
        let _ = self.process_timeouts(tenant_id, project_id).await?;
        let now = self.clock.now();
        let lease_expires = now + lease_ttl;

        let scope = TenantScope::with_project(tenant_id.to_string(), project_id.to_string());
        let tid = tenant_id.to_string();
        let pid = project_id.to_string();
        let target = target_run_id.map(|s| s.to_string());
        let wid = worker_id.to_string();
        let rkey = resource_key.to_string();

        let claimed = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct ClaimCandidateRow {
                    id: String,
                    test_run_id: String,
                    deadline_at: DateTime<Utc>,
                    lease_owner_pod: Option<String>,
                    lease_epoch: i64,
                }

                let candidate: Option<ClaimCandidateRow> = if let Some(ref rid) = target {
                    sqlx::query_as(
                        "SELECT id, test_run_id, deadline_at, lease_owner_pod, lease_epoch
                             FROM durable_workflows
                             WHERE tenant_id = $1
                               AND project_id = $2
                               AND test_run_id = $3
                               AND lifecycle_policy_version = 1
                               AND finished_at IS NULL
                               AND deadline_at > $4
                               AND (
                                   (status = 'queued' AND (first_step_at IS NOT NULL OR initial_queue_deadline_at > $4))
                                   OR (status = 'running' AND (lease_expires_at IS NULL OR lease_expires_at <= $4))
                               )
                             FOR UPDATE SKIP LOCKED",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(rid)
                    .bind(now)
                    .fetch_optional(&mut **tx)
                    .await?
                } else {
                    sqlx::query_as(
                        "SELECT id, test_run_id, deadline_at, lease_owner_pod, lease_epoch
                             FROM durable_workflows
                             WHERE tenant_id = $1
                               AND project_id = $2
                               AND lifecycle_policy_version = 1
                               AND finished_at IS NULL
                               AND deadline_at > $3
                               AND (
                                   (status = 'queued' AND (first_step_at IS NOT NULL OR initial_queue_deadline_at > $3))
                                   OR (status = 'running' AND (lease_expires_at IS NULL OR lease_expires_at <= $3))
                               )
                             ORDER BY accepted_at ASC, id ASC
                             LIMIT 1
                             FOR UPDATE SKIP LOCKED",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(now)
                    .fetch_optional(&mut **tx)
                    .await?
                };

                let Some(ClaimCandidateRow {
                    id: wf_id,
                    test_run_id: run_id,
                    deadline_at,
                    lease_owner_pod: old_owner,
                    lease_epoch: old_epoch,
                }) = candidate
                else {
                    return Ok(None);
                };

                let new_epoch = old_epoch + 1;
                let acquired = repo::try_acquire_resource_lease(
                    tx, &tid, &pid, &rkey, &wf_id, new_epoch, now,
                )
                .await?;
                if !acquired {
                    return Ok(None);
                }

                let is_failover = old_owner.is_some();
                sqlx::query(
                    "UPDATE durable_workflows
                     SET status = 'running',
                         lease_owner_pod = $4,
                         lease_expires_at = $5,
                         lease_epoch = $6,
                         failover_count = failover_count + CASE WHEN $7 THEN 1 ELSE 0 END,
                         projection_version = projection_version + 1,
                         updated_at = $8
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&wf_id)
                .bind(&wid)
                .bind(lease_expires)
                .bind(new_epoch)
                .bind(is_failover)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                sqlx::query(
                    "UPDATE test_runs
                     SET status = 'running', started_at = COALESCE(started_at, $4)
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&run_id)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                Ok(Some(ClaimedWorkflow {
                    tenant_id: tid,
                    project_id: pid,
                    workflow_id: wf_id,
                    run_id,
                    worker_id: wid,
                    execution_epoch: new_epoch,
                    resource_key: rkey,
                    deadline_at,
                }))
            })
        })
        .await?;

        if let Some(ref c) = claimed {
            self.publish_snapshot_frame(&c.tenant_id, &c.project_id, &c.run_id)
                .await;
        }
        Ok(claimed)
    }

    /// Worker 推进单个确定性冻结步骤（短事务写意图 → 事务外执行 Playwright/上传 MinIO → 带 `lease_epoch` 围栏提交结果）。
    pub async fn worker_execute_next_step(
        &self,
        claimed: &ClaimedWorkflow,
        executor: &dyn WebStepExecutor,
        target_url: &str,
    ) -> Result<StepDispatchResult, AppError> {
        let now_dispatch = self.clock.now();
        let scope =
            TenantScope::with_project(claimed.tenant_id.clone(), claimed.project_id.clone());

        // Phase 1: 短事务检查围栏、截止与未决动作，持久化 `workflow_step_journals(state='dispatching')`
        struct Phase1Dispatch {
            frozen_item_id: String,
            call_uid: String,
            assertion: String,
            remaining: std::time::Duration,
            preflight_error: Option<String>,
            cache_hit_id: Option<String>,
            case_id: String,
            case_title: String,
            platform: String,
            case_revision: i32,
            frozen_steps: Value,
        }
        enum Phase1Outcome {
            Dispatch(Box<Phase1Dispatch>),
            NotDispatchable(RunStatus),
            Completed,
            BlockedByUnknown {
                frozen_item_id: String,
                call_uid: String,
            },
        }

        let tid = claimed.tenant_id.clone();
        let pid = claimed.project_id.clone();
        let rid = claimed.run_id.clone();
        let wid = claimed.worker_id.clone();
        let epoch = claimed.execution_epoch;

        let phase1 = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let Some(wf) = repo::lock_workflow_by_run_id(tx, &tid, &pid, &rid).await? else {
                    return Err(AppError::NotFound);
                };
                if wf.lease_owner_pod.as_deref() != Some(wid.as_str()) || wf.lease_epoch != epoch {
                    return Err(AppError::StaleExecutionEpoch);
                }

                let current = parse_status(&wf.status);
                if current != RunStatus::Running {
                    return Ok(Phase1Outcome::NotDispatchable(current));
                }

                if let Some(deadline) = wf.deadline_at {
                    if now_dispatch >= deadline {
                        repo::apply_stop_update(
                            tx,
                            StopUpdateParams {
                                tenant_id: &tid,
                                project_id: &pid,
                                workflow_id: &wf.workflow_id,
                                run_id: &rid,
                                next_status: RunStatus::Stopping,
                                stop_reason: StopReason::DeadlineExceeded,
                                immediate_finish: false,
                                bump_control_version: false,
                                now: now_dispatch,
                            },
                        )
                        .await?;
                        return Ok(Phase1Outcome::NotDispatchable(RunStatus::Stopping));
                    }
                }

                // 若存在未核实或残留 dispatching 动作，严禁重复下发，转入 waiting_reconcile
                let unresolved: Option<(String, String)> = sqlx::query_as(
                    "SELECT call_uid, command_ref
                     FROM workflow_step_journals
                     WHERE tenant_id = $1 AND project_id = $2 AND workflow_id = $3
                       AND state IN ('dispatching', 'unknown')
                     LIMIT 1",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&wf.workflow_id)
                .fetch_optional(&mut **tx)
                .await?;

                if let Some((call_uid, cmd_ref)) = unresolved {
                    sqlx::query(
                        "UPDATE workflow_step_journals
                         SET state = 'unknown', updated_at = $5
                         WHERE tenant_id = $1 AND project_id = $2 AND workflow_id = $3 AND call_uid = $4",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&wf.workflow_id)
                    .bind(&call_uid)
                    .bind(now_dispatch)
                    .execute(&mut **tx)
                    .await?;

                    sqlx::query(
                        "UPDATE test_run_frozen_items
                         SET state = 'unknown', updated_at = $4
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&cmd_ref)
                    .bind(now_dispatch)
                    .execute(&mut **tx)
                    .await?;

                    let _ = repo::recompute_run_summary_metrics(tx, &tid, &pid, &rid).await?;
                    sqlx::query(
                        "UPDATE durable_workflows
                         SET status = 'waiting_reconcile', projection_version = projection_version + 1, updated_at = $4
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&wf.workflow_id)
                    .bind(now_dispatch)
                    .execute(&mut **tx)
                    .await?;
                    sqlx::query(
                        "UPDATE test_runs SET status = 'waiting_reconcile' WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&rid)
                    .execute(&mut **tx)
                    .await?;

                    return Ok(Phase1Outcome::BlockedByUnknown {
                        frozen_item_id: cmd_ref,
                        call_uid,
                    });
                }

                let items = repo::list_frozen_items(tx, &tid, &pid, &rid).await?;
                let next_item = items.iter().find(|i| i.state == "pending");
                let Some(item) = next_item else {
                    let all_concluded = !items.is_empty()
                        && items.iter().all(|i| i.state == "passed" || i.state == "failed");
                    if all_concluded {
                        let _ = repo::recompute_run_summary_metrics(tx, &tid, &pid, &rid).await?;
                        sqlx::query(
                            "UPDATE durable_workflows
                             SET status = 'completed', finished_at = $4,
                                 lease_owner_pod = NULL, lease_expires_at = NULL,
                                 projection_version = projection_version + 1, updated_at = $4
                             WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&wf.workflow_id)
                        .bind(now_dispatch)
                        .execute(&mut **tx)
                        .await?;
                        sqlx::query(
                            "UPDATE test_runs SET status = 'completed', finished_at = $4
                             WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&rid)
                        .bind(now_dispatch)
                        .execute(&mut **tx)
                        .await?;
                        repo::release_workflow_resources(
                            tx,
                            &tid,
                            &pid,
                            &wf.workflow_id,
                            now_dispatch,
                        )
                        .await?;
                        return Ok(Phase1Outcome::Completed);
                    }
                    return Ok(Phase1Outcome::NotDispatchable(current));
                };

                let next_attempt = item.attempt_count + 1;
                let call_uid = format!("call:{}:{}:a{}", rid, item.id, next_attempt);

                let platform: String = sqlx::query_scalar(
                    "SELECT platform FROM test_cases
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&item.test_case_id)
                .fetch_optional(&mut **tx)
                .await?
                .unwrap_or_else(|| "web".to_string());

                #[derive(sqlx::FromRow)]
                struct CacheRow {
                    id: String,
                    steps_cache: Value,
                }
                let cache: Option<CacheRow> = sqlx::query_as(
                    "SELECT id, steps_cache FROM test_action_caches
                     WHERE tenant_id = $1 AND test_case_id = $2 AND platform = $3
                       AND cache_version = $4 AND status = 'valid'",
                )
                .bind(&tid)
                .bind(&item.test_case_id)
                .bind(&platform)
                .bind(item.case_revision)
                .fetch_optional(&mut **tx)
                .await?;

                let cached_assertion = cache.as_ref().and_then(|row| {
                    let steps_match =
                        row.steps_cache.get("steps_spec") == Some(&item.frozen_steps);
                    let assertion = row
                        .steps_cache
                        .get("assertion")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    match assertion {
                        Some(value)
                            if steps_match
                                && crate::modules::test_runs::preflight::validate_assertion(
                                    &value,
                                )
                                .is_ok() =>
                        {
                            Some(value)
                        }
                        _ => None,
                    }
                });

                let compiled_assertion =
                    crate::modules::test_runs::preflight::extract_assertion(&item.frozen_steps);
                let (assertion, preflight_error, cache_hit_id) =
                    if let Some(cached) = cached_assertion {
                        (
                            cached,
                            None,
                            cache.as_ref().map(|row| row.id.clone()),
                        )
                    } else if let Some(compiled) = compiled_assertion {
                        let validation =
                            crate::modules::test_runs::preflight::validate_case_steps(
                                &platform,
                                &item.frozen_steps,
                            );
                        if !validation.executable {
                            let detail = validation
                                .errors
                                .iter()
                                .map(|issue| format!("{}: {}", issue.code, issue.message))
                                .collect::<Vec<_>>()
                                .join("; ");
                            (String::new(), Some(detail), None)
                        } else {
                            let steps_cache = json!({
                                "assertion": &compiled,
                                "steps_spec": &item.frozen_steps,
                                "case_revision": item.case_revision,
                                "platform": platform,
                            });
                            if let Some(existing) = cache.as_ref() {
                                sqlx::query(
                                    "UPDATE test_action_caches
                                     SET steps_cache = $3, status = 'valid',
                                         heal_count = heal_count + 1, updated_at = $4
                                     WHERE tenant_id = $1 AND id = $2",
                                )
                                .bind(&tid)
                                .bind(&existing.id)
                                .bind(&steps_cache)
                                .bind(now_dispatch)
                                .execute(&mut **tx)
                                .await?;
                            } else {
                                sqlx::query(
                                    "INSERT INTO test_action_caches
                                        (id, tenant_id, test_case_id, platform, cache_version,
                                         steps_cache, hit_count, heal_count, status, updated_at)
                                     VALUES ($1, $2, $3, $4, $5, $6, 0, 0, 'valid', $7)
                                     ON CONFLICT (test_case_id, platform, cache_version)
                                     DO UPDATE SET steps_cache = EXCLUDED.steps_cache,
                                                   status = 'valid', updated_at = EXCLUDED.updated_at",
                                )
                                .bind(format!("tac_{}", ulid::Ulid::generate()))
                                .bind(&tid)
                                .bind(&item.test_case_id)
                                .bind(&platform)
                                .bind(item.case_revision)
                                .bind(&steps_cache)
                                .bind(now_dispatch)
                                .execute(&mut **tx)
                                .await?;
                            }
                            (compiled, None, None)
                        }
                    } else {
                        (
                            String::new(),
                            Some(
                                "ASSERTION_MISSING: steps_spec must include at least one assertion"
                                    .to_string(),
                            ),
                            None,
                        )
                    };

                sqlx::query(
                    "INSERT INTO workflow_step_journals
                        (tenant_id, project_id, workflow_id, call_uid, execution_epoch, state, command_ref, updated_at)
                     VALUES ($1, $2, $3, $4, $5, 'dispatching', $6, $7)
                     ON CONFLICT (tenant_id, project_id, workflow_id, call_uid)
                     DO UPDATE SET execution_epoch = EXCLUDED.execution_epoch, state = 'dispatching', updated_at = EXCLUDED.updated_at",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&wf.workflow_id)
                .bind(&call_uid)
                .bind(epoch)
                .bind(&item.id)
                .bind(now_dispatch)
                .execute(&mut **tx)
                .await?;

                sqlx::query(
                    "UPDATE test_run_frozen_items
                     SET state = 'running', current_step = 1, updated_at = $4
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&item.id)
                .bind(now_dispatch)
                .execute(&mut **tx)
                .await?;

                sqlx::query(
                    "UPDATE durable_workflows
                     SET first_step_at = COALESCE(first_step_at, $4),
                         projection_version = projection_version + 1,
                         updated_at = $4
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&wf.workflow_id)
                .bind(now_dispatch)
                .execute(&mut **tx)
                .await?;

                let remaining_secs = wf
                    .deadline_at
                    .map(|d| (d - now_dispatch).num_seconds().clamp(1, 30))
                    .unwrap_or(15) as u64;

                Ok(Phase1Outcome::Dispatch(Box::new(Phase1Dispatch {
                    frozen_item_id: item.id.clone(),
                    call_uid,
                    assertion,
                    remaining: std::time::Duration::from_secs(remaining_secs),
                    preflight_error,
                    cache_hit_id,
                    case_id: item.test_case_id.clone(),
                    case_title: item.title.clone(),
                    platform,
                    case_revision: item.case_revision,
                    frozen_steps: item.frozen_steps.clone(),
                })))
            })
        })
        .await?;

        let (
            frozen_item_id,
            call_uid,
            assertion,
            remaining,
            preflight_error,
            cache_hit_id,
            case_id,
            case_title,
            platform,
            case_revision,
            frozen_steps,
        ) = match phase1 {
            Phase1Outcome::Dispatch(dispatch) => (
                dispatch.frozen_item_id,
                dispatch.call_uid,
                dispatch.assertion,
                dispatch.remaining,
                dispatch.preflight_error,
                dispatch.cache_hit_id,
                dispatch.case_id,
                dispatch.case_title,
                dispatch.platform,
                dispatch.case_revision,
                dispatch.frozen_steps,
            ),
            Phase1Outcome::NotDispatchable(status) => {
                self.publish_snapshot_frame(
                    &claimed.tenant_id,
                    &claimed.project_id,
                    &claimed.run_id,
                )
                .await;
                return Ok(StepDispatchResult::RunNotDispatchable { status });
            }
            Phase1Outcome::Completed => {
                self.publish_snapshot_frame(
                    &claimed.tenant_id,
                    &claimed.project_id,
                    &claimed.run_id,
                )
                .await;
                return Ok(StepDispatchResult::RunCompleted);
            }
            Phase1Outcome::BlockedByUnknown {
                frozen_item_id,
                call_uid,
            } => {
                self.publish_snapshot_frame(
                    &claimed.tenant_id,
                    &claimed.project_id,
                    &claimed.run_id,
                )
                .await;
                return Ok(StepDispatchResult::WaitingReconcile {
                    frozen_item_id,
                    call_uid,
                });
            }
        };

        self.publish_snapshot_frame(&claimed.tenant_id, &claimed.project_id, &claimed.run_id)
            .await;

        // Phase 2: 数据库事务外执行确定性 Playwright 动作并直传私有 MinIO 截图。
        // 分层执行：确定性优先；仅脚本类失败时调用 LLM 自愈一次，且只接受白名单确定性断言。
        let mut execution_path = "deterministic".to_string();
        let mut healed_assertion: Option<String> = None;
        let mut heal_invoked = false;
        let mut heal_attempted = false;
        let first_res: Result<StepExecOutcome, StepExecFault> = if let Some(error) = preflight_error
        {
            Ok(StepExecOutcome {
                outcome: "failed".to_string(),
                verdict_reason: format!("case_preflight_failed: {error}"),
                screenshot_png: None,
                environment_fingerprint: None,
            })
        } else {
            executor
                .execute_step(StepExecInput {
                    run_id: claimed.run_id.clone(),
                    frozen_item_id: frozen_item_id.clone(),
                    call_uid: call_uid.clone(),
                    execution_epoch: claimed.execution_epoch,
                    target_url: target_url.to_string(),
                    assertion: assertion.clone(),
                    timeout: remaining,
                })
                .await
        };
        let exec_res = match first_res {
            Ok(outcome)
                if outcome.outcome == "failed"
                    && crate::modules::test_runs::preflight::classify_verdict_reason(
                        &outcome.verdict_reason,
                    )
                    .as_str()
                        == "script_issue" =>
            {
                let heal_scope = TenantScope::with_project(
                    claimed.tenant_id.clone(),
                    claimed.project_id.clone(),
                );
                let heal_tid = claimed.tenant_id.clone();
                let heal_pid = claimed.project_id.clone();
                let heal_rid = claimed.run_id.clone();
                let prior_heals: i64 = run_in_tenant_tx(&self.pool, &heal_scope, move |tx| {
                    Box::pin(async move {
                        let count: i64 = sqlx::query_scalar(
                            "SELECT count(*)::bigint FROM test_run_item_attempts
                             WHERE tenant_id = $1 AND project_id = $2 AND test_run_id = $3
                               AND execution_path IN ('llm_healed', 'llm_heal_failed')",
                        )
                        .bind(&heal_tid)
                        .bind(&heal_pid)
                        .bind(&heal_rid)
                        .fetch_one(&mut **tx)
                        .await?;
                        Ok(count)
                    })
                })
                .await?;
                if prior_heals >= MAX_LLM_HEALS_PER_RUN {
                    Ok(outcome)
                } else {
                    heal_invoked = true;
                    heal_attempted = true;
                    let heal_request = HealRequest {
                        run_id: claimed.run_id.clone(),
                        case_id: case_id.clone(),
                        case_title: case_title.clone(),
                        platform: platform.clone(),
                        original_assertion: assertion.clone(),
                        verdict_reason: outcome.verdict_reason.clone(),
                        target_url: target_url.to_string(),
                        steps_spec: frozen_steps.clone(),
                    };
                    let suggestion = match tokio::time::timeout(
                        std::time::Duration::from_secs(30),
                        self.web_healer.heal(heal_request),
                    )
                    .await
                    {
                        Ok(Ok(Some(suggestion))) => Some(suggestion),
                        Ok(Ok(None)) | Ok(Err(_)) | Err(_) => None,
                    };
                    let mut final_res = Ok(outcome);
                    if let Some(suggestion) = suggestion {
                        if suggestion.assertion != assertion
                            && crate::modules::test_runs::preflight::validate_assertion(
                                &suggestion.assertion,
                            )
                            .is_ok()
                        {
                            let retry = executor
                                .execute_step(StepExecInput {
                                    run_id: claimed.run_id.clone(),
                                    frozen_item_id: frozen_item_id.clone(),
                                    call_uid: call_uid.clone(),
                                    execution_epoch: claimed.execution_epoch,
                                    target_url: target_url.to_string(),
                                    assertion: suggestion.assertion.clone(),
                                    timeout: remaining,
                                })
                                .await;
                            if let Ok(retry_outcome) = retry {
                                if retry_outcome.outcome == "passed" {
                                    let original_reason = final_res
                                        .as_ref()
                                        .map(|original| original.verdict_reason.clone())
                                        .unwrap_or_default();
                                    execution_path = "llm_healed".to_string();
                                    healed_assertion = Some(suggestion.assertion.clone());
                                    final_res = Ok(StepExecOutcome {
                                        outcome: "passed".to_string(),
                                        verdict_reason: format!(
                                            "healed by llm: {} (original failure: {})",
                                            retry_outcome.verdict_reason, original_reason
                                        ),
                                        screenshot_png: retry_outcome.screenshot_png,
                                        environment_fingerprint: retry_outcome
                                            .environment_fingerprint,
                                    });
                                }
                            }
                        }
                    }
                    final_res
                }
            }
            other => other,
        };

        let uploaded_artifact = if let Ok(ref outcome) = exec_res {
            if let Some(ref png) = outcome.screenshot_png {
                let art_id = format!("art_{}", ulid::Ulid::generate());
                let object_key = format!(
                    "tenants/{}/artifacts/test_runs/{}/executions/{}/steps/001_after_{}.png",
                    claimed.tenant_id, claimed.run_id, frozen_item_id, art_id
                );
                let digest = hex::encode(Sha256::digest(png));
                self.storage
                    .put_object(&object_key, png.clone(), "image/png")
                    .await
                    .map_err(|e| {
                        AppError::ServiceUnavailable(format!("minio upload failed: {e}"))
                    })?;
                Some((art_id, object_key, png.len() as i64, digest))
            } else {
                None
            }
        } else {
            None
        };

        // Phase 3: 带 `lease_owner_pod` + `lease_epoch` 并发围栏的短事务提交
        let now_commit = self.clock.now();
        let tid = claimed.tenant_id.clone();
        let pid = claimed.project_id.clone();
        let rid = claimed.run_id.clone();
        let wid = claimed.worker_id.clone();
        let epoch = claimed.execution_epoch;
        let item_id = frozen_item_id.clone();
        let cuid = call_uid.clone();
        let cache_hit_id_commit = cache_hit_id.clone();
        let execution_path_commit = if heal_attempted && execution_path == "deterministic" {
            "llm_heal_failed".to_string()
        } else {
            execution_path.clone()
        };
        let healed_assertion_commit = healed_assertion.clone();
        let heal_invoked_commit = heal_invoked;
        let heal_case_id = case_id.clone();
        let heal_platform = platform.clone();
        let heal_case_revision = case_revision;
        let heal_frozen_steps = frozen_steps.clone();

        let result = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let Some(wf) = repo::lock_workflow_by_run_id(tx, &tid, &pid, &rid).await? else {
                    return Err(AppError::NotFound);
                };
                // 关键围栏：旧执行代绝不允许提交结果或改写工作流状态（AC-07）
                if wf.lease_owner_pod.as_deref() != Some(wid.as_str()) || wf.lease_epoch != epoch {
                    return Err(AppError::StaleExecutionEpoch);
                }

                match exec_res {
                    Err(StepExecFault::ReceiptUnknown(reason)) => {
                        sqlx::query(
                            "UPDATE workflow_step_journals
                             SET state = 'unknown', outcome_ref = $5, updated_at = $6
                             WHERE tenant_id = $1 AND project_id = $2 AND workflow_id = $3 AND call_uid = $4",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&wf.workflow_id)
                        .bind(&cuid)
                        .bind(&reason)
                        .bind(now_commit)
                        .execute(&mut **tx)
                        .await?;

                        sqlx::query(
                            "UPDATE test_run_frozen_items
                             SET state = 'unknown', updated_at = $4
                             WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&item_id)
                        .bind(now_commit)
                        .execute(&mut **tx)
                        .await?;

                        let _ = repo::recompute_run_summary_metrics(tx, &tid, &pid, &rid).await?;

                        // 若此前处于 pausing，则保留 pause_after_reconcile = true
                        let preserve_pause = wf.pause_after_reconcile || wf.status == "pausing";
                        sqlx::query(
                            "UPDATE durable_workflows
                             SET status = 'waiting_reconcile',
                                 pause_after_reconcile = $4,
                                 projection_version = projection_version + 1,
                                 updated_at = $5
                             WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&wf.workflow_id)
                        .bind(preserve_pause)
                        .bind(now_commit)
                        .execute(&mut **tx)
                        .await?;

                        sqlx::query(
                            "UPDATE test_runs SET status = 'waiting_reconcile'
                             WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&rid)
                        .execute(&mut **tx)
                        .await?;

                        Ok(StepDispatchResult::WaitingReconcile {
                            frozen_item_id: item_id,
                            call_uid: cuid,
                        })
                    }
                    Err(StepExecFault::NotExecuted(reason)) => {
                        sqlx::query(
                            "UPDATE workflow_step_journals
                             SET state = 'not_executed', outcome_ref = $5, updated_at = $6
                             WHERE tenant_id = $1 AND project_id = $2 AND workflow_id = $3 AND call_uid = $4",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&wf.workflow_id)
                        .bind(&cuid)
                        .bind(&reason)
                        .bind(now_commit)
                        .execute(&mut **tx)
                        .await?;

                        sqlx::query(
                            "UPDATE test_run_frozen_items
                             SET state = 'pending', current_step = 0, updated_at = $4
                             WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&item_id)
                        .bind(now_commit)
                        .execute(&mut **tx)
                        .await?;

                        Ok(StepDispatchResult::NotExecuted {
                            frozen_item_id: item_id,
                            call_uid: cuid,
                        })
                    }
                    Ok(outcome) => {
                        sqlx::query(
                            "UPDATE workflow_step_journals
                             SET state = 'confirmed', outcome_ref = $5, updated_at = $6
                             WHERE tenant_id = $1 AND project_id = $2 AND workflow_id = $3 AND call_uid = $4",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&wf.workflow_id)
                        .bind(&cuid)
                        .bind(&outcome.verdict_reason)
                        .bind(now_commit)
                        .execute(&mut **tx)
                        .await?;

                        let art_id_opt = if let Some((art_id, obj_key, size_bytes, sha256)) =
                            uploaded_artifact
                        {
                            repo::insert_run_artifact(
                                tx,
                                NewRunArtifact {
                                    artifact_id: &art_id,
                                    tenant_id: &tid,
                                    project_id: &pid,
                                    run_id: &rid,
                                    object_key: &obj_key,
                                    content_type: "image/png",
                                    size_bytes,
                                    sha256: &sha256,
                                },
                            )
                            .await?;
                            Some(art_id)
                        } else {
                            None
                        };

                        let attempt_no: i32 = sqlx::query_scalar(
                            "SELECT attempt_count + 1
                             FROM test_run_frozen_items
                             WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&item_id)
                        .fetch_one(&mut **tx)
                        .await?;

                        sqlx::query(
                            "INSERT INTO test_run_item_attempts
                                (id, tenant_id, project_id, test_run_id, frozen_item_id, attempt_no,
                                 call_uid, outcome, verdict_reason, execution_path,
                                 environment_fingerprint, artifact_id, created_at)
                             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
                        )
                        .bind(format!("att_{}", ulid::Ulid::generate()))
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&rid)
                        .bind(&item_id)
                        .bind(attempt_no)
                        .bind(&cuid)
                        .bind(&outcome.outcome)
                        .bind(&outcome.verdict_reason)
                        .bind(&execution_path_commit)
                        .bind(&outcome.environment_fingerprint)
                        .bind(&art_id_opt)
                        .bind(now_commit)
                        .execute(&mut **tx)
                        .await?;

                        sqlx::query(
                            "UPDATE test_run_frozen_items
                             SET state = $4,
                                 first_outcome = COALESCE(first_outcome, $4),
                                 latest_outcome = $4,
                                 attempt_count = attempt_count + 1,
                                 updated_at = $5
                             WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&item_id)
                        .bind(&outcome.outcome)
                        .bind(now_commit)
                        .execute(&mut **tx)
                        .await?;

                        if let Some(healed) = healed_assertion_commit.as_deref() {
                            let steps_cache = json!({
                                "assertion": healed,
                                "steps_spec": &heal_frozen_steps,
                                "case_revision": heal_case_revision,
                                "platform": &heal_platform,
                            });
                            sqlx::query(
                                "INSERT INTO test_action_caches
                                    (id, tenant_id, test_case_id, platform, cache_version,
                                     steps_cache, hit_count, heal_count, status, updated_at)
                                 VALUES ($1, $2, $3, $4, $5, $6, 0, 1, 'valid', $7)
                                 ON CONFLICT (test_case_id, platform, cache_version)
                                 DO UPDATE SET steps_cache = EXCLUDED.steps_cache,
                                               status = 'valid',
                                               heal_count = test_action_caches.heal_count + 1,
                                               updated_at = EXCLUDED.updated_at",
                            )
                            .bind(format!("tac_{}", ulid::Ulid::generate()))
                            .bind(&tid)
                            .bind(&heal_case_id)
                            .bind(&heal_platform)
                            .bind(heal_case_revision)
                            .bind(&steps_cache)
                            .bind(now_commit)
                            .execute(&mut **tx)
                            .await?;
                        } else if let Some(cache_id) = cache_hit_id_commit.as_deref() {
                            if outcome.outcome == "passed" {
                                sqlx::query(
                                    "UPDATE test_action_caches
                                     SET hit_count = hit_count + 1, updated_at = $3
                                     WHERE tenant_id = $1 AND id = $2",
                                )
                                .bind(&tid)
                                .bind(cache_id)
                                .bind(now_commit)
                                .execute(&mut **tx)
                                .await?;
                            } else if crate::modules::test_runs::preflight::classify_verdict_reason(
                                &outcome.verdict_reason,
                            )
                            .as_str()
                                == "script_issue"
                            {
                                sqlx::query(
                                    "UPDATE test_action_caches
                                     SET status = 'invalid', heal_count = heal_count + 1,
                                         updated_at = $3
                                     WHERE tenant_id = $1 AND id = $2",
                                )
                                .bind(&tid)
                                .bind(cache_id)
                                .bind(now_commit)
                                .execute(&mut **tx)
                                .await?;
                            }
                        }

                        if heal_invoked_commit {
                            sqlx::query(
                                "INSERT INTO usage_ledger
                                    (id, tenant_id, project_id, resource_kind, quantity,
                                     unit_cost_usd, ref_run_id, recorded_at)
                                 VALUES ($1, $2, $3, 'llm.web_heal', 1, 0, $4, $5)",
                            )
                            .bind(format!("usg_{}", ulid::Ulid::generate()))
                            .bind(&tid)
                            .bind(&pid)
                            .bind(&rid)
                            .bind(now_commit)
                            .execute(&mut **tx)
                            .await?;
                        }

                        let _ = repo::recompute_run_summary_metrics(tx, &tid, &pid, &rid).await?;

                        let items = repo::list_frozen_items(tx, &tid, &pid, &rid).await?;
                        let all_concluded = !items.is_empty()
                            && items.iter().all(|i| i.state == "passed" || i.state == "failed");

                        let next_status = if wf.status == "pausing" {
                            RunStatus::PausedManual
                        } else if wf.status == "stopping" {
                            RunStatus::Stopping
                        } else if all_concluded {
                            RunStatus::Completed
                        } else {
                            RunStatus::Running
                        };

                        let finished_at = if next_status == RunStatus::Completed {
                            Some(now_commit)
                        } else {
                            None
                        };

                        sqlx::query(
                            "UPDATE durable_workflows
                             SET status = $4,
                                 pause_after_reconcile = CASE WHEN $4 = 'paused_manual' THEN FALSE ELSE pause_after_reconcile END,
                                 finished_at = COALESCE($5, finished_at),
                                 lease_owner_pod = CASE WHEN $4 IN ('completed', 'paused_manual') THEN NULL ELSE lease_owner_pod END,
                                 lease_expires_at = CASE WHEN $4 IN ('completed', 'paused_manual') THEN NULL ELSE lease_expires_at END,
                                 projection_version = projection_version + 1,
                                 updated_at = $6
                             WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&wf.workflow_id)
                        .bind(next_status.as_str())
                        .bind(finished_at)
                        .bind(now_commit)
                        .execute(&mut **tx)
                        .await?;

                        sqlx::query(
                            "UPDATE test_runs
                             SET status = $4, finished_at = COALESCE($5, finished_at)
                             WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&rid)
                        .bind(next_status.as_str())
                        .bind(finished_at)
                        .execute(&mut **tx)
                        .await?;

                        if next_status == RunStatus::Completed
                            || next_status == RunStatus::PausedManual
                        {
                            repo::release_workflow_resources(
                                tx,
                                &tid,
                                &pid,
                                &wf.workflow_id,
                                now_commit,
                            )
                            .await?;
                        }

                        Ok(StepDispatchResult::StepCompleted {
                            frozen_item_id: item_id,
                            call_uid: cuid,
                            outcome: outcome.outcome,
                            artifact_id: art_id_opt,
                            run_status: next_status,
                        })
                    }
                }
            })
        })
        .await?;

        if let StepDispatchResult::StepCompleted {
            frozen_item_id,
            outcome,
            ..
        } = &result
        {
            if outcome == "failed" {
                if let Err(err) = self
                    .maybe_auto_propose_case_fix(
                        &claimed.tenant_id,
                        &claimed.project_id,
                        frozen_item_id,
                    )
                    .await
                {
                    tracing::warn!(
                        run_id = %claimed.run_id,
                        frozen_item_id = %frozen_item_id,
                        error = %err,
                        "failed to auto-generate case fix proposal for script issue"
                    );
                }
            }
        }

        self.publish_snapshot_frame(&claimed.tenant_id, &claimed.project_id, &claimed.run_id)
            .await;
        Ok(result)
    }

    /// 失败归因：仅当最新失败归因为 `script_issue` 时，自动为运行负责人生成用例修改提案。
    async fn maybe_auto_propose_case_fix(
        &self,
        tenant_id: &str,
        project_id: &str,
        frozen_item_id: &str,
    ) -> Result<(), AppError> {
        let Some(requirements) = self.requirements.as_ref() else {
            return Ok(());
        };
        let scope = TenantScope::with_project(tenant_id.to_string(), project_id.to_string());
        let tid = tenant_id.to_string();
        let pid = project_id.to_string();
        let fid = frozen_item_id.to_string();
        let info: Option<(String, i32, Option<String>, Option<String>)> =
            run_in_tenant_tx(&self.pool, &scope, move |tx| {
                Box::pin(async move {
                    let row: Option<(String, i32, Option<String>, Option<String>)> =
                        sqlx::query_as(
                            "SELECT fi.test_case_id, fi.case_revision, r.owner_user_id,
                                    att.verdict_reason
                             FROM test_run_frozen_items fi
                             JOIN test_runs r
                               ON r.tenant_id = fi.tenant_id
                              AND r.project_id = fi.project_id
                              AND r.id = fi.test_run_id
                             LEFT JOIN LATERAL (
                                 SELECT verdict_reason
                                 FROM test_run_item_attempts a
                                 WHERE a.tenant_id = fi.tenant_id
                                   AND a.project_id = fi.project_id
                                   AND a.frozen_item_id = fi.id
                                 ORDER BY a.attempt_no DESC, a.created_at DESC
                                 LIMIT 1
                             ) att ON TRUE
                             WHERE fi.tenant_id = $1 AND fi.project_id = $2 AND fi.id = $3",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&fid)
                        .fetch_optional(&mut **tx)
                        .await?;
                    Ok(row)
                })
            })
            .await?;

        let Some((case_id, case_revision, Some(owner_user_id), Some(verdict_reason))) = info else {
            return Ok(());
        };
        if crate::modules::test_runs::preflight::classify_verdict_reason(&verdict_reason).as_str()
            != "script_issue"
        {
            return Ok(());
        }
        requirements
            .create_failure_fix_proposal(
                tenant_id,
                project_id,
                &owner_user_id,
                &case_id,
                case_revision,
                &verdict_reason,
            )
            .await?;
        Ok(())
    }

    /// 确认已隔离资源完成清理并解除隔离（后台对账使用）。
    pub async fn confirm_quarantined_resource_released(
        &self,
        tenant_id: &str,
        project_id: &str,
        resource_key: &str,
        workflow_id: &str,
    ) -> Result<bool, AppError> {
        let now = self.clock.now();
        let scope = TenantScope::with_project(tenant_id.to_string(), project_id.to_string());
        let tid = tenant_id.to_string();
        let pid = project_id.to_string();
        let rk = resource_key.to_string();
        let wf = workflow_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                repo::confirm_quarantined_resource_released(tx, &tid, &pid, &rk, &wf, now).await
            })
        })
        .await
    }

    /// 确认 `stopping` 状态的资源释放并进入最终终态（在 5 分钟收尾窗口内完成）。
    pub async fn finalize_stopping_cleanup(
        &self,
        tenant_id: &str,
        project_id: &str,
        run_id: &str,
    ) -> Result<RunStatus, AppError> {
        let now = self.clock.now();
        let scope = TenantScope::with_project(tenant_id.to_string(), project_id.to_string());
        let tid = tenant_id.to_string();
        let pid = project_id.to_string();
        let rid = run_id.to_string();

        let terminal = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let Some(wf) = repo::lock_workflow_by_run_id(tx, &tid, &pid, &rid).await? else {
                    return Err(AppError::NotFound);
                };
                if wf.status != "stopping" {
                    return Err(AppError::RunStateConflict(format!(
                        "run is not in stopping state (current={})",
                        wf.status
                    )));
                }
                let reason = wf
                    .stop_reason
                    .as_deref()
                    .and_then(StopReason::parse)
                    .unwrap_or(StopReason::CancelRequested);
                let terminal = reason.terminal_status();

                repo::release_workflow_resources(tx, &tid, &pid, &wf.workflow_id, now).await?;
                repo::mark_pending_items_not_executed(tx, &tid, &pid, &rid, now).await?;

                sqlx::query(
                    "UPDATE durable_workflows
                     SET status = $4, finished_at = $5, cleanup_pending = FALSE,
                         lease_owner_pod = NULL, lease_expires_at = NULL,
                         projection_version = projection_version + 1, updated_at = $5
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&wf.workflow_id)
                .bind(terminal.as_str())
                .bind(now)
                .execute(&mut **tx)
                .await?;

                sqlx::query(
                    "UPDATE test_runs
                     SET status = $4, finished_at = $5
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&rid)
                .bind(terminal.as_str())
                .bind(now)
                .execute(&mut **tx)
                .await?;

                Ok(terminal)
            })
        })
        .await?;

        self.publish_snapshot_frame(tenant_id, project_id, run_id)
            .await;
        Ok(terminal)
    }

    async fn publish_snapshot_frame(&self, tenant_id: &str, project_id: &str, run_id: &str) {
        let scope = TenantScope::with_project(tenant_id.to_string(), project_id.to_string());
        let tid = tenant_id.to_string();
        let pid = project_id.to_string();
        let rid = run_id.to_string();

        let fetched = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let Some(row) = repo::find_run_projection_internal(tx, &tid, &pid, &rid).await?
                else {
                    return Ok(None);
                };
                let steps = repo::list_active_steps(tx, &tid, &pid, &rid).await?;
                let rev: i64 =
                    sqlx::query_scalar("SELECT authz_revision FROM tenants WHERE id = $1")
                        .bind(&tid)
                        .fetch_one(&mut **tx)
                        .await?;
                Ok(Some((row, steps, rev)))
            })
        })
        .await;

        if let Ok(Some((row, active_steps, authz_rev))) = fetched {
            let cursor = format_stream_cursor(row.projection_version, authz_rev);
            let summary = shared_protocol::RunSummaryDto {
                test_run_id: row.test_run_id.clone(),
                name: row.name,
                status: row.status,
                visibility_scope: row.visibility_scope,
                deadline_at: row.deadline_at,
                projection_version: row.projection_version.max(1),
                observed_at: row.updated_at,
                reason_code: row.stop_reason,
                cleanup_pending: row.cleanup_pending,
                counts: crate::modules::test_runs::domain::extract_counts(&row.summary_metrics),
                allowed_actions: Vec::new(),
            };
            self.events
                .publish_run_progress(RunStreamFrame {
                    tenant_id: tenant_id.to_string(),
                    project_id: project_id.to_string(),
                    run_id: run_id.to_string(),
                    cursor,
                    payload: ProgressEventDto {
                        run: summary,
                        active_steps,
                    },
                })
                .await;
        }
    }

    pub async fn list_reviewed_cases(
        &self,
        actor: &ActorContext,
        project_id: &str,
    ) -> Result<Vec<repo::ReviewedCaseListItemDto>, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRead)?;
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move { repo::list_reviewed_cases_in_project(tx, &tid, &pid).await })
        })
        .await
    }

    /// 列出可见测试运行：先校验项目成员资格与 `test.read`，验证绑定授权版本的游标，再在 SQL 层过滤。
    pub async fn list_runs(
        &self,
        actor: &ActorContext,
        project_id: &str,
        raw_cursor: Option<&str>,
        limit: i64,
    ) -> Result<RunListDto, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRead)?;

        let after = if let Some(c) = raw_cursor {
            let decoded = BoundListCursor::decode_and_verify(
                c,
                &self.config.cursor_hmac_secret,
                actor.actor_kind(),
                actor.actor_id(),
                &authz.tenant_id,
                &authz.project_id,
                authz.authz_revision,
            )?;
            let ts = DateTime::<Utc>::from_timestamp_micros(decoded.created_at_micros)
                .ok_or(AppError::CursorStale)?;
            Some((ts, decoded.last_id))
        } else {
            None
        };

        let page_size = limit.clamp(1, 100);
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let actor_clone = actor.clone();

        let rows = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                repo::list_visible_runs(tx, &tid, &pid, &actor_clone, after, page_size + 1).await
            })
        })
        .await?;

        let has_more = rows.len() as i64 > page_size;
        let page_rows = if has_more {
            &rows[..page_size as usize]
        } else {
            &rows[..]
        };

        let next_cursor = if has_more {
            if let Some(last) = page_rows.last() {
                let bound = BoundListCursor {
                    actor_kind: actor.actor_kind().to_string(),
                    actor_id: actor.actor_id().to_string(),
                    tenant_id: authz.tenant_id.clone(),
                    project_id: authz.project_id.clone(),
                    authz_revision: authz.authz_revision,
                    created_at_micros: last.created_at.timestamp_micros(),
                    last_id: last.test_run_id.clone(),
                };
                Some(bound.encode(&self.config.cursor_hmac_secret)?)
            } else {
                None
            }
        } else {
            None
        };

        let items = page_rows
            .iter()
            .map(|r| r.to_summary_dto(&authz, actor))
            .collect();

        Ok(RunListDto { items, next_cursor })
    }

    /// 读取单个运行的实时快照（`GET /test/runs/{run_id}/live-matrix`）。
    /// Redis 重建后调用此接口会从 PostgreSQL 权威状态重建快照并补充流锚点。
    pub async fn get_live_matrix(
        &self,
        actor: &ActorContext,
        project_id: &str,
        run_id: &str,
    ) -> Result<(String, LiveMatrixDto), AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let rid = run_id.to_string();
        let actor_clone = actor.clone();

        let (row, active_steps) = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let Some(row) = repo::find_visible_run(tx, &tid, &pid, &rid, &actor_clone).await?
                else {
                    return Err(AppError::NotFound);
                };
                let steps = repo::list_active_steps(tx, &tid, &pid, &rid).await?;
                Ok((row, steps))
            })
        })
        .await?;

        authz.require_action(PermissionKey::TestRead)?;
        let etag = row.control_etag();
        let stream_cursor = format_stream_cursor(row.projection_version, authz.authz_revision);
        let run = row.to_summary_dto(&authz, actor);

        // 在事务外为 Redis Stream 写入快照锚点，保证清空 Redis 后按新游标续订可连续
        self.events
            .ensure_stream_anchor(
                &authz.tenant_id,
                run_id,
                &stream_cursor,
                &ProgressEventDto {
                    run: run.clone(),
                    active_steps: active_steps.clone(),
                },
            )
            .await;

        Ok((
            etag,
            LiveMatrixDto {
                run,
                stream_cursor,
                active_steps,
            },
        ))
    }

    /// 读取运行报告摘要及受控证据列表（`GET /test/runs/{run_id}/report`）。
    /// 执行可观测指标：缓存命中/自愈计数、按执行路径统计的尝试次数、LLM 调用用量。
    pub async fn get_execution_metrics(
        &self,
        actor: &ActorContext,
        project_id: &str,
    ) -> Result<ExecutionMetricsDto, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRead)?;
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let (total_rows, valid_rows, total_hits, total_heals): (i64, i64, i64, i64) =
                    sqlx::query_as(
                        "SELECT count(*)::bigint,
                                count(*) FILTER (WHERE c.status = 'valid')::bigint,
                                COALESCE(SUM(c.hit_count), 0)::bigint,
                                COALESCE(SUM(c.heal_count), 0)::bigint
                         FROM test_action_caches c
                         WHERE c.tenant_id = $1
                           AND c.test_case_id IN (
                               SELECT id FROM test_cases
                               WHERE tenant_id = $1 AND project_id = $2
                           )",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .fetch_one(&mut **tx)
                    .await?;
                let attempts: Vec<(String, i64)> = sqlx::query_as(
                    "SELECT a.execution_path, count(*)::bigint
                     FROM test_run_item_attempts a
                     WHERE a.tenant_id = $1 AND a.project_id = $2
                     GROUP BY a.execution_path
                     ORDER BY a.execution_path",
                )
                .bind(&tid)
                .bind(&pid)
                .fetch_all(&mut **tx)
                .await?;
                let usage: Vec<(String, f64, f64)> = sqlx::query_as(
                    "SELECT resource_kind,
                            COALESCE(SUM(quantity), 0)::float8,
                            COALESCE(SUM(quantity * unit_cost_usd), 0)::float8
                     FROM usage_ledger
                     WHERE tenant_id = $1 AND project_id = $2
                       AND resource_kind LIKE 'llm.%'
                     GROUP BY resource_kind
                     ORDER BY resource_kind",
                )
                .bind(&tid)
                .bind(&pid)
                .fetch_all(&mut **tx)
                .await?;
                Ok(ExecutionMetricsDto {
                    cache: CacheMetricsDto {
                        total_rows,
                        valid_rows,
                        total_hits,
                        total_heals,
                    },
                    attempts_by_path: attempts
                        .into_iter()
                        .map(|(execution_path, attempts)| ExecutionPathCountDto {
                            execution_path,
                            attempts,
                        })
                        .collect(),
                    llm_usage: usage
                        .into_iter()
                        .map(|(resource_kind, calls, cost_usd)| LlmUsageMetricDto {
                            resource_kind,
                            calls,
                            cost_usd,
                        })
                        .collect(),
                })
            })
        })
        .await
    }

    pub async fn get_report(
        &self,
        actor: &ActorContext,
        project_id: &str,
        run_id: &str,
    ) -> Result<RunReportDto, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let rid = run_id.to_string();
        let actor_clone = actor.clone();
        let can_read_evidence = authz.has_action(PermissionKey::TestEvidenceRead);

        let (row, evidence, items): (_, Vec<EvidenceItemDto>, _) =
            run_in_tenant_tx(&self.pool, &scope, move |tx| {
                Box::pin(async move {
                    let Some(row) =
                        repo::find_visible_run(tx, &tid, &pid, &rid, &actor_clone).await?
                    else {
                        return Err(AppError::NotFound);
                    };
                    let ev = if can_read_evidence {
                        repo::list_run_artifacts(tx, &tid, &pid, &rid).await?
                    } else {
                        Vec::new()
                    };
                    let item_reports = repo::list_frozen_item_reports(tx, &tid, &pid, &rid).await?;
                    Ok((row, ev, item_reports))
                })
            })
            .await?;

        authz.require_action(PermissionKey::TestRead)?;
        let run = row.to_summary_dto(&authz, actor);
        Ok(RunReportDto {
            run,
            evidence,
            items,
        })
    }

    /// 授权下载证据内容（`GET /artifacts/{artifact_id}/content`）。
    pub async fn download_artifact(
        &self,
        actor: &ActorContext,
        project_id: &str,
        artifact_id: &str,
        range: Option<ByteRange>,
    ) -> Result<ObjectBytes, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let aid = artifact_id.to_string();

        let artifact = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move { repo::find_artifact_with_parent_run(tx, &tid, &pid, &aid).await })
        })
        .await?
        .ok_or(AppError::NotFound)?;

        match authz.check_run_action(
            actor,
            artifact.run_visibility,
            artifact.run_owner_user_id.as_deref(),
            PermissionKey::TestRead,
        ) {
            Ok(()) => {}
            Err(ResourceAccessError::NotDiscoverable) => return Err(AppError::NotFound),
            Err(ResourceAccessError::Forbidden) => {
                return Err(AppError::Forbidden(
                    "missing required permission 'test.read'".to_string(),
                ));
            }
        }

        authz.require_action(PermissionKey::TestEvidenceRead)?;
        authz.require_action(PermissionKey::TestEvidenceDownload)?;

        let mut obj = self
            .storage
            .get_object(
                &artifact.object_key,
                Some(artifact.size_bytes as u64),
                range,
            )
            .await?;
        obj.content_type = artifact.content_type;
        Ok(obj)
    }

    /// 准备实时进度 SSE 订阅（校验权限 + Redis Stream 连续性 / 断档触发 `resync_required`）。
    pub async fn prepare_progress_stream(
        &self,
        actor: &ActorContext,
        project_id: &str,
        run_id: &str,
        effective_cursor: Option<&str>,
    ) -> Result<AuthorizedStreamContext, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let rid = run_id.to_string();
        let actor_clone = actor.clone();

        let (row, active_steps) = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let Some(row) = repo::find_visible_run(tx, &tid, &pid, &rid, &actor_clone).await?
                else {
                    return Err(AppError::NotFound);
                };
                let steps = repo::list_active_steps(tx, &tid, &pid, &rid).await?;
                Ok((row, steps))
            })
        })
        .await?;

        authz.require_action(PermissionKey::TestRead)?;

        let mut initial_resync = None;
        let mut replay_events = Vec::new();
        let mut initial_projection_version = 0i64;

        if let Some(raw_c) = effective_cursor {
            match parse_stream_cursor(raw_c) {
                Some((pv, ar)) if ar == authz.authz_revision => {
                    initial_projection_version = pv;
                    match self
                        .events
                        .replay_stream_after(
                            &authz.tenant_id,
                            run_id,
                            raw_c,
                            pv,
                            row.projection_version,
                        )
                        .await
                    {
                        StreamReplayResult::Replay(frames) => {
                            replay_events = frames;
                        }
                        StreamReplayResult::Resync(reason) => {
                            initial_resync = Some(ResyncEventDto { reason });
                        }
                    }
                }
                _ => {
                    initial_resync = Some(ResyncEventDto {
                        reason: ResyncReason::CursorExpired,
                    });
                }
            }
        } else {
            let cursor = format_stream_cursor(row.projection_version, authz.authz_revision);
            let event = ProgressEventDto {
                run: row.to_summary_dto(&authz, actor),
                active_steps,
            };
            self.events
                .ensure_stream_anchor(&authz.tenant_id, run_id, &cursor, &event)
                .await;
            replay_events.push((cursor, event));
        }

        Ok(AuthorizedStreamContext {
            tenant_id: authz.tenant_id,
            project_id: authz.project_id,
            run_id: run_id.to_string(),
            actor: actor.clone(),
            initial_authz_revision: authz.authz_revision,
            initial_projection_version,
            replay_events,
            initial_resync,
        })
    }

    pub async fn recheck_stream_authorization(
        &self,
        actor: &ActorContext,
        project_id: &str,
        run_id: &str,
    ) -> bool {
        let Ok(authz) = self.authz.authorize_project(actor, project_id).await else {
            return false;
        };
        if !authz.has_action(PermissionKey::TestRead) {
            return false;
        }
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let rid = run_id.to_string();
        let actor_clone = actor.clone();

        matches!(
            run_in_tenant_tx(&self.pool, &scope, move |tx| {
                Box::pin(
                    async move { repo::find_visible_run(tx, &tid, &pid, &rid, &actor_clone).await },
                )
            })
            .await,
            Ok(Some(_))
        )
    }
}

fn validate_idem_key(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(AppError::InvalidRunInput(
            "Idempotency-Key header is required (1..=128 chars)".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

fn require_matching_control_version(
    if_match: Option<&str>,
    actual_control_version: i64,
) -> Result<i64, AppError> {
    let raw = if_match
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::PreconditionRequired("If-Match header is required".to_string()))?;
    let parsed = parse_control_etag(raw).ok_or(AppError::PreconditionFailed)?;
    if parsed != actual_control_version {
        return Err(AppError::PreconditionFailed);
    }
    Ok(parsed)
}

fn check_discover_and_action(
    authz: &crate::modules::authz::domain::EffectiveProjectAuthz,
    actor: &ActorContext,
    visibility: VisibilityScope,
    owner_user_id: Option<&str>,
    action: PermissionKey,
) -> Result<(), AppError> {
    match authz.check_run_action(actor, visibility, owner_user_id, action) {
        Ok(()) => Ok(()),
        Err(ResourceAccessError::NotDiscoverable) => Err(AppError::NotFound),
        Err(ResourceAccessError::Forbidden) => Err(AppError::Forbidden(format!(
            "missing required permission '{}'",
            action.as_str()
        ))),
    }
}

fn parse_status(raw: &str) -> RunStatus {
    RunStatus::parse(raw).unwrap_or(RunStatus::Queued)
}
