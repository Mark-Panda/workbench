use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use shared_protocol::ViewportControlAction;
use sqlx::PgPool;
use tokio::sync::{watch, RwLock};
use tracing::{info, warn};

use crate::config::AppConfig;
use crate::error::AppError;
use crate::infra::clock::Clock;
use crate::infra::crypto::SecretCipher;
use crate::infra::db::{run_in_tenant_tx, TenantScope};
use crate::infra::storage::ObjectStorage;
use crate::modules::agent_ops::compaction::build_adk_llm_for_provider;
use crate::modules::agent_ops::multi_agent::{
    run_device_failure_parallel_diagnosis, ParallelFailureDiagnosisDto,
};
use crate::modules::audit::{append_audit_log, NewAuditEntry};
use crate::modules::authz::domain::PermissionKey;
use crate::modules::authz::service::AuthzService;
use crate::modules::device_agent::adk_runner::run_device_agent_with_adk;
use crate::modules::device_agent::domain::{
    build_step_input_payload, build_step_output_payload,
    render_evidence_markdown, validate_start_request, BatchRunDispatchDto, BatchRunErrorDto,
    BudgetCheck, CreateDeviceTestCaseRequest, CreateTestCredentialRequest, DeviceAgentMode,
    DeviceAgentRunDto, DeviceAgentStepDto, DeviceRunPurpose, DeviceSchedulePlanDto,
    DeviceScheduleSnapshotDto, DeviceTestCaseDto, RunBudgetGuard, StartBatchDeviceAgentRunRequest,
    StartDeviceAgentRunRequest, TestCredentialDto, VlmAgentDecision,
};
use crate::modules::device_agent::planner::{DeviceAgentPlanner, PlannerContext};
use crate::modules::device_agent::scheduler::{
    cooldown_state, plan_assignments, ScheduleCase, ScheduleDevice, SchedulePreviewRequest,
    DEFAULT_PRIORITY,
};
use crate::modules::edge::leases::DeviceLeaseService;
use crate::modules::feishu_bot::service::PersonalFeishuBotService;
use crate::modules::identity::domain::{sha256_hex, ActorContext, UserActor};
use crate::modules::memories::service::MemoryService;
use crate::modules::models::domain::RouteEntry;
use crate::modules::tunnel::{
    InternalEdgeControlReceiptDto, InternalEdgeObservationDto, InternalSkydiveFrameDto,
};

#[derive(Debug, Deserialize)]
struct ApiEnvelope<T> {
    data: T,
}

#[derive(Debug, Deserialize)]
struct StreamStartData {
    stream_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct BoundAgentProfile {
    pub(super) agent_id: Option<String>,
    pub(super) agent_name: Option<String>,
    pub(super) system_prompt: Option<String>,
    pub(super) skills_context: Option<String>,
    pub(super) long_term_memory_context: Option<String>,
    pub(super) temperature: Option<f32>,
    pub(super) model_mode: Option<String>,
    pub(super) primary_model_id: Option<String>,
    pub(super) max_steps: Option<i32>,
    pub(super) timeout_seconds: Option<i32>,
    pub(super) test_case_id: Option<String>,
    pub(super) test_case_title: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct DeviceExecutionSpec {
    request: StartDeviceAgentRunRequest,
    profile: BoundAgentProfile,
    route: Option<String>,
}

#[derive(sqlx::FromRow)]
struct QueuedDeviceRun {
    id: String,
    owner_user_id: String,
    display_name: String,
    email: String,
    online_edge_id: Option<String>,
    execution_spec: sqlx::types::Json<DeviceExecutionSpec>,
}

#[derive(sqlx::FromRow, Serialize)]
struct FrozenDeviceCase {
    id: String,
    title: String,
    platform: String,
    preconditions: Option<String>,
    steps_spec: Value,
    prd_id: Option<String>,
    prd_version: Option<i32>,
    source_revision: Option<String>,
    revision: i32,
    review_status: String,
    acceptance_id: Option<String>,
}

#[derive(Debug, Clone)]
struct ResolvedDeviceLlmTarget {
    provider_type: Option<String>,
    base_url: String,
    api_key: Option<String>,
    upstream_model: String,
    display_label: String,
    config_pin: Option<(String, i64, i64)>,
}

impl ResolvedDeviceLlmTarget {
    fn route_pin(&self) -> String {
        sha256_hex(
            &serde_json::to_string(&(&self.provider_type, &self.base_url, &self.upstream_model, &self.config_pin))
                .expect("model route can be serialized"),
        )
    }
}

#[derive(Debug, Clone)]
struct ArchivedDossierMeta {
    total_steps: usize,
    passed_steps: usize,
    failed_steps: usize,
    total_duration_ms: i64,
    json_sha256: Option<String>,
    device_label: String,
    executor_label: String,
}

#[derive(Clone)]
pub struct DeviceAgentService {
    pool: PgPool,
    config: AppConfig,
    authz: AuthzService,
    storage: ObjectStorage,
    leases: DeviceLeaseService,
    clock: Arc<dyn Clock>,
    planner: Arc<dyn DeviceAgentPlanner>,
    memories: Option<MemoryService>,
    feishu_bot: Option<PersonalFeishuBotService>,
    cipher: SecretCipher,
    http: reqwest::Client,
    active_cancels: Arc<RwLock<HashMap<String, watch::Sender<bool>>>>,
}

impl DeviceAgentService {
    pub(super) fn script_sandbox_tool(
        &self,
        tenant_id: &str,
        project_id: &str,
        owner_user_id: &str,
        run_id: &str,
    ) -> Option<crate::modules::agent_ops::script_sandbox::ScriptSandboxTool> {
        use crate::modules::agent_ops::script_sandbox::{RunKind, ScriptSandboxTool};
        ScriptSandboxTool::for_run(
            &self.pool,
            &TenantScope::with_project(tenant_id.to_owned(), project_id.to_owned()),
            run_id,
            owner_user_id,
            RunKind::Device,
            0,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        pool: PgPool,
        config: AppConfig,
        authz: AuthzService,
        storage: ObjectStorage,
        leases: DeviceLeaseService,
        clock: Arc<dyn Clock>,
        planner: Arc<dyn DeviceAgentPlanner>,
    ) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build()
            .expect("device agent internal http client");
        let cipher = SecretCipher::from_master_material(&config.jwt_secret);
        Self {
            pool,
            config,
            authz,
            storage,
            leases,
            clock,
            planner,
            memories: None,
            feishu_bot: None,
            cipher,
            http,
            active_cancels: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn with_memories(mut self, memories: MemoryService) -> Self {
        self.memories = Some(memories);
        self
    }

    pub fn with_feishu_bot(mut self, feishu_bot: PersonalFeishuBotService) -> Self {
        self.feishu_bot = Some(feishu_bot);
        self
    }

    /// 列出当前用户有权使用的项目加密测试账号凭据（永不返回明文密码）。
    pub async fn list_credentials(
        &self,
        actor: &ActorContext,
        project_id: &str,
    ) -> Result<Vec<TestCredentialDto>, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRead)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct Row {
                    id: String,
                    project_id: String,
                    owner_user_id: String,
                    visibility_scope: String,
                    label: String,
                    target_scope: String,
                    username: String,
                    notes: String,
                    updated_at: DateTime<Utc>,
                }
                let rows: Vec<Row> = sqlx::query_as(
                    "SELECT id, project_id, owner_user_id, visibility_scope, label,
                            target_scope, username, notes, updated_at
                     FROM project_test_credentials
                     WHERE tenant_id = $1 AND project_id = $2
                       AND (visibility_scope = 'project' OR owner_user_id = $3)
                     ORDER BY updated_at DESC",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .fetch_all(&mut **tx)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| TestCredentialDto {
                        id: r.id,
                        project_id: r.project_id,
                        owner_user_id: r.owner_user_id,
                        visibility_scope: r.visibility_scope,
                        label: r.label,
                        target_scope: r.target_scope,
                        username: r.username,
                        masked_password: "••••••••".to_string(),
                        notes: r.notes,
                        updated_at: r.updated_at,
                    })
                    .collect())
            })
        })
        .await
    }

    /// 创建项目测试账号凭据（密码经 AES-256-GCM 加密落库，默认仅本人私有）。
    pub async fn create_credential(
        &self,
        actor: &ActorContext,
        project_id: &str,
        req: CreateTestCredentialRequest,
    ) -> Result<TestCredentialDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRun)?;

        let label = req.label.trim().to_string();
        let username = req.username.trim().to_string();
        if label.is_empty() || username.is_empty() || req.password.is_empty() {
            return Err(AppError::BadRequest(
                "账号名称、用户名与密码均不能为空".to_string(),
            ));
        }
        let vis = match req.visibility_scope.trim() {
            "project" => "project".to_string(),
            _ => "private".to_string(),
        };
        let password_encrypted = self.cipher.encrypt(&req.password)?;
        let cred_id = format!("cred_{}", ulid::Ulid::generate());
        let now = self.clock.now();
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let target_scope = req.target_scope.trim().to_string();
        let notes = req.notes.trim().to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "INSERT INTO project_test_credentials
                        (id, tenant_id, project_id, owner_user_id, visibility_scope,
                         label, target_scope, username, password_encrypted, notes, created_at, updated_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $11)",
                )
                .bind(&cred_id)
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .bind(&vis)
                .bind(&label)
                .bind(&target_scope)
                .bind(&username)
                .bind(&password_encrypted)
                .bind(&notes)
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
                        action: "test_credential.created",
                        target_type: "project_test_credential",
                        target_id: &cred_id,
                        detail: json!({
                            "label": label,
                            "visibility_scope": vis
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(TestCredentialDto {
                    id: cred_id,
                    project_id: pid,
                    owner_user_id: uid,
                    visibility_scope: vis,
                    label,
                    target_scope,
                    username,
                    masked_password: "••••••••".to_string(),
                    notes,
                    updated_at: now,
                })
            })
        })
        .await
    }

    pub async fn delete_credential(
        &self,
        actor: &ActorContext,
        project_id: &str,
        cred_id: &str,
    ) -> Result<(), AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRun)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let cid = cred_id.to_string();
        let is_maintainer = matches!(
            authz.project_role.map(|r| r.as_str()),
            Some("owner" | "maintainer")
        );

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let res = sqlx::query(
                    "DELETE FROM project_test_credentials
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3
                       AND (owner_user_id = $4 OR ($5 AND visibility_scope = 'project'))",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&cid)
                .bind(&uid)
                .bind(is_maintainer)
                .execute(&mut **tx)
                .await?;
                if res.rows_affected() == 0 {
                    return Err(AppError::NotFound);
                }
                Ok(())
            })
        })
        .await
    }

    /// 批量跨设备、多用例调度云端 Agent 自动化测试（支持挂载加密测试凭据并在云端安全代填）。
    pub async fn start_batch_runs(
        &self,
        actor: &ActorContext,
        project_id: &str,
        req: StartBatchDeviceAgentRunRequest,
    ) -> Result<BatchRunDispatchDto, AppError> {
        if req.device_ids.is_empty() {
            return Err(AppError::BadRequest(
                "请至少选择一台在线目标设备".to_string(),
            ));
        }
        let case_targets: Vec<Option<String>> = if req.test_case_ids.is_empty() {
            if req.goal.trim().is_empty() {
                return Err(AppError::BadRequest(
                    "请至少选择一条测试用例或填写测试目标".to_string(),
                ));
            }
            vec![None]
        } else {
            req.test_case_ids.iter().cloned().map(Some).collect()
        };

        let mut started = Vec::new();
        let mut errors = Vec::new();
        let mut dispatched = 0usize;

        for device_id in &req.device_ids {
            for case_id in &case_targets {
                if dispatched >= 20 {
                    errors.push(BatchRunErrorDto {
                        device_id: device_id.clone(),
                        test_case_id: case_id.clone(),
                        reason: "单次批量调度上限为 20 个任务".to_string(),
                    });
                    continue;
                }
                dispatched += 1;
                let single = StartDeviceAgentRunRequest {
                    device_id: device_id.clone(),
                    purpose: req.purpose,
                    goal: req.goal.clone(),
                    agent_id: req.agent_id.clone(),
                    test_case_id: case_id.clone(),
                    mode: req.mode,
                    max_steps: req.max_steps,
                    stream_fps: req.stream_fps,
                    dhash_threshold: req.dhash_threshold,
                    hybrid_ui_tree: req.hybrid_ui_tree,
                    credential_ids: req.credential_ids.clone(),
                    prd_document_id: req.prd_document_id.clone(),
                    priority: req.priority,
                };
                match self.start_run(actor, project_id, single).await {
                    Ok(run) => started.push(run),
                    Err(err) => errors.push(BatchRunErrorDto {
                        device_id: device_id.clone(),
                        test_case_id: case_id.clone(),
                        reason: format!("{err}"),
                    }),
                }
            }
        }

        Ok(BatchRunDispatchDto { started, errors })
    }

    /// 设备池排程预览：按优先级、平台亲和、应用版本亲和与温度/电量冷却状态给出建议分配与未分配原因。
    pub async fn preview_schedule(
        &self,
        actor: &ActorContext,
        project_id: &str,
        req: SchedulePreviewRequest,
    ) -> Result<DeviceSchedulePlanDto, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRead)?;
        let now = self.clock.now();
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let caller_uid = actor.as_user().map(|u| u.user_id.clone());
        let required_app_version = req.required_app_version.clone();
        let tid_for_tx = tid.clone();

        let (cases, prepared_devices) = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let case_rows: Vec<(String, String)> = sqlx::query_as(
                    "SELECT id, platform FROM test_cases
                     WHERE tenant_id = $1 AND project_id = $2 AND id = ANY($3)
                       AND (visibility_scope = 'project' OR owner_user_id = $4)",
                )
                .bind(&tid_for_tx)
                .bind(&pid)
                .bind(&req.case_ids)
                .bind(&caller_uid)
                .fetch_all(&mut **tx)
                .await?;
                let cases: Vec<ScheduleCase> = case_rows
                    .into_iter()
                    .map(|(case_id, platform)| {
                        let priority = req
                            .priorities
                            .get(&case_id)
                            .copied()
                            .unwrap_or(DEFAULT_PRIORITY)
                            .min(9);
                        ScheduleCase {
                            case_id,
                            platform,
                            priority,
                        }
                    })
                    .collect();

                #[derive(sqlx::FromRow)]
                struct DRow {
                    id: String,
                    platform: String,
                    app_version: Option<String>,
                    temperature_celsius: Option<f32>,
                    battery_percent: Option<i32>,
                    cooldown_until: Option<DateTime<Utc>>,
                    edge_agent_id: String,
                }
                let drows: Vec<DRow> = sqlx::query_as(
                    "SELECT d.id, d.platform, d.specs->>'app_version' AS app_version,
                            d.temperature_celsius, d.battery_percent, d.cooldown_until,
                            d.edge_agent_id
                     FROM devices d
                     WHERE d.tenant_id = $1 AND d.project_id = $2
                       AND d.registry_state = 'registered'
                       AND (d.visibility_scope IN ('project', 'tenant') OR d.owner_user_id = $3)
                     ORDER BY d.id",
                )
                .bind(&tid_for_tx)
                .bind(&pid)
                .bind(&caller_uid)
                .fetch_all(&mut **tx)
                .await?;
                let lease_busy: Vec<String> = sqlx::query_scalar(
                    "SELECT DISTINCT device_id FROM device_control_leases
                     WHERE tenant_id = $1 AND project_id = $2
                       AND state IN ('active', 'releasing', 'quarantined')",
                )
                .bind(&tid_for_tx)
                .bind(&pid)
                .fetch_all(&mut **tx)
                .await?;
                let run_busy: Vec<String> = sqlx::query_scalar(
                    "SELECT DISTINCT device_id FROM device_agent_runs
                     WHERE tenant_id = $1 AND project_id = $2
                       AND status IN ('queued', 'running')",
                )
                .bind(&tid_for_tx)
                .bind(&pid)
                .fetch_all(&mut **tx)
                .await?;
                let busy: std::collections::HashSet<String> =
                    lease_busy.into_iter().chain(run_busy).collect();
                let prepared: Vec<(ScheduleDevice, String)> = drows
                    .into_iter()
                    .map(|d| {
                        let (cooling, cooldown_until) = cooldown_state(
                            d.temperature_celsius,
                            d.battery_percent,
                            d.cooldown_until,
                            now,
                        );
                        let device_id = d.id.clone();
                        (
                            ScheduleDevice {
                                device_id: d.id,
                                platform: d.platform,
                                app_version: d.app_version,
                                online: true,
                                busy: busy.contains(&device_id),
                                temperature_celsius: d.temperature_celsius,
                                battery_percent: d.battery_percent,
                                cooldown_until: if cooling { cooldown_until } else { None },
                            },
                            d.edge_agent_id,
                        )
                    })
                    .collect();
                Ok((cases, prepared))
            })
        })
        .await?;

        let mut devices = Vec::with_capacity(prepared_devices.len());
        let mut snapshots = Vec::with_capacity(prepared_devices.len());
        for (mut device, edge_agent_id) in prepared_devices {
            let online = self.leases.edge_connected(&tid, &edge_agent_id).await;
            device.online = online;
            snapshots.push(DeviceScheduleSnapshotDto {
                device_id: device.device_id.clone(),
                platform: device.platform.clone(),
                online,
                busy: device.busy,
                temperature_celsius: device.temperature_celsius,
                battery_percent: device.battery_percent,
                cooldown_until: device.cooldown_until,
            });
            devices.push(device);
        }

        let plan = plan_assignments(
            &cases,
            &devices,
            required_app_version.as_deref(),
            now,
        );
        Ok(DeviceSchedulePlanDto {
            assignments: plan.assignments,
            unassigned: plan.unassigned,
            devices: snapshots,
        })
    }

    /// 列出项目下当前用户可见的结构化测试用例（支持云端 Agent 直接驱动执行）。
    pub async fn list_test_cases(
        &self,
        actor: &ActorContext,
        project_id: &str,
    ) -> Result<Vec<DeviceTestCaseDto>, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRead)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct Row {
                    id: String,
                    project_id: String,
                    prd_id: Option<String>,
                    owner_user_id: Option<String>,
                    visibility_scope: String,
                    title: String,
                    platform: String,
                    revision: i32,
                    review_status: String,
                    preconditions: Option<String>,
                    steps_spec: Value,
                    tags: Value,
                    updated_at: DateTime<Utc>,
                }
                let rows: Vec<Row> = sqlx::query_as(
                    "SELECT id, project_id, prd_id, owner_user_id, visibility_scope, title, platform,
                            revision, review_status, preconditions, steps_spec, tags, updated_at
                     FROM test_cases
                     WHERE tenant_id = $1 AND project_id = $2
                       AND (visibility_scope = 'project' OR owner_user_id = $3)
                     ORDER BY updated_at DESC
                     LIMIT 120",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .fetch_all(&mut **tx)
                .await?;

                Ok(rows
                    .into_iter()
                    .map(|r| DeviceTestCaseDto {
                        id: r.id,
                        project_id: r.project_id,
                        prd_id: r.prd_id,
                        owner_user_id: r.owner_user_id,
                        visibility_scope: r.visibility_scope,
                        title: r.title,
                        platform: r.platform,
                        revision: r.revision,
                        review_status: r.review_status,
                        preconditions: r.preconditions,
                        steps_spec: r.steps_spec,
                        tags: serde_json::from_value(r.tags).unwrap_or_default(),
                        updated_at: r.updated_at,
                    })
                    .collect())
            })
        })
        .await
    }

    /// 在云端测试用例库（`public.test_cases`）中创建一条可由云端 Agent 直接驱动真机/PC 的测试用例。
    pub async fn create_test_case(
        &self,
        actor: &ActorContext,
        project_id: &str,
        req: CreateDeviceTestCaseRequest,
    ) -> Result<DeviceTestCaseDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRun)?;

        let title = req.title.trim().to_string();
        if title.is_empty() || title.len() > 200 {
            return Err(AppError::BadRequest(
                "title must be between 1 and 200 bytes".to_string(),
            ));
        }
        let platform = req.platform.trim().to_ascii_lowercase();
        if !matches!(
            platform.as_str(),
            "android" | "ios" | "harmony" | "desktop_macos" | "desktop_windows" | "web"
        ) {
            return Err(AppError::BadRequest(format!(
                "unsupported platform '{platform}'"
            )));
        }
        let vis = match req.visibility_scope.trim() {
            "project" => "project".to_string(),
            _ => "private".to_string(),
        };

        let id = format!("tc_{}", ulid::Ulid::generate());
        let now = self.clock.now();
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let uid = user.user_id.clone();
        let id_ins = id.clone();
        let title_ins = title.clone();
        let plat_ins = platform.clone();
        let vis_ins = vis.clone();
        let pre_ins = req.preconditions.clone();
        let steps_ins = req.steps_spec.clone();
        let tags_json = json!(&req.tags);

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "INSERT INTO test_cases
                        (id, tenant_id, project_id, owner_user_id, visibility_scope,
                         title, platform, preconditions, steps_spec, tags, sync_status,
                         created_at, updated_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'active', $11, $11)",
                )
                .bind(&id_ins)
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .bind(&vis_ins)
                .bind(&title_ins)
                .bind(&plat_ins)
                .bind(&pre_ins)
                .bind(&steps_ins)
                .bind(&tags_json)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                crate::modules::requirements::case_editing::insert_case_revision_tx(
                    tx,
                    crate::modules::requirements::case_editing::NewCaseRevision {
                        tenant_id: &tid,
                        project_id: &pid,
                        case_id: &id_ins,
                        revision: 1,
                        title: &title_ins,
                        acceptance_id: None,
                        module_path: None,
                        platform: &plat_ins,
                        preconditions: pre_ins.as_deref(),
                        steps_spec: &steps_ins,
                        source: "initial",
                        change_reason: None,
                        created_by: Some(uid.as_str()),
                        agent_run_id: None,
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
                        action: "test_case.created",
                        target_type: "test_case",
                        target_id: &id_ins,
                        detail: json!({
                            "title": title_ins,
                            "platform": plat_ins,
                            "visibility_scope": vis_ins
                        }),
                        client_ip: None,
                    },
                )
                .await?;
                Ok(())
            })
        })
        .await?;

        Ok(DeviceTestCaseDto {
            id,
            project_id: authz.project_id,
            prd_id: None,
            owner_user_id: Some(user.user_id.clone()),
            visibility_scope: vis,
            title,
            platform,
            revision: 1,
            review_status: "draft".to_owned(),
            preconditions: req.preconditions,
            steps_spec: req.steps_spec,
            tags: req.tags,
            updated_at: now,
        })
    }

    /// 启动一次云端任务 Agent 驱动真机/PC 测试（支持绑定云端 Agent + 测试用例，以及图片/Skydive 双模式）。
    pub async fn start_run(
        &self,
        actor: &ActorContext,
        project_id: &str,
        mut req: StartDeviceAgentRunRequest,
    ) -> Result<DeviceAgentRunDto, AppError> {
        validate_start_request(&req)?;
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRun)?;
        authz.require_action(PermissionKey::TestRead)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());

        // 0. 若指定云端 Agent 或测试用例，按租户+项目+归属人权限严格解析并加载真实配置
        let mut bound = BoundAgentProfile::default();
        if let Some(ref aid_raw) = req.agent_id {
            let aid = aid_raw.trim().to_string();
            if !aid.is_empty() {
                let tid = authz.tenant_id.clone();
                let pid = authz.project_id.clone();
                let uid = user.user_id.clone();
                let aid_q = aid.clone();
                let (aname, aprompt, atemp, amode, aprimary, askills, max_steps, timeout_seconds): (
                    String,
                    String,
                    f32,
                    String,
                    Option<String>,
                    Option<String>,
                    i32,
                    i32,
                ) = run_in_tenant_tx(&self.pool, &scope, move |tx| {
                    Box::pin(async move {
                        #[derive(sqlx::FromRow)]
                        struct AgtRow {
                            name: String,
                            system_prompt: String,
                            temperature: f32,
                            model_mode: String,
                            primary_model_id: Option<String>,
                            bound_skill_ids: Value,
                            max_steps: i32,
                            timeout_seconds: i32,
                        }
                        let row: Option<AgtRow> = sqlx::query_as(
                            "SELECT name, system_prompt, temperature, model_mode, primary_model_id, bound_skill_ids,
                                    max_steps, timeout_seconds
                             FROM agents
                             WHERE tenant_id = $1 AND id = $2 AND enabled = TRUE
                               AND (project_id IS NULL OR project_id = $3)
                               AND (visibility_scope IN ('project', 'tenant') OR is_builtin = TRUE OR created_by = $4)",
                        )
                        .bind(&tid)
                        .bind(&aid_q)
                        .bind(&pid)
                        .bind(&uid)
                        .fetch_optional(&mut **tx)
                        .await?;
                        let Some(r) = row else {
                            return Err(AppError::NotFound);
                        };
                        let skill_ids: Vec<String> =
                            serde_json::from_value(r.bound_skill_ids).unwrap_or_default();
                        let skills_ctx = if skill_ids.is_empty() {
                            None
                        } else {
                            let srows: Vec<(String, String)> = sqlx::query_as(
                                "SELECT name, content_md FROM skills
                                 WHERE tenant_id = $1 AND enabled = TRUE AND id = ANY($2)
                                   AND (project_id IS NULL OR project_id=$4)
                                   AND (visibility_scope IN ('project', 'tenant') OR owner_user_id = $3)
                                 ORDER BY id",
                            )
                            .bind(&tid)
                            .bind(&skill_ids)
                            .bind(&uid)
                            .bind(&pid)
                            .fetch_all(&mut **tx)
                            .await?;
                            if srows.is_empty() {
                                None
                            } else {
                                Some(
                                    srows
                                        .into_iter()
                                        .map(|(sn, md)| {
                                            let brief: String = md.chars().take(400).collect();
                                            format!("- [{sn}]: {brief}")
                                        })
                                        .collect::<Vec<_>>()
                                        .join("\n"),
                                )
                            }
                        };
                        Ok((
                            r.name,
                            r.system_prompt,
                            r.temperature,
                            r.model_mode,
                            r.primary_model_id,
                            skills_ctx,
                            r.max_steps,
                            r.timeout_seconds,
                        ))
                    })
                })
                .await?;
                bound.agent_id = Some(aid);
                bound.agent_name = Some(aname);
                bound.system_prompt = Some(aprompt);
                bound.temperature = Some(atemp);
                bound.model_mode = Some(amode);
                bound.primary_model_id = aprimary;
                bound.skills_context = askills;
                bound.max_steps = Some(max_steps);
                bound.timeout_seconds = Some(timeout_seconds);
                req.max_steps = req.max_steps.min(max_steps.clamp(1, 30) as u8);
            }
        }

        let mut effective_goal = req.goal.trim().to_string();
        let mut effective_prd_document_id = None;
        let mut case_snapshot = None;
        if let Some(ref tcid_raw) = req.test_case_id {
            let tcid = tcid_raw.trim().to_string();
            if !tcid.is_empty() {
                let tid = authz.tenant_id.clone();
                let pid = authz.project_id.clone();
                let uid = user.user_id.clone();
                let tcid_q = tcid.clone();
                let frozen: FrozenDeviceCase =
                    run_in_tenant_tx(&self.pool, &scope, move |tx| {
                        Box::pin(async move {
                            let row: Option<FrozenDeviceCase> =
                                sqlx::query_as(
                                    "SELECT c.id, c.title, c.platform, c.preconditions, c.steps_spec,
                                            c.prd_id, p.version AS prd_version,
                                            (SELECT f.last_synced_revision FROM feishu_bindings f
                                             WHERE f.tenant_id=p.tenant_id AND f.local_entity_id=p.id
                                               AND f.local_entity_type='prd_document'
                                               AND f.feishu_carrier_type='docx') AS source_revision,
                                            c.revision, c.review_status, c.acceptance_id
                                     FROM test_cases c
                                     LEFT JOIN prd_documents p
                                       ON p.tenant_id=c.tenant_id AND p.project_id=c.project_id AND p.id=c.prd_id
                                       AND (p.visibility_scope='project' OR p.owner_user_id=$4)
                                     WHERE c.tenant_id=$1 AND c.project_id=$2 AND c.id=$3
                                       AND (c.visibility_scope='project' OR c.owner_user_id=$4)
                                       AND (c.prd_id IS NULL OR p.id IS NOT NULL)",
                                )
                                .bind(&tid)
                                .bind(&pid)
                                .bind(&tcid_q)
                                .bind(&uid)
                                .fetch_optional(&mut **tx)
                                .await?;
                            row.ok_or(AppError::NotFound)
                        })
                    })
                    .await?;
                bound.test_case_id = Some(tcid);
                bound.test_case_title = Some(frozen.title.clone());
                effective_prd_document_id = frozen.prd_id.clone();
                if frozen.review_status == "archived"
                    || (req.purpose == DeviceRunPurpose::Acceptance && frozen.review_status != "reviewed")
                {
                    return Err(AppError::BadRequest("正式验收必须使用已评审用例，已归档用例不能执行".into()));
                }
                effective_goal = synthesize_goal_from_test_case(
                    &frozen.title, frozen.preconditions.as_deref(), &frozen.steps_spec,
                );
                case_snapshot = Some(frozen);
            }
        }
        if req.purpose == DeviceRunPurpose::Acceptance && case_snapshot.is_none() {
            return Err(AppError::BadRequest("正式验收必须绑定已评审用例".into()));
        }
        let assertions = case_snapshot
            .as_ref()
            .map(|case| frozen_assertions(&case.steps_spec))
            .unwrap_or_default();
        if req.purpose == DeviceRunPurpose::Acceptance && assertions.is_empty() {
            return Err(AppError::BadRequest("正式验收用例必须包含可逐项核对的预期结果".into()));
        }
        if req.prd_document_id.is_some() && req.prd_document_id != effective_prd_document_id {
            return Err(AppError::BadRequest("需求文档必须与用例所属需求一致".into()));
        }

        // The current device control protocol cannot bind an input to a trusted
        // foreground app/origin and prevent subsequent capture of the secret.
        if !req.credential_ids.is_empty() {
            return Err(AppError::BadRequest("设备控制通道暂不支持校验凭据输入目标及隔离后续画面，无法挂载测试凭据".into()));
        }

        // 读取设备平台、型号、边缘节点名与 edge_ref 路由元数据。
        let now = self.clock.now();
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let uid = user.user_id.clone();
        let has_takeover = authz.has_action(PermissionKey::DeviceTakeover);
        let did = req.device_id.clone();
        #[derive(sqlx::FromRow)]
        struct DeviceMetaRow {
            edge_agent_id: String,
            platform: String,
            display_name: String,
            model: String,
            edge_hostname: Option<String>,
            owner_user_id: Option<String>,
            temperature_celsius: Option<f32>,
            battery_percent: Option<i32>,
            cooldown_until: Option<DateTime<Utc>>,
        }
        let dev_meta: DeviceMetaRow = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let row: Option<DeviceMetaRow> = sqlx::query_as(
                    "SELECT d.edge_agent_id, d.platform, d.name AS display_name, d.owner_user_id,
                            COALESCE(d.specs->>'model', d.os_version, '') AS model,
                            ea.hostname AS edge_hostname,
                            d.temperature_celsius, d.battery_percent, d.cooldown_until
                     FROM devices d
                     LEFT JOIN edge_agents ea
                       ON ea.tenant_id = d.tenant_id AND ea.id = d.edge_agent_id
                     WHERE d.tenant_id = $1 AND d.id = $2 AND d.registry_state = 'registered'
                       AND (d.owner_user_id = $4 OR d.visibility_scope = 'tenant'
                            OR (d.visibility_scope = 'project' AND d.project_id = $3))",
                )
                .bind(&tid)
                .bind(&did)
                .bind(&pid)
                .bind(&uid)
                .fetch_optional(&mut **tx)
                .await?;
                let row = row.ok_or(AppError::NotFound)?;
                if !has_takeover && row.owner_user_id.as_deref() != Some(uid.as_str()) {
                    return Err(AppError::Forbidden("missing device.takeover permission".to_owned()));
                }
                Ok(row)
            })
        })
        .await?;
        let (cooling, cooldown_until) = cooldown_state(
            dev_meta.temperature_celsius,
            dev_meta.battery_percent,
            dev_meta.cooldown_until,
            now,
        );
        if cooling {
            let why = match (dev_meta.temperature_celsius, dev_meta.battery_percent) {
                (Some(temp), _) if temp >= crate::modules::device_agent::scheduler::COOLING_TEMPERATURE_C => {
                    format!("温度 {temp:.1}℃ 过高")
                }
                (_, Some(battery))
                    if battery < crate::modules::device_agent::scheduler::LOW_BATTERY_PERCENT =>
                {
                    format!("电量 {battery}% 过低")
                }
                _ => "冷却观察中".to_string(),
            };
            let until_hint = cooldown_until
                .map(|until| format!("，预计 {} 后恢复", until.format("%H:%M:%S UTC")))
                .unwrap_or_default();
            return Err(AppError::BadRequest(format!(
                "目标设备当前处于降温充电冷却中（{why}{until_hint}），请稍后再试或选择其他设备"
            )));
        }
        let platform = dev_meta.platform;
        if case_snapshot.as_ref().is_some_and(|case| case.platform != platform) {
            return Err(AppError::BadRequest("用例平台与目标设备不一致".into()));
        }

        // 3. 解析云端 ADK-Rust 视觉/对话模型目标并持久化 device_agent_runs（默认私有 visibility_scope='private'）
        let run_id = format!("dar_{}", ulid::Ulid::generate());
        let resolved_llm = self
            .resolve_device_llm_target(&scope, &authz.tenant_id, &authz.project_id, &bound)
            .await?;
        let model_name = match &resolved_llm {
            Some(target) => format!("{} (adk-rust)", target.display_label),
            None => self.planner.model_label(),
        };
        let mut execution_request = req.clone();
        execution_request.goal = effective_goal.clone();
        let execution_spec = sqlx::types::Json(DeviceExecutionSpec {
            request: execution_request,
            profile: bound.clone(),
            route: resolved_llm.as_ref().map(ResolvedDeviceLlmTarget::route_pin),
        });
        let initial_evidence_summary = json!({
            "purpose": req.purpose,
            "case_snapshot": case_snapshot,
            "assertions": assertions,
            "artifact_verification": "unverified",
            "executor": {
                "user_id": user.user_id,
                "display_name": user.display_name,
                "email": user.email,
                "project_role": authz.project_role.map(|r| r.as_str()).unwrap_or("member")
            },
            "target_device": {
                "device_id": req.device_id,
                "device_name": dev_meta.display_name,
                "platform": platform,
                "model": dev_meta.model,
                "edge_agent_id": dev_meta.edge_agent_id,
                "edge_hostname": dev_meta.edge_hostname.unwrap_or_else(|| dev_meta.edge_agent_id.clone())
            },
            "used_credentials": [],
            "agent_and_model": {
                "agent_id": bound.agent_id,
                "agent_name": bound.agent_name,
                "model_name": model_name,
                "mode": req.mode.as_str(),
                "max_steps": req.max_steps,
                "timeout_seconds": bound.timeout_seconds.unwrap_or(1800).clamp(1, 3600)
            },
            "proof_files": []
        });
        let tid_ins = authz.tenant_id.clone();
        let pid_ins = authz.project_id.clone();
        let uid_ins = user.user_id.clone();
        let run_id_ins = run_id.clone();
        let dev_id_ins = req.device_id.clone();
        let edge_id_ins = dev_meta.edge_agent_id.clone();
        let mode_str = req.mode.as_str().to_string();
        let goal_trimmed = effective_goal.clone();
        let max_steps_i32 = i32::from(req.max_steps);
        let model_ins = model_name.clone();
        let aid_ins = bound.agent_id.clone();
        let aname_ins = bound.agent_name.clone();
        let tcid_ins = bound.test_case_id.clone();
        let tctitle_ins = bound.test_case_title.clone();
        let case_revision = initial_evidence_summary["case_snapshot"]["revision"].as_i64().map(|r| r as i32);
        let prd_id_ins = effective_prd_document_id.clone();
        let cred_ids_ins = json!(req.credential_ids);
        let ev_summary_ins = initial_evidence_summary.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                if let (Some(case_id), Some(revision)) = (&tcid_ins, case_revision) {
                    let case: Option<String> = sqlx::query_scalar(
                        "SELECT id FROM test_cases WHERE tenant_id=$1 AND project_id=$2 AND id=$3
                           AND revision=$4 AND review_status<>'archived'
                           AND (visibility_scope='project' OR owner_user_id=$5) FOR SHARE",
                    ).bind(&tid_ins).bind(&pid_ins).bind(case_id).bind(revision).bind(&uid_ins)
                     .fetch_optional(&mut **tx).await?;
                    if case.is_none() {
                        return Err(AppError::Conflict("用例已发生变化，请重新选择".into()));
                    }
                }
                sqlx::query(
                    "INSERT INTO device_agent_runs
                        (id, tenant_id, project_id, device_id, edge_agent_id, owner_user_id,
                         visibility_scope, agent_id, agent_name, test_case_id, test_case_title,
                         prd_document_id, credential_ids, evidence_summary,
                         mode, goal, max_steps, status, model_name,
                         started_at, created_at, updated_at, execution_spec)
                     VALUES ($1, $2, $3, $4, $5, $6, 'private', $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, 'queued', $17, $18, clock_timestamp(), $18, $19)",
                )
                .bind(&run_id_ins)
                .bind(&tid_ins)
                .bind(&pid_ins)
                .bind(&dev_id_ins)
                .bind(&edge_id_ins)
                .bind(&uid_ins)
                .bind(&aid_ins)
                .bind(&aname_ins)
                .bind(&tcid_ins)
                .bind(&tctitle_ins)
                .bind(&prd_id_ins)
                .bind(&cred_ids_ins)
                .bind(&ev_summary_ins)
                .bind(&mode_str)
                .bind(&goal_trimmed)
                .bind(max_steps_i32)
                .bind(&model_ins)
                .bind(now)
                .bind(execution_spec)
                .execute(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid_ins,
                        project_id: Some(&pid_ins),
                        actor_id: &uid_ins,
                        actor_type: "user",
                        action: "device_agent.run.queued",
                        target_type: "device_agent_run",
                        target_id: &run_id_ins,
                        detail: json!({
                            "device_id": dev_id_ins,
                            "agent_id": aid_ins,
                            "agent_name": aname_ins,
                            "test_case_id": tcid_ins,
                            "test_case_title": tctitle_ins,
                            "mode": mode_str,
                            "max_steps": max_steps_i32,
                            "model": model_ins
                        }),
                        client_ip: None,
                    },
                )
                .await?;
                Ok(())
            })
        })
        .await?;

        Ok(DeviceAgentRunDto {
            id: run_id,
            project_id: authz.project_id,
            device_id: req.device_id,
            edge_agent_id: dev_meta.edge_agent_id,
            owner_user_id: user.user_id.clone(),
            visibility_scope: "private".to_string(),
            agent_id: bound.agent_id,
            agent_name: bound.agent_name,
            prd_document_id: effective_prd_document_id,
            test_case_id: bound.test_case_id,
            test_case_title: bound.test_case_title,
            mode: req.mode.as_str().to_string(),
            goal: effective_goal,
            max_steps: max_steps_i32,
            status: "queued".to_string(),
            acceptance_outcome: "pending".to_string(),
            verdict: None,
            model_name: Some(model_name),
            stream_frames_observed: 0,
            stream_frames_skipped_static: 0,
            started_at: now,
            finished_at: None,
            evidence_summary: Some(initial_evidence_summary),
            steps: Some(Vec::new()),
        })
    }

    pub async fn list_runs(
        &self,
        actor: &ActorContext,
        project_id: &str,
    ) -> Result<Vec<DeviceAgentRunDto>, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRead)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct Row {
                    id: String,
                    project_id: String,
                    device_id: String,
                    edge_agent_id: String,
                    owner_user_id: String,
                    visibility_scope: String,
                    agent_id: Option<String>,
                    agent_name: Option<String>,
                    prd_document_id: Option<String>,
                    test_case_id: Option<String>,
                    test_case_title: Option<String>,
                    mode: String,
                    goal: String,
                    max_steps: i32,
                    status: String,
                    verdict: Option<String>,
                    model_name: Option<String>,
                    stream_frames_observed: i32,
                    stream_frames_skipped_static: i32,
                    started_at: DateTime<Utc>,
                    finished_at: Option<DateTime<Utc>>,
                    evidence_summary: Value,
                    acceptance_outcome: String,
                }
                let rows: Vec<Row> = sqlx::query_as(
                    "SELECT id, project_id, device_id, edge_agent_id, owner_user_id,
                            visibility_scope, agent_id, agent_name, prd_document_id, test_case_id, test_case_title,
                            mode, goal, max_steps, status, verdict, model_name,
                            stream_frames_observed, stream_frames_skipped_static,
                            started_at, finished_at, evidence_summary,
                            public.device_agent_acceptance_outcome(tenant_id, project_id, id, status, model_name) AS acceptance_outcome
                     FROM device_agent_runs
                     WHERE tenant_id = $1 AND project_id = $2
                       AND (visibility_scope = 'project' OR owner_user_id = $3)
                     ORDER BY created_at DESC
                     LIMIT 100",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&uid)
                .fetch_all(&mut **tx)
                .await?;

                Ok(rows
                    .into_iter()
                    .map(|r| DeviceAgentRunDto {
                        id: r.id,
                        project_id: r.project_id,
                        device_id: r.device_id,
                        edge_agent_id: r.edge_agent_id,
                        owner_user_id: r.owner_user_id,
                        visibility_scope: r.visibility_scope,
                        agent_id: r.agent_id,
                        agent_name: r.agent_name,
                        prd_document_id: r.prd_document_id,
                        test_case_id: r.test_case_id,
                        test_case_title: r.test_case_title,
                        mode: r.mode,
                        goal: r.goal,
                        max_steps: r.max_steps,
                        status: r.status,
                        acceptance_outcome: r.acceptance_outcome,
                        verdict: r.verdict,
                        model_name: r.model_name,
                        stream_frames_observed: r.stream_frames_observed,
                        stream_frames_skipped_static: r.stream_frames_skipped_static,
                        started_at: r.started_at,
                        finished_at: r.finished_at,
                        evidence_summary: if r.evidence_summary.as_object().is_some_and(|m| !m.is_empty()) {
                            Some(r.evidence_summary)
                        } else {
                            None
                        },
                        steps: None,
                    })
                    .collect())
            })
        })
        .await
    }

    /// Runs on the API role, which has the device Agent's sandbox and provider
    /// configuration. Only queued rows can be taken by another scheduler.
    pub fn spawn_dispatcher(&self) {
        let service = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(2));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                let scopes: Result<Vec<(String, String)>, _> =
                    sqlx::query_as("SELECT tenant_id, project_id FROM public.device_agent_scheduler_scopes()")
                        .fetch_all(&service.pool).await;
                match scopes {
                    Ok(scopes) => {
                        for (tenant, project) in scopes {
                            if let Err(error) = service.dispatch_device_queue(&tenant, &project).await {
                                warn!(%tenant, %project, %error, "device agent scheduler iteration failed");
                            }
                        }
                    }
                    Err(error) => warn!(%error, "could not discover device agent scheduler scopes"),
                }
            }
        });
    }

    async fn dispatch_device_queue(&self, tenant: &str, project: &str) -> Result<(), AppError> {
        crate::modules::agent_ops::reconciliation::mark_expired_agent_runs(&self.pool, tenant, project).await?;
        let scope = TenantScope::with_project(tenant, project);
        let tid = tenant.to_owned();
        let pid = project.to_owned();
        let local_runs: Vec<String> = self.active_cancels.read().await.keys().cloned().collect();
        let (candidates, cancelled, cleanup) = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "UPDATE device_agent_runs SET status='failed',
                            verdict='未在排队期限内取得设备，未执行任何动作',
                            finished_at=clock_timestamp(), updated_at=clock_timestamp()
                     WHERE tenant_id=$1 AND project_id=$2 AND status='queued'
                       AND created_at <= clock_timestamp() - interval '12 hours'",
                ).bind(&tid).bind(&pid).execute(&mut **tx).await?;
                sqlx::query(
                    "UPDATE device_control_leases
                     SET state='quarantined', hygiene_detail='edge_hygiene_ack_timeout', updated_at=clock_timestamp()
                     WHERE tenant_id=$1 AND project_id=$2 AND purpose='test_execution' AND state='releasing'
                       AND updated_at <= clock_timestamp() - interval '90 seconds'",
                ).bind(&tid).bind(&pid).execute(&mut **tx).await?;
                sqlx::query(
                    "UPDATE devices
                     SET cooldown_until = clock_timestamp() + interval '30 minutes'
                     WHERE tenant_id=$1 AND project_id=$2
                       AND (cooldown_until IS NULL OR cooldown_until <= clock_timestamp())
                       AND ((temperature_celsius IS NOT NULL AND temperature_celsius >= 43.5)
                            OR (battery_percent IS NOT NULL AND battery_percent < 15))",
                ).bind(&tid).bind(&pid).execute(&mut **tx).await?;
                sqlx::query(
                    "UPDATE devices
                     SET cooldown_until = NULL
                     WHERE tenant_id=$1 AND project_id=$2
                       AND cooldown_until IS NOT NULL AND cooldown_until <= clock_timestamp()
                       AND (temperature_celsius IS NULL OR temperature_celsius < 37.0)
                       AND (battery_percent IS NULL OR battery_percent > 50)",
                ).bind(&tid).bind(&pid).execute(&mut **tx).await?;
                let cancelled: Vec<String> = sqlx::query_scalar(
                    "SELECT id FROM device_agent_runs
                     WHERE tenant_id=$1 AND project_id=$2 AND id=ANY($3)
                       AND (status<>'running' OR cancel_requested_at IS NOT NULL)",
                ).bind(&tid).bind(&pid).bind(local_runs).fetch_all(&mut **tx).await?;
                let cleanup: Vec<(String, String, String, i64)> = sqlx::query_as(
                    "SELECT r.owner_user_id, r.device_id, l.id, l.lease_epoch
                     FROM device_agent_runs r JOIN device_control_leases l ON l.id=r.control_lease_id
                       AND l.tenant_id=r.tenant_id AND l.project_id=r.project_id
                       AND l.device_id=r.device_id AND l.lease_epoch=r.control_lease_epoch
                     WHERE r.tenant_id=$1 AND r.project_id=$2 AND r.status NOT IN ('running','queued')
                       AND l.state='active' AND l.purpose='test_execution'",
                ).bind(&tid).bind(&pid).fetch_all(&mut **tx).await?;
                let rows: Vec<QueuedDeviceRun> = sqlx::query_as(
                    "SELECT r.id, r.owner_user_id, u.display_name, u.email, r.execution_spec,
                            d.edge_agent_id AS online_edge_id
                     FROM device_agent_runs r
                     JOIN users u ON u.id=r.owner_user_id
                     LEFT JOIN devices d ON d.tenant_id=r.tenant_id AND d.id=r.device_id
                     WHERE r.tenant_id=$1 AND r.project_id=$2 AND r.status='queued'
                       AND NOT EXISTS (
                         SELECT 1 FROM device_control_leases l
                         WHERE l.tenant_id=r.tenant_id AND l.device_id=r.device_id
                           AND l.state IN ('active', 'releasing', 'quarantined'))
                       AND NOT EXISTS (
                         SELECT 1 FROM workflow_resource_leases w
                         WHERE w.tenant_id=r.tenant_id AND w.resource_key=r.device_id
                           AND w.state IN ('held', 'releasing', 'quarantined'))
                       AND NOT EXISTS (
                         SELECT 1 FROM device_agent_runs prev
                         WHERE prev.tenant_id=r.tenant_id AND prev.device_id=r.device_id
                           AND (prev.status='running' OR
                             (prev.status='queued' AND (prev.created_at, prev.id) < (r.created_at, r.id))))
                       AND (d.cooldown_until IS NULL OR d.cooldown_until <= clock_timestamp())
                       AND (d.temperature_celsius IS NULL OR d.temperature_celsius < 43.5)
                       AND (d.battery_percent IS NULL OR d.battery_percent >= 15)
                     ORDER BY COALESCE((r.execution_spec->'request'->>'priority')::int, 5) DESC,
                              r.created_at, r.id LIMIT 16",
                ).bind(tid).bind(pid).fetch_all(&mut **tx).await?;
                Ok((rows, cancelled, cleanup))
            })
        }).await?;
        if !cancelled.is_empty() {
            let local = self.active_cancels.read().await;
            for id in cancelled {
                if let Some(sender) = local.get(&id) {
                    let _ = sender.send(true);
                }
            }
        }
        for (owner, device, lease, epoch) in cleanup {
            match self.leases.release_test_lease(tenant, project, &owner, &device, &lease, epoch).await {
                Ok(_) | Err(AppError::NotFound | AppError::DeviceLockConflict(_)) => {}
                Err(error) => warn!(%lease, %error, "device agent scheduler could not release expired run lease"),
            }
        }
        for candidate in candidates {
            let run_id = candidate.id.clone();
            if let Err(error) = self.launch_queued_run(tenant, project, candidate).await {
                match error {
                    AppError::DeviceLockConflict(_) => {}
                    AppError::NotFound | AppError::Forbidden(_) | AppError::BadRequest(_) => {
                        let (tid, pid) = (tenant.to_owned(), project.to_owned());
                        let detail = match error {
                            AppError::BadRequest(detail) => detail,
                            _ => "运行所有者、Agent、模型或设备已不再满足执行授权".to_owned(),
                        };
                        run_in_tenant_tx(&self.pool, &scope, move |tx| Box::pin(async move {
                            sqlx::query(
                                "UPDATE device_agent_runs SET status='failed', verdict=$4,
                                         finished_at=clock_timestamp(), updated_at=clock_timestamp()
                                 WHERE tenant_id=$1 AND project_id=$2 AND id=$3 AND status='queued'",
                            ).bind(tid).bind(pid).bind(run_id).bind(detail)
                                .execute(&mut **tx).await?;
                            Ok(())
                        })).await?;
                    }
                    _ => warn!(%run_id, %error, "could not start queued device agent run"),
                }
            }
        }
        Ok(())
    }

    async fn launch_queued_run(
        &self, tenant: &str, project: &str, queued: QueuedDeviceRun,
    ) -> Result<(), AppError> {
        let actor = ActorContext::User(UserActor {
            user_id: queued.owner_user_id.clone(),
            display_name: queued.display_name,
            email: queued.email,
            session_id: String::new(),
            family_id: String::new(),
        });
        let scope = TenantScope::with_project(tenant, project);
        let DeviceExecutionSpec { request, profile, route } = queued.execution_spec.0;
        if let Some(edge) = queued.online_edge_id {
            if !self.leases.edge_connected(tenant, &edge).await {
                return Err(AppError::DeviceLockConflict("等待边缘节点连接".into()));
            }
        } else {
            return Err(AppError::NotFound);
        }
        let resolved = self.resolve_device_llm_target(&scope, tenant, project, &profile).await?;
        if resolved.as_ref().map(ResolvedDeviceLlmTarget::route_pin) != route {
            return Err(AppError::BadRequest("排队期间模型路由已变化，请重新发起运行".into()));
        }
        let timeout_seconds = i64::from(profile.timeout_seconds.unwrap_or(1800).clamp(1, 3600));
        let (lease, platform, edge_ref) = self.leases
            .acquire_test_lease(&actor, project, &request.device_id, &queued.id, timeout_seconds).await?;
        let (cancel_tx, cancel_rx) = watch::channel(false);
        self.active_cancels.write().await.insert(queued.id.clone(), cancel_tx);
        let (tenant, project) = (tenant.to_owned(), project.to_owned());
        let service = self.clone();
        tokio::spawn(async move {
            service.execute_run_loop(
                actor, tenant, project, queued.owner_user_id, queued.id, request, lease,
                platform, edge_ref, profile, resolved, cancel_rx,
            ).await;
        });
        Ok(())
    }

    pub async fn get_run(
        &self,
        actor: &ActorContext,
        project_id: &str,
        run_id: &str,
    ) -> Result<DeviceAgentRunDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRead)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let rid = run_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct RunRow {
                    id: String,
                    project_id: String,
                    device_id: String,
                    edge_agent_id: String,
                    owner_user_id: String,
                    visibility_scope: String,
                    agent_id: Option<String>,
                    agent_name: Option<String>,
                    prd_document_id: Option<String>,
                    test_case_id: Option<String>,
                    test_case_title: Option<String>,
                    evidence_summary: Value,
                    acceptance_outcome: String,
                    mode: String,
                    goal: String,
                    max_steps: i32,
                    status: String,
                    verdict: Option<String>,
                    model_name: Option<String>,
                    stream_frames_observed: i32,
                    stream_frames_skipped_static: i32,
                    started_at: DateTime<Utc>,
                    finished_at: Option<DateTime<Utc>>,
                }
                let run: Option<RunRow> = sqlx::query_as(
                    "SELECT id, project_id, device_id, edge_agent_id, owner_user_id,
                            visibility_scope, agent_id, agent_name, prd_document_id, test_case_id, test_case_title,
                            evidence_summary,
                            mode, goal, max_steps, status, verdict, model_name,
                            stream_frames_observed, stream_frames_skipped_static,
                            started_at, finished_at,
                            public.device_agent_acceptance_outcome(tenant_id, project_id, id, status, model_name) AS acceptance_outcome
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
                let Some(r) = run else {
                    return Err(AppError::NotFound);
                };

                #[derive(sqlx::FromRow)]
                struct StepRow {
                    id: String,
                    step_index: i32,
                    mode: String,
                    thought: String,
                    action_type: String,
                    action_payload: Value,
                    input_payload: Value,
                    output_payload: Value,
                    receipt_ok: bool,
                    receipt_summary: String,
                    dhash_hex: Option<String>,
                    changed_bits: i32,
                    ui_nodes_count: i32,
                    before_artifact_id: Option<String>,
                    after_artifact_id: Option<String>,
                    duration_ms: i32,
                    created_at: DateTime<Utc>,
                }
                let step_rows: Vec<StepRow> = sqlx::query_as(
                    "SELECT id, step_index, mode, thought, action_type, action_payload,
                            input_payload, output_payload,
                            receipt_ok, receipt_summary, dhash_hex, changed_bits, ui_nodes_count,
                            before_artifact_id, after_artifact_id, duration_ms, created_at
                     FROM device_agent_steps
                     WHERE tenant_id = $1 AND run_id = $2
                     ORDER BY step_index ASC",
                )
                .bind(&tid)
                .bind(&rid)
                .fetch_all(&mut **tx)
                .await?;

                let steps: Vec<DeviceAgentStepDto> = step_rows
                    .into_iter()
                    .map(|s| {
                        let parsed_mode = DeviceAgentMode::parse(&s.mode)
                            .unwrap_or(DeviceAgentMode::TurnBased);
                        let input_payload = if s
                            .input_payload
                            .as_object()
                            .is_some_and(|m| !m.is_empty())
                        {
                            s.input_payload
                        } else if let Ok(dec) =
                            serde_json::from_value::<VlmAgentDecision>(s.action_payload.clone())
                        {
                            build_step_input_payload(&dec, parsed_mode)
                        } else {
                            json!({
                                "interface": "POST /internal/v1/edge/control",
                                "action": s.action_type,
                                "execution_mode": s.mode,
                                "parameters": s.action_payload,
                                "redaction_applied": true
                            })
                        };
                        let output_payload = if s
                            .output_payload
                            .as_object()
                            .is_some_and(|m| !m.is_empty())
                        {
                            s.output_payload
                        } else {
                            build_step_output_payload(
                                s.receipt_ok,
                                &s.receipt_summary,
                                s.dhash_hex.as_deref(),
                                s.changed_bits,
                                s.ui_nodes_count,
                                s.duration_ms,
                                s.before_artifact_id.as_deref(),
                                s.after_artifact_id.as_deref(),
                            )
                        };
                        DeviceAgentStepDto {
                            id: s.id,
                            step_index: s.step_index,
                            mode: s.mode,
                            thought: s.thought,
                            action_type: s.action_type,
                            action_payload: s.action_payload,
                            input_payload,
                            output_payload,
                            receipt_ok: s.receipt_ok,
                            receipt_summary: s.receipt_summary,
                            dhash_hex: s.dhash_hex,
                            changed_bits: s.changed_bits,
                            ui_nodes_count: s.ui_nodes_count,
                            before_artifact_id: s.before_artifact_id,
                            after_artifact_id: s.after_artifact_id,
                            duration_ms: s.duration_ms,
                            created_at: s.created_at,
                        }
                    })
                    .collect();

                // 补齐或增强历史运行的多维度证明档案（执行人、目标设备、脱敏测试账号、已存盘证明文件）
                let mut ev_map = r
                    .evidence_summary
                    .as_object()
                    .cloned()
                    .unwrap_or_default();

                if !ev_map.contains_key("executor") {
                    let user_row: Option<(String, String)> = sqlx::query_as(
                        "SELECT display_name, email FROM users WHERE id = $1",
                    )
                    .bind(&r.owner_user_id)
                    .fetch_optional(&mut **tx)
                    .await?;
                    if let Some((uname, uemail)) = user_row {
                        ev_map.insert(
                            "executor".to_string(),
                            json!({
                                "user_id": r.owner_user_id,
                                "display_name": uname,
                                "email": uemail
                            }),
                        );
                    }
                }
                if !ev_map.contains_key("target_device") {
                    let dev_row: Option<(String, String, String, Option<String>)> = sqlx::query_as(
                        "SELECT d.name, d.platform,
                                COALESCE(d.specs->>'model', d.os_version, ''),
                                ea.hostname
                         FROM devices d
                         LEFT JOIN edge_agents ea
                           ON ea.tenant_id = d.tenant_id AND ea.id = d.edge_agent_id
                         WHERE d.tenant_id = $1 AND d.id = $2",
                    )
                    .bind(&tid)
                    .bind(&r.device_id)
                    .fetch_optional(&mut **tx)
                    .await?;
                    if let Some((dname, dplat, dmodel, ehost)) = dev_row {
                        ev_map.insert(
                            "target_device".to_string(),
                            json!({
                                "device_id": r.device_id,
                                "device_name": dname,
                                "platform": dplat,
                                "model": dmodel,
                                "edge_agent_id": r.edge_agent_id,
                                "edge_hostname": ehost.unwrap_or_else(|| r.edge_agent_id.clone())
                            }),
                        );
                    }
                }
                if ev_map.get("used_credentials").and_then(Value::as_array).is_some_and(|records| !records.is_empty()) {
                    ev_map.insert("credential_usage".into(), json!("historical_unverified"));
                }
                ev_map.insert("used_credentials".into(), json!([]));

                #[derive(sqlx::FromRow)]
                struct FileArtRow {
                    id: String,
                    artifact_kind: String,
                    file_name: String,
                    content_type: String,
                    size_bytes: i64,
                    sha256: String,
                }
                let file_arts: Vec<FileArtRow> = sqlx::query_as(
                    "SELECT id, artifact_kind, file_name, content_type, size_bytes, sha256
                     FROM device_agent_artifacts
                     WHERE tenant_id = $1 AND project_id = $2 AND run_id = $3
                       AND artifact_kind <> 'screenshot'
                     ORDER BY created_at ASC",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&rid)
                .fetch_all(&mut **tx)
                .await?;
                if !file_arts.is_empty() {
                    let files_json: Vec<Value> = file_arts
                        .into_iter()
                        .map(|a| {
                            json!({
                                "artifact_id": a.id,
                                "artifact_kind": a.artifact_kind,
                                "file_name": a.file_name,
                                "content_type": a.content_type,
                                "size_bytes": a.size_bytes,
                                "sha256": a.sha256
                            })
                        })
                        .collect();
                    ev_map.insert("proof_files".to_string(), Value::Array(files_json));
                }

                Ok(DeviceAgentRunDto {
                    id: r.id,
                    project_id: r.project_id,
                    device_id: r.device_id,
                    edge_agent_id: r.edge_agent_id,
                    owner_user_id: r.owner_user_id,
                    visibility_scope: r.visibility_scope,
                    agent_id: r.agent_id,
                    agent_name: r.agent_name,
                    prd_document_id: r.prd_document_id,
                    test_case_id: r.test_case_id,
                    test_case_title: r.test_case_title,
                    mode: r.mode,
                    goal: r.goal,
                    max_steps: r.max_steps,
                    status: r.status,
                    acceptance_outcome: r.acceptance_outcome,
                    verdict: r.verdict,
                    model_name: r.model_name,
                    stream_frames_observed: r.stream_frames_observed,
                    stream_frames_skipped_static: r.stream_frames_skipped_static,
                    started_at: r.started_at,
                    finished_at: r.finished_at,
                    evidence_summary: Some(Value::Object(ev_map)),
                    steps: Some(steps),
                })
            })
        })
        .await
    }

    pub async fn cancel_run(
        &self,
        actor: &ActorContext,
        project_id: &str,
        run_id: &str,
    ) -> Result<Value, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRun)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let rid = run_id.to_string();

        let status: Option<String> = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query_scalar(
                    "UPDATE device_agent_runs
                     SET status = CASE WHEN status='queued' THEN 'cancelled' ELSE status END,
                         finished_at = CASE WHEN status='queued' THEN clock_timestamp() ELSE finished_at END,
                         verdict = CASE WHEN status='queued' THEN '在排队时取消，未下发设备动作' ELSE verdict END,
                         cancel_requested_at = CASE WHEN status IN ('queued','running')
                             THEN COALESCE(cancel_requested_at, clock_timestamp()) ELSE cancel_requested_at END
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3 AND owner_user_id = $4
                     RETURNING status",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&rid)
                .bind(&uid)
                .fetch_optional(&mut **tx)
                .await
                .map_err(AppError::from)
            })
        })
        .await?;
        let status = status.ok_or(AppError::NotFound)?;

        if let Some(tx) = self.active_cancels.read().await.get(run_id) {
            let _ = tx.send(true);
        }
        Ok(json!({ "run_id": run_id, "status": status, "cancel_requested": matches!(status.as_str(), "running" | "cancelled") }))
    }

    pub async fn download_artifact(
        &self,
        actor: &ActorContext,
        project_id: &str,
        run_id: &str,
        artifact_id: &str,
    ) -> Result<(Vec<u8>, String, Option<String>), AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRead)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let rid = run_id.to_string();
        let aid = artifact_id.to_string();

        let row: Option<(String, String, String)> = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query_as(
                    "SELECT a.object_key, a.content_type, a.file_name
                     FROM device_agent_artifacts a
                     JOIN device_agent_runs r
                       ON r.tenant_id = a.tenant_id AND r.project_id = a.project_id AND r.id = a.run_id
                     WHERE a.tenant_id = $1 AND a.project_id = $2 AND a.run_id = $3 AND a.id = $4
                       AND (r.visibility_scope = 'project' OR r.owner_user_id = $5)",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&rid)
                .bind(&aid)
                .bind(&uid)
                .fetch_optional(&mut **tx)
                .await
                .map_err(AppError::from)
            })
        })
        .await?;

        let Some((object_key, content_type, file_name)) = row else {
            return Err(AppError::NotFound);
        };
        let obj = self
            .storage
            .get_object(&object_key, None, None)
            .await
            .map_err(|_| AppError::NotFound)?;
        let fname = if file_name.trim().is_empty() {
            None
        } else {
            Some(file_name)
        };
        Ok((obj.bytes, content_type, fname))
    }

    /// 导出结构化多维度测试证明档案（支持 JSON / Markdown），强制复用 `get_run` 的项目与私有归属授权校验。
    pub async fn export_evidence_dossier(
        &self,
        actor: &ActorContext,
        project_id: &str,
        run_id: &str,
        format: &str,
    ) -> Result<(Vec<u8>, String, String), AppError> {
        let dto = self.get_run(actor, project_id, run_id).await?;
        match format.trim().to_ascii_lowercase().as_str() {
            "md" | "markdown" => {
                let md = render_evidence_markdown(&dto);
                Ok((
                    md.into_bytes(),
                    "text/markdown; charset=utf-8".to_string(),
                    format!("test-report-{run_id}.md"),
                ))
            }
            _ => {
                let pretty = serde_json::to_vec_pretty(&json!({
                    "schema_version": "ai-workbench.evidence-dossier.v1",
                    "exported_at": self.clock.now().to_rfc3339(),
                    "run": dto,
                }))
                .unwrap_or_else(|_| b"{}".to_vec());
                Ok((
                    pretty,
                    "application/json; charset=utf-8".to_string(),
                    format!("evidence-dossier-{run_id}.json"),
                ))
            }
        }
    }

    pub async fn diagnose_failed_run(
        &self,
        actor: &ActorContext,
        project_id: &str,
        run_id: &str,
    ) -> Result<ParallelFailureDiagnosisDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestEvidenceRead)?;
        let run = self.get_run(actor, project_id, run_id).await?;
        if run.owner_user_id != user.user_id {
            return Err(AppError::NotFound);
        }
        if !matches!(run.status.as_str(), "failed" | "circuit_broken") {
            return Err(AppError::RunStateConflict("仅支持诊断失败或熔断的设备测试".to_string()));
        }
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let target = self.resolve_device_llm_target(
            &scope, &authz.tenant_id, &authz.project_id, &BoundAgentProfile::default(),
        ).await?.ok_or_else(|| AppError::Conflict("当前项目没有可用诊断模型".to_string()))?;
        let model = build_adk_llm_for_provider(
            target.provider_type.as_deref(),
            &target.base_url,
            target.api_key.as_deref(),
            &target.upstream_model,
        ).map_err(|_| AppError::Conflict("无法初始化诊断模型".to_string()))?;
        // 仅提交结构化信号和已脱敏的短回执；不提交文件、截图、账号或原始接口载荷。
        let evidence = json!({
            "status": run.status,
            "mode": run.mode,
            "steps": run.steps.as_deref().unwrap_or(&[]).iter().map(|step| json!({
                "step": step.step_index,
                "action": step.action_type,
                "ok": step.receipt_ok,
                "latency_ms": step.duration_ms,
                "changed_bits": step.changed_bits,
                "ui_nodes_count": step.ui_nodes_count,
                "receipt": crate::modules::memories::domain::redact_memory_secrets(&step.receipt_summary)
                    .0.chars().take(120).collect::<String>(),
            })).collect::<Vec<_>>(),
        }).to_string();
        let memory = if let Some(memories) = &self.memories {
            let (_, _, prompt) = memories.recall_for_agent_prompt(
                &authz.tenant_id, &authz.project_id, &user.user_id, None, &run.goal, 3,
            ).await;
            prompt.chars().take(2000).collect::<String>()
        } else {
            String::new()
        };
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestEvidenceRead)?;
        let diagnosis = tokio::time::timeout(
            Duration::from_secs(45),
            run_device_failure_parallel_diagnosis(model, run_id, &evidence, &memory),
        ).await
            .map_err(|_| AppError::Conflict("云端会诊超时".to_string()))?
            .map_err(|_| AppError::Conflict("云端会诊未完成".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestEvidenceRead)?;
        authz.require_action(PermissionKey::TestRead)?;
        Ok(diagnosis)
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_run_loop(
        &self,
        actor: ActorContext,
        tenant_id: String,
        project_id: String,
        owner_user_id: String,
        run_id: String,
        req: StartDeviceAgentRunRequest,
        lease: crate::modules::edge::leases::DeviceLeaseDto,
        platform: String,
        edge_ref: Option<String>,
        mut bound: BoundAgentProfile,
        resolved_llm: Option<ResolvedDeviceLlmTarget>,
        cancel_rx: watch::Receiver<bool>,
    ) {
        // 运行启动前执行一次严格授权的长期记忆混合召回（保持 KV Cache 前缀稳定），并记录召回记忆 ID
        let mut recalled_memory_ids: Vec<String> = Vec::new();
        if let Some(ref mem_svc) = self.memories {
            let recall_query = match bound.test_case_title.as_deref() {
                Some(tc) if !tc.trim().is_empty() => format!("{tc}\n{}", req.goal),
                _ => req.goal.clone(),
            };
            let (ids, _summaries, prompt_block) = mem_svc
                .recall_for_agent_prompt(
                    &tenant_id,
                    &project_id,
                    &owner_user_id,
                    None,
                    &recall_query,
                    5,
                )
                .await;
            if !prompt_block.is_empty() {
                bound.long_term_memory_context = Some(prompt_block);
                recalled_memory_ids = ids;
                let mem_ids_json = json!(recalled_memory_ids);
                let mem_scope = TenantScope::with_project(tenant_id.clone(), project_id.clone());
                let tid_m = tenant_id.clone();
                let pid_m = project_id.clone();
                let rid_m = run_id.clone();
                let _ = run_in_tenant_tx(&self.pool, &mem_scope, move |tx| {
                    Box::pin(async move {
                        sqlx::query(
                            "UPDATE device_agent_runs SET recalled_memory_ids = $4
                             WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                        )
                        .bind(&tid_m)
                        .bind(&pid_m)
                        .bind(&rid_m)
                        .bind(&mem_ids_json)
                        .execute(&mut **tx)
                        .await?;
                        Ok(())
                    })
                })
                .await;
            }
        }

        let mut active_stream_id: Option<String> = None;
        let mut frames_observed: i32 = 0;
        let mut frames_skipped_static: i32 = 0;
        let mut compactions_triggered: usize = 0;
        let mut engine_label = "stub-planner";

        let outcome: Result<(String, String), String> = if let Some(ref target) = resolved_llm {
            engine_label = "adk-rust-3.1";
            match build_adk_llm_for_provider(
                target.provider_type.as_deref(),
                &target.base_url,
                target.api_key.as_deref(),
                &target.upstream_model,
            ) {
                Ok(adk_model) => {
                    match run_device_agent_with_adk(
                        self,
                        &tenant_id,
                        &project_id,
                        &owner_user_id,
                        &run_id,
                        &req,
                        &lease,
                        &platform,
                        edge_ref.as_deref(),
                        &bound,
                        adk_model,
                        cancel_rx,
                    )
                    .await
                    {
                        Ok(res) => {
                            active_stream_id = res.active_stream_id;
                            frames_observed = res.frames_observed;
                            frames_skipped_static = res.frames_skipped_static;
                            compactions_triggered = res.compactions_triggered;
                            Ok((res.status, res.verdict))
                        }
                        Err(err) => Err(err),
                    }
                }
                Err(err) => Err(err),
            }
        } else {
            match req.mode {
                DeviceAgentMode::TurnBased => {
                    self.run_turn_based_loop(
                        &tenant_id,
                        &project_id,
                        &run_id,
                        &req,
                        &lease,
                        &platform,
                        edge_ref.as_deref(),
                        &bound,
                        &cancel_rx,
                    )
                    .await
                }
                DeviceAgentMode::RealtimeStream => {
                    self.run_skydive_stream_loop(
                        &tenant_id,
                        &project_id,
                        &run_id,
                        &req,
                        &lease,
                        &platform,
                        edge_ref.as_deref(),
                        &bound,
                        &cancel_rx,
                        &mut active_stream_id,
                        &mut frames_observed,
                        &mut frames_skipped_static,
                    )
                    .await
                }
            }
        };

        // 1. 停止 Skydive 边缘实时帧流
        if let Some(ref sid) = active_stream_id {
            let _ = self.stop_edge_stream(sid).await;
        }
        self.active_cancels.write().await.remove(&run_id);

        // 2. 落库终态与审计日志
        let (final_status, verdict) = match outcome {
            Ok((st, v)) if engine_label == "adk-rust-3.1" && st == "completed" => {
                (st, format!("Agent 执行摘要（不代表正式验收通过）：{v}"))
            }
            Ok((st, v)) => (st, v),
            Err(err) => ("failed".to_string(), format!("云端 Agent 执行异常：{err}")),
        };
        let finished_at = self.clock.now();
        let scope = TenantScope::with_project(tenant_id.clone(), project_id.clone());
        let tid = tenant_id.clone();
        let pid = project_id.clone();
        let rid = run_id.clone();
        let uid = owner_user_id.clone();
        let st_db = final_status.clone();
        let ver_db = verdict.clone();

        let persisted = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let saved: Option<(String, String, String)> = sqlx::query_as(
                    "WITH pending AS (
                         SELECT EXISTS (SELECT 1 FROM device_agent_action_journal
                                        WHERE tenant_id=$1 AND project_id=$2 AND run_id=$3
                                          AND state IN ('dispatching','outcome_unknown')) AS unknown
                     )
                     UPDATE device_agent_runs
                     SET status = CASE WHEN pending.unknown THEN 'needs_reconciliation'
                                       WHEN cancel_requested_at IS NOT NULL THEN 'cancelled' ELSE $4 END,
                         verdict = CASE WHEN pending.unknown THEN '设备动作结果未知，等待核对；未自动重试'
                                        WHEN cancel_requested_at IS NOT NULL THEN '任务已被操作者取消' ELSE $5 END,
                         stream_frames_observed = $6, stream_frames_skipped_static = $7,
                         finished_at = $8, updated_at = $8, execution_deadline_at = NULL
                     FROM pending
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3 AND status = 'running'
                     RETURNING status, verdict, public.device_agent_acceptance_outcome(tenant_id, project_id, id, status, model_name)",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&rid)
                .bind(&st_db)
                .bind(&ver_db)
                .bind(frames_observed)
                .bind(frames_skipped_static)
                .bind(finished_at)
                .fetch_optional(&mut **tx)
                .await?;
                let Some((saved_status, saved_verdict, acceptance)) = saved else { return Ok(None); };

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: &uid,
                        actor_type: "user",
                        action: "device_agent.run.finished",
                        target_type: "device_agent_run",
                        target_id: &rid,
                        detail: json!({
                            "engine": engine_label,
                            "status": saved_status,
                            "verdict": saved_verdict,
                            "acceptance_outcome": acceptance,
                            "stream_frames_observed": frames_observed,
                            "stream_frames_skipped_static": frames_skipped_static,
                            "compactions_triggered": compactions_triggered
                        }),
                        client_ip: None,
                    },
                )
                .await?;
                Ok(Some((saved_status, saved_verdict, acceptance)))
            })
        })
        .await;
        // 3. Return only this run's lease and wait for edge hygiene before
        // admitting a second run. The scheduler retries terminal active leases.
        match self.leases.release_test_lease(
            &tenant_id, &project_id, &owner_user_id, &lease.device_id, &lease.lease_id, lease.lease_epoch,
        ).await {
            Ok(_) | Err(AppError::NotFound | AppError::DeviceLockConflict(_)) => {}
            Err(error) => warn!(%run_id, %error, "failed releasing device lease after agent run"),
        }
        let (final_status, verdict, acceptance) = match persisted {
            Ok(Some(saved)) => saved,
            Ok(None) => return,
            Err(error) => {
                warn!(%run_id, %error, "device run finalization failed; leaving reconciliation to the worker");
                return;
            }
        };

        info!(
            run_id = %run_id,
            engine = engine_label,
            mode = req.mode.as_str(),
            status = %final_status,
            recalled_memories = recalled_memory_ids.len(),
            frames_observed,
            frames_skipped_static,
            compactions_triggered,
            "cloud device agent run finished"
        );

        // 4. 归档多维度结构化证明文件（JSON 完整证明档案 + Markdown 验收报告）到 MinIO 并写入 evidence_summary
        let archived_dossier = self
            .archive_run_evidence_files(
                &actor,
                &tenant_id,
                &project_id,
                &run_id,
                engine_label,
                compactions_triggered,
            )
            .await;

        // 5. 推送测试报告总结到操作者已绑定的个人飞书机器人（受个人通知偏好与实时成员资格控制，不阻断主流程）
        if let Some(ref bot_svc) = self.feishu_bot {
            let (total_steps, passed_steps, failed_steps, total_duration_ms, dossier_sha, device_label, executor_label) =
                match &archived_dossier {
                    Some(info) => (
                        info.total_steps,
                        info.passed_steps,
                        info.failed_steps,
                        info.total_duration_ms,
                        info.json_sha256.clone(),
                        info.device_label.clone(),
                        info.executor_label.clone(),
                    ),
                    None => (0, 0, 0, 0, None, req.device_id.clone(), owner_user_id.clone()),
                };
            let report_title = bound
                .test_case_title
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("真机/PC 自动化实测任务");
            let delivery = bot_svc
                .notify_device_agent_run_finished(
                    &tenant_id,
                    &project_id,
                    &owner_user_id,
                    &run_id,
                    report_title,
                    &acceptance,
                    &verdict,
                    req.mode.as_str(),
                    &device_label,
                    &executor_label,
                    total_steps,
                    passed_steps,
                    failed_steps,
                    total_duration_ms,
                    dossier_sha.as_deref(),
                )
                .await;
            let scope_f = TenantScope::with_project(tenant_id.clone(), project_id.clone());
            let tid_f = tenant_id.clone();
            let pid_f = project_id.clone();
            let rid_f = run_id.clone();
            let del_json = json!({ "feishu_delivery": delivery });
            let _ = run_in_tenant_tx(&self.pool, &scope_f, move |tx| {
                Box::pin(async move {
                    sqlx::query(
                        "UPDATE device_agent_runs
                         SET evidence_summary = COALESCE(evidence_summary, '{}'::jsonb) || $4::jsonb
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                    )
                    .bind(&tid_f)
                    .bind(&pid_f)
                    .bind(&rid_f)
                    .bind(&del_json)
                    .execute(&mut **tx)
                    .await?;
                    Ok(())
                })
            })
            .await;
        }

        // 6. 异步提炼高价值经验写入操作者个人长期记忆（仅在正常通过或失败复盘时触发，绝不阻断主运行收尾）
        if matches!(final_status.as_str(), "completed" | "passed" | "failed" | "circuit_broken") {
            if let Some(ref mem_svc) = self.memories {
                let transcript = format!(
                    "任务目标：{}\n测试平台：{}\n执行模式：{}\n最终状态：{}\n结论：{}",
                    req.goal,
                    platform,
                    req.mode.as_str(),
                    final_status,
                    verdict
                );
                mem_svc.spawn_async_extract_from_run(
                    tenant_id,
                    project_id,
                    owner_user_id,
                    run_id,
                    transcript,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_turn_based_loop(
        &self,
        tenant_id: &str,
        project_id: &str,
        run_id: &str,
        req: &StartDeviceAgentRunRequest,
        lease: &crate::modules::edge::leases::DeviceLeaseDto,
        platform: &str,
        edge_ref: Option<&str>,
        bound: &BoundAgentProfile,
        cancel_rx: &watch::Receiver<bool>,
    ) -> Result<(String, String), String> {
        let mut guard = RunBudgetGuard::default();
        let mut history = Vec::new();
        let mut repeat_warning = false;

        for step in 1..=req.max_steps {
            if *cancel_rx.borrow() {
                return Ok(("cancelled".to_string(), "任务已被操作者取消".to_string()));
            }
            let t0 = Instant::now();

            // 1. 经 tunnel-gateway 采集最新图片 + 剪枝控件树
            let obs = self
                .call_edge_observe(
                    tenant_id,
                    &lease.edge_agent_id,
                    &req.device_id,
                    "turn_based",
                    true,
                    960,
                    platform,
                    edge_ref,
                )
                .await?;
            if !obs.ok {
                return Err(obs
                    .error
                    .unwrap_or_else(|| "edge capture_observation failed".to_string()));
            }

            let before_art = self
                .store_evidence_image(
                    tenant_id,
                    project_id,
                    run_id,
                    step,
                    "before",
                    &obs.mime_type,
                    &obs.image_b64,
                )
                .await;

            // 2. 云端多模态视觉 Agent 决策下一步
            let ctx = PlannerContext {
                goal: req.goal.clone(),
                mode: DeviceAgentMode::TurnBased,
                platform: platform.to_string(),
                step_index: step,
                max_steps: req.max_steps,
                image_mime: obs.mime_type.clone(),
                image_b64: obs.image_b64.clone(),
                width: obs.width,
                height: obs.height,
                ui_tree: obs.ui_tree.clone(),
                dhash_hex: obs.dhash_hex.clone(),
                changed_bits: 0,
                stream_frame_seq: None,
                stream_source: Some("turn_based_screencap_uitree".to_string()),
                history_summary: history.clone(),
                repeat_warning,
                agent_name: bound.agent_name.clone(),
                agent_system_prompt: bound.system_prompt.clone(),
                agent_skills_context: bound.skills_context.clone(),
                agent_temperature: bound.temperature,
                test_case_title: bound.test_case_title.clone(),
                long_term_memory_context: bound.long_term_memory_context.clone(),
            };
            let decision = self.planner.plan_next_step(&ctx).await?;

            match guard.record_and_check(&decision) {
                BudgetCheck::Allow => repeat_warning = false,
                BudgetCheck::WarnRepeat => repeat_warning = true,
                BudgetCheck::CircuitBreak => {
                    self.record_step(
                        tenant_id,
                        project_id,
                        run_id,
                        step,
                        DeviceAgentMode::TurnBased,
                        &decision,
                        false,
                        "RunBudgetGuard 检测到连续重复动作，已触发死循环熔断",
                        Some(&obs.dhash_hex),
                        0,
                        obs.ui_tree.len() as i32,
                        before_art.as_deref(),
                        None,
                        t0.elapsed().as_millis() as i32,
                    )
                    .await;
                    return Ok((
                        "circuit_broken".to_string(),
                        "连续重复相同动作 4 次，触发死循环熔断保护".to_string(),
                    ));
                }
            }

            if decision.action == "assert_done" || decision.action == "assert_fail" {
                let ok = decision.action == "assert_done";
                let verdict = decision
                    .verdict
                    .clone()
                    .unwrap_or_else(|| decision.thought.clone());
                self.record_step(
                    tenant_id,
                    project_id,
                    run_id,
                    step,
                    DeviceAgentMode::TurnBased,
                    &decision,
                    ok,
                    &verdict,
                    Some(&obs.dhash_hex),
                    0,
                    obs.ui_tree.len() as i32,
                    before_art.as_deref(),
                    None,
                    t0.elapsed().as_millis() as i32,
                )
                .await;
                return Ok((if ok { "completed" } else { "failed" }.to_string(), verdict));
            }

            // 3. 下发确定性真机动作指令并等待回执（安全解密替换云端测试凭据占位符）
            let (receipt_ok, receipt_summary) = self
                .dispatch_decision_action(
                    tenant_id,
                    project_id,
                    run_id,
                    step,
                    lease,
                    &req.device_id,
                    platform,
                    edge_ref,
                    &decision,
                )
                .await?;

            // 4. 动作后短暂稳定并抓取 after 图片证据
            tokio::time::sleep(Duration::from_millis(450)).await;
            let after_art = match self
                .call_edge_observe(
                    tenant_id,
                    &lease.edge_agent_id,
                    &req.device_id,
                    "turn_based",
                    false,
                    960,
                    platform,
                    edge_ref,
                )
                .await
            {
                Ok(after_obs) if after_obs.ok => {
                    self.store_evidence_image(
                        tenant_id,
                        project_id,
                        run_id,
                        step,
                        "after",
                        &after_obs.mime_type,
                        &after_obs.image_b64,
                    )
                    .await
                }
                _ => None,
            };

            self.record_step(
                tenant_id,
                project_id,
                run_id,
                step,
                DeviceAgentMode::TurnBased,
                &decision,
                receipt_ok,
                &receipt_summary,
                Some(&obs.dhash_hex),
                0,
                obs.ui_tree.len() as i32,
                before_art.as_deref(),
                after_art.as_deref(),
                t0.elapsed().as_millis() as i32,
            )
            .await;

            let thought_brief: String = decision.thought.chars().take(60).collect();
            history.push(format!(
                "步骤 {}: action={}, key={:?}, ref={:?}, xy=({:?},{:?}) -> ok={}, 回执={} | 意图={}",
                step,
                decision.action,
                decision.key,
                decision.ref_id,
                decision.x,
                decision.y,
                receipt_ok,
                receipt_summary,
                thought_brief
            ));
        }

        Ok((
            "completed".to_string(),
            format!(
                "图片+控件树模式已完成全部 {} 步云端 Agent 真机驱动验证",
                req.max_steps
            ),
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_skydive_stream_loop(
        &self,
        tenant_id: &str,
        project_id: &str,
        run_id: &str,
        req: &StartDeviceAgentRunRequest,
        lease: &crate::modules::edge::leases::DeviceLeaseDto,
        platform: &str,
        edge_ref: Option<&str>,
        bound: &BoundAgentProfile,
        cancel_rx: &watch::Receiver<bool>,
        active_stream_id: &mut Option<String>,
        frames_observed: &mut i32,
        frames_skipped_static: &mut i32,
    ) -> Result<(String, String), String> {
        let stream_id = self
            .start_edge_stream(
                tenant_id,
                &lease.edge_agent_id,
                &req.device_id,
                req.stream_fps,
                req.dhash_threshold,
                960,
                platform,
                edge_ref,
            )
            .await?;
        *active_stream_id = Some(stream_id.clone());

        let mut last_seq = 0u64;
        let mut min_received_at_ms = 0i64;
        let mut pending_frame: Option<InternalSkydiveFrameDto> = None;
        let mut guard = RunBudgetGuard::default();
        let mut history = Vec::new();
        let mut repeat_warning = false;
        let mut consecutive_zero_change_steps = 0u8;
        let is_desktop = platform.starts_with("desktop_");

        for step in 1..=req.max_steps {
            if *cancel_rx.borrow() {
                return Ok((
                    "cancelled".to_string(),
                    "Skydive 实时流任务已取消".to_string(),
                ));
            }
            let t0 = Instant::now();

            // 1. 直接从边缘 Skydive 帧流拉取动作后已稳定的最新变化帧（杜绝旧缓存帧污染下一步决策）
            let frame = if let Some(cached) = pending_frame.take() {
                cached
            } else {
                self.poll_edge_stream_next(&stream_id, last_seq, min_received_at_ms, 8000)
                    .await?
                    .ok_or_else(|| {
                        "timed out waiting for Skydive live frame from edge".to_string()
                    })?
            };
            last_seq = frame.frame_seq;
            *frames_observed = frame.frame_seq as i32;
            *frames_skipped_static = frame.skipped_static_count as i32;

            let before_art = self
                .store_evidence_image(
                    tenant_id,
                    project_id,
                    run_id,
                    step,
                    "skydive_before",
                    &frame.mime_type,
                    &frame.image_b64,
                )
                .await;

            // 1.5 Skydive 混合控件树按需锚定：
            // - hybrid_ui_tree=Some(true)：每步极速拉取纯控件树（跳过截屏）；
            // - hybrid_ui_tree=None（智能默认）：PC 宿主机每步极速附带 macOS AXUIElement（~80ms），
            //   移动端仅在 repeat_warning 或上步操作无画面变化时自动按需拉取 uiautomator 兜底；
            // - hybrid_ui_tree=Some(false)：纯视觉 Skydive。
            let should_attach_ui_tree = match req.hybrid_ui_tree {
                Some(true) => true,
                Some(false) => false,
                None => is_desktop || repeat_warning || consecutive_zero_change_steps >= 2,
            };
            let ui_tree = if should_attach_ui_tree {
                match self
                    .call_edge_observe(
                        tenant_id,
                        &lease.edge_agent_id,
                        &req.device_id,
                        "ui_tree_only",
                        true,
                        960,
                        platform,
                        edge_ref,
                    )
                    .await
                {
                    Ok(obs) if obs.ok => obs.ui_tree,
                    _ => Vec::new(),
                }
            } else {
                Vec::new()
            };
            let ui_nodes_count = ui_tree.len() as i32;

            // 2. 云端多模态视觉 Agent 消费 Skydive 实时流帧（+ 可选混合控件树）决策
            let ctx = PlannerContext {
                goal: req.goal.clone(),
                mode: DeviceAgentMode::RealtimeStream,
                platform: platform.to_string(),
                step_index: step,
                max_steps: req.max_steps,
                image_mime: frame.mime_type.clone(),
                image_b64: frame.image_b64.clone(),
                width: frame.width,
                height: frame.height,
                ui_tree,
                dhash_hex: frame.dhash_hex.clone(),
                changed_bits: frame.changed_bits,
                stream_frame_seq: Some(frame.frame_seq),
                stream_source: Some(if ui_nodes_count > 0 {
                    format!("{}+hybrid_ui_tree", frame.source)
                } else {
                    frame.source.clone()
                }),
                history_summary: history.clone(),
                repeat_warning,
                agent_name: bound.agent_name.clone(),
                agent_system_prompt: bound.system_prompt.clone(),
                agent_skills_context: bound.skills_context.clone(),
                agent_temperature: bound.temperature,
                test_case_title: bound.test_case_title.clone(),
                long_term_memory_context: bound.long_term_memory_context.clone(),
            };
            let decision = self.planner.plan_next_step(&ctx).await?;

            match guard.record_and_check(&decision) {
                BudgetCheck::Allow => repeat_warning = false,
                BudgetCheck::WarnRepeat => repeat_warning = true,
                BudgetCheck::CircuitBreak => {
                    self.record_step(
                        tenant_id,
                        project_id,
                        run_id,
                        step,
                        DeviceAgentMode::RealtimeStream,
                        &decision,
                        false,
                        "RunBudgetGuard 检测到 Skydive 连续重复动作，已触发熔断",
                        Some(&frame.dhash_hex),
                        frame.changed_bits as i32,
                        ui_nodes_count,
                        before_art.as_deref(),
                        None,
                        t0.elapsed().as_millis() as i32,
                    )
                    .await;
                    return Ok((
                        "circuit_broken".to_string(),
                        "Skydive 实时流连续重复相同动作 4 次，已熔断".to_string(),
                    ));
                }
            }

            if decision.action == "assert_done" || decision.action == "assert_fail" {
                let ok = decision.action == "assert_done";
                let verdict = decision
                    .verdict
                    .clone()
                    .unwrap_or_else(|| decision.thought.clone());
                self.record_step(
                    tenant_id,
                    project_id,
                    run_id,
                    step,
                    DeviceAgentMode::RealtimeStream,
                    &decision,
                    ok,
                    &verdict,
                    Some(&frame.dhash_hex),
                    frame.changed_bits as i32,
                    ui_nodes_count,
                    before_art.as_deref(),
                    None,
                    t0.elapsed().as_millis() as i32,
                )
                .await;
                return Ok((if ok { "completed" } else { "failed" }.to_string(), verdict));
            }

            // 3. 在热流状态下毫秒级下发真机动作，并直接从流中读取动作后下一变化帧作为证据
            let (receipt_ok, receipt_summary) = self
                .dispatch_decision_action(
                    tenant_id,
                    project_id,
                    run_id,
                    step,
                    lease,
                    &req.device_id,
                    platform,
                    edge_ref,
                    &decision,
                )
                .await?;

            let action_done_ms = Utc::now().timestamp_millis();
            tokio::time::sleep(Duration::from_millis(550)).await;
            min_received_at_ms = action_done_ms + 250;

            let mut after_changed_bits = 0u32;
            let after_art = match self
                .poll_edge_stream_next(&stream_id, last_seq, min_received_at_ms, 3500)
                .await
            {
                Ok(Some(after_frame)) => {
                    last_seq = after_frame.frame_seq;
                    after_changed_bits = after_frame.changed_bits;
                    *frames_observed = after_frame.frame_seq as i32;
                    *frames_skipped_static = after_frame.skipped_static_count as i32;
                    let art = self
                        .store_evidence_image(
                            tenant_id,
                            project_id,
                            run_id,
                            step,
                            "skydive_after",
                            &after_frame.mime_type,
                            &after_frame.image_b64,
                        )
                        .await;
                    pending_frame = Some(after_frame);
                    art
                }
                _ => None,
            };
            if matches!(decision.action.as_str(), "tap" | "input_text") && after_changed_bits == 0 {
                consecutive_zero_change_steps = consecutive_zero_change_steps.saturating_add(1);
            } else {
                consecutive_zero_change_steps = 0;
            }

            self.record_step(
                tenant_id,
                project_id,
                run_id,
                step,
                DeviceAgentMode::RealtimeStream,
                &decision,
                receipt_ok,
                &receipt_summary,
                Some(&frame.dhash_hex),
                frame.changed_bits as i32,
                ui_nodes_count,
                before_art.as_deref(),
                after_art.as_deref(),
                t0.elapsed().as_millis() as i32,
            )
            .await;

            let thought_brief: String = decision.thought.chars().take(60).collect();
            history.push(format!(
                "步骤 {} (Skydive frame #{}, Δbits={}, ui_nodes={}): action={}, ref={:?}, key={:?}, url={:?}, xy=({:?},{:?}) -> ok={}, 回执={} | 意图={}",
                step,
                frame.frame_seq,
                frame.changed_bits,
                ui_nodes_count,
                decision.action,
                decision.ref_id,
                decision.key,
                decision.url,
                decision.x,
                decision.y,
                receipt_ok,
                receipt_summary,
                thought_brief
            ));
        }

        Ok((
            "completed".to_string(),
            format!(
                "Skydive 实时流模式已完成全部 {} 步驱动验证（累计观测 {} 关键帧，边缘 dHash 去重跳过 {} 静态帧）",
                req.max_steps, *frames_observed, *frames_skipped_static
            ),
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn dispatch_decision_action(
        &self,
        tenant_id: &str,
        project_id: &str,
        run_id: &str,
        step: u8,
        lease: &crate::modules::edge::leases::DeviceLeaseDto,
        device_id: &str,
        platform: &str,
        edge_ref: Option<&str>,
        decision: &VlmAgentDecision,
    ) -> Result<(bool, String), String> {
        if decision.action == "input_text" && decision.text.as_deref().is_some_and(|text| text.contains("{{CRED:")) {
            return Ok((false, "当前设备通道不支持可信目标绑定的凭据输入".to_owned()));
        }
        let scope = TenantScope::with_project(tenant_id, project_id);
        let call_uid = format!("agt_{run_id}_{step}");
        let journal_uid = call_uid.clone();
        let lease_id = lease.lease_id.clone();
        let lease_epoch = lease.lease_epoch;
        let (tenant, project, run, action, actor) = (
            tenant_id.to_owned(), project_id.to_owned(), run_id.to_owned(),
            decision.action.clone(), lease.holder_user_id.clone(),
        );
        run_in_tenant_tx(&self.pool, &scope, move |tx| Box::pin(async move {
            Self::authorize_active_run_tx(tx, &tenant, &project, &actor, &run, &lease_id, lease_epoch).await?;
            let inserted = sqlx::query(
                "INSERT INTO device_agent_action_journal
                    (tenant_id, project_id, run_id, step_index, action_type, state, call_uid, lease_id, lease_epoch)
                 SELECT $1,$2,$3,$4,$5,'dispatching',$6,$7,$8
                 WHERE NOT EXISTS (SELECT 1 FROM device_agent_action_journal
                                   WHERE tenant_id=$1 AND run_id=$3 AND state IN ('dispatching','outcome_unknown'))
                 ON CONFLICT DO NOTHING",
            ).bind(tenant).bind(project).bind(run).bind(i32::from(step)).bind(action)
                .bind(journal_uid).bind(lease_id).bind(lease_epoch)
                .execute(&mut **tx).await?.rows_affected();
            if inserted != 1 {
                return Err(AppError::Conflict("设备动作已登记或存在待核对动作，拒绝重放".into()));
            }
            Ok(())
        })).await.map_err(|err| err.to_string())?;
        let receipt = self.send_decision_action(
            tenant_id, &call_uid, lease, device_id, platform, edge_ref, decision,
        ).await;
        let state = match &receipt {
            Ok((true, _)) => "acknowledged",
            Ok((false, _)) => "rejected",
            Err(_) => "outcome_unknown",
        };
        let tenant = tenant_id.to_owned();
        let run = run_id.to_owned();
        run_in_tenant_tx(&self.pool, &scope, move |tx| Box::pin(async move {
            let changed = sqlx::query(
                "UPDATE device_agent_action_journal SET state=$4, updated_at=clock_timestamp()
                 WHERE tenant_id=$1 AND run_id=$2 AND step_index=$3 AND state='dispatching'",
            ).bind(tenant).bind(run).bind(i32::from(step)).bind(state)
                .execute(&mut **tx).await?.rows_affected();
            if changed != 1 {
                return Err(AppError::Conflict("设备动作已进入对账，未提交迟到回执".into()));
            }
            Ok(())
        })).await.map_err(|err| err.to_string())?;
        receipt
    }

    pub(super) async fn authorize_active_run(
        &self, tenant: &str, project: &str, run: &str, lease: &crate::modules::edge::leases::DeviceLeaseDto,
    ) -> Result<(), String> {
        let scope = TenantScope::with_project(tenant, project);
        let (tenant, project, run) = (tenant.to_owned(), project.to_owned(), run.to_owned());
        let (user, lease_id, epoch) = (lease.holder_user_id.clone(), lease.lease_id.clone(), lease.lease_epoch);
        run_in_tenant_tx(&self.pool, &scope, move |tx| Box::pin(async move {
            Self::authorize_active_run_tx(tx, &tenant, &project, &user, &run, &lease_id, epoch).await
        })).await.map_err(|_| "设备运行已失去采集或执行授权".to_owned())
    }

    async fn authorize_active_run_tx(
        tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
        tenant: &str, project: &str, user: &str, run: &str, lease_id: &str, epoch: i64,
    ) -> Result<(), AppError> {
        let authz = AuthzService::authorize_user_in_project_tx(tx, tenant, project, user).await?;
        authz.require_action(PermissionKey::TestRun)?;
        authz.require_action(PermissionKey::TestRead)?;
        let active: Option<String> = sqlx::query_scalar(
            "SELECT r.id FROM device_agent_runs r
             JOIN device_control_leases l ON l.tenant_id=r.tenant_id AND l.project_id=r.project_id
               AND l.device_id=r.device_id AND l.id=r.control_lease_id AND l.lease_epoch=r.control_lease_epoch
               AND l.holder_user_id=r.owner_user_id AND l.purpose='test_execution'
             JOIN devices d ON d.tenant_id=r.tenant_id AND d.id=r.device_id
               AND d.binding_generation=l.binding_generation AND d.edge_agent_id=l.edge_agent_id
             WHERE r.tenant_id=$1 AND r.project_id=$2 AND r.id=$3 AND r.owner_user_id=$4
               AND r.status='running' AND r.cancel_requested_at IS NULL
               AND r.execution_deadline_at > clock_timestamp()
               AND l.id=$5 AND l.lease_epoch=$6 AND l.state='active' AND l.expires_at > clock_timestamp()
               AND d.registry_state='registered'
               AND ($7 OR d.owner_user_id=$4)
               AND (d.owner_user_id=$4 OR d.visibility_scope='tenant'
                    OR (d.visibility_scope='project' AND d.project_id=$2))
               AND EXISTS (SELECT 1 FROM users u WHERE u.id=r.owner_user_id AND u.status='active')
               AND (r.agent_id IS NULL OR EXISTS (
                   SELECT 1 FROM agents a
                   WHERE a.tenant_id=r.tenant_id AND a.id=r.agent_id AND a.enabled
                     AND (a.project_id IS NULL OR a.project_id=r.project_id)
                     AND (a.visibility_scope IN ('project','tenant') OR a.is_builtin OR a.created_by=r.owner_user_id)))
             FOR UPDATE OF r, l",
        ).bind(tenant).bind(project).bind(run).bind(user).bind(lease_id).bind(epoch)
            .bind(authz.has_action(PermissionKey::DeviceTakeover))
            .fetch_optional(&mut **tx).await?;
        if active.is_none() {
            return Err(AppError::Conflict("设备运行已失去执行权".into()));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_decision_action(
        &self,
        tenant_id: &str,
        call_uid: &str,
        lease: &crate::modules::edge::leases::DeviceLeaseDto,
        device_id: &str,
        platform: &str,
        edge_ref: Option<&str>,
        decision: &VlmAgentDecision,
    ) -> Result<(bool, String), String> {
        if decision.action == "wait" {
            let ms = decision.wait_ms.unwrap_or(600).clamp(100, 5000);
            tokio::time::sleep(Duration::from_millis(u64::from(ms))).await;
            return Ok((true, format!("云端等待画面稳定 {ms}ms")));
        }

        if decision.action == "input_text" {
            let mut prefix = String::new();
            if let (Some(x), Some(y)) = (decision.x, decision.y) {
                let focus_receipt = self
                    .call_edge_control(
                        tenant_id,
                        &format!("{call_uid}_focus"),
                        &lease.edge_agent_id,
                        device_id,
                        lease.binding_generation,
                        &lease.lease_id,
                        lease.lease_epoch,
                        ViewportControlAction::ManualPointer {
                            kind: "tap".to_string(),
                            from_x: x,
                            from_y: y,
                            to_x: None,
                            to_y: None,
                            duration_ms: None,
                        },
                        platform,
                        edge_ref,
                    )
                    .await?;
                if !focus_receipt.ok {
                    return Ok((false, format!("聚焦输入框失败：{}", focus_receipt.summary)));
                }
                prefix = format!("已先点击聚焦({:.3},{:.3}) → ", x, y);
                tokio::time::sleep(Duration::from_millis(180)).await;
            }

            let receipt = self
                .call_edge_control(
                    tenant_id,
                    call_uid,
                    &lease.edge_agent_id,
                    device_id,
                    lease.binding_generation,
                    &lease.lease_id,
                    lease.lease_epoch,
                    ViewportControlAction::ManualInputText {
                        text: decision.text.clone().unwrap_or_default(),
                        submit: decision.submit.unwrap_or(false),
                        clear_first: decision.clear_first.unwrap_or(false),
                    },
                    platform,
                    edge_ref,
                )
                .await?;
            let safe_summary = format!("{prefix}{}", receipt.summary);
            return Ok((receipt.ok, safe_summary));
        }

        let cmd = match decision.action.as_str() {
            "tap" => ViewportControlAction::ManualPointer {
                kind: "tap".to_string(),
                from_x: decision.x.unwrap_or(0.5),
                from_y: decision.y.unwrap_or(0.5),
                to_x: None,
                to_y: None,
                duration_ms: None,
            },
            "swipe" => ViewportControlAction::ManualPointer {
                kind: "swipe".to_string(),
                from_x: decision.x.unwrap_or(0.5),
                from_y: decision.y.unwrap_or(0.7),
                to_x: Some(decision.to_x.unwrap_or(0.5)),
                to_y: Some(decision.to_y.unwrap_or(0.3)),
                duration_ms: Some(280),
            },
            "key" => ViewportControlAction::ManualKey {
                key: decision.key.clone().unwrap_or_else(|| "back".to_string()),
            },
            "navigate_url" => ViewportControlAction::NavigateUrl {
                url: decision.url.clone().unwrap_or_default(),
                reuse_single_tab: true,
            },
            other => return Err(format!("unexpected action '{other}'")),
        };

        let receipt = self
            .call_edge_control(
                tenant_id,
                call_uid,
                &lease.edge_agent_id,
                device_id,
                lease.binding_generation,
                &lease.lease_id,
                lease.lease_epoch,
                cmd,
                platform,
                edge_ref,
            )
            .await?;
        Ok((receipt.ok, receipt.summary))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn call_edge_observe(
        &self,
        tenant_id: &str,
        edge_agent_id: &str,
        device_id: &str,
        mode: &str,
        include_ui_tree: bool,
        max_width: u32,
        platform: &str,
        edge_ref: Option<&str>,
    ) -> Result<InternalEdgeObservationDto, String> {
        let url = format!(
            "{}/internal/v1/edge/observe",
            self.config.tunnel_internal_url.trim_end_matches('/')
        );
        let resp = self
            .http
            .post(&url)
            .header(
                "x-internal-gateway-secret",
                self.config.internal_gateway_secret(),
            )
            .json(&json!({
                "tenant_id": tenant_id,
                "edge_agent_id": edge_agent_id,
                "device_id": device_id,
                "mode": mode,
                "include_ui_tree": include_ui_tree,
                "max_width": max_width,
                "platform": platform,
                "edge_ref": edge_ref,
            }))
            .send()
            .await
            .map_err(|e| format!("tunnel observe call failed: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("tunnel observe returned HTTP {status}: {text}"));
        }
        let env: ApiEnvelope<InternalEdgeObservationDto> = resp
            .json()
            .await
            .map_err(|e| format!("invalid observe json: {e}"))?;
        Ok(env.data)
    }

    #[allow(clippy::too_many_arguments)]
    async fn call_edge_control(
        &self,
        tenant_id: &str,
        call_uid: &str,
        edge_agent_id: &str,
        device_id: &str,
        binding_generation: i64,
        lease_id: &str,
        lease_epoch: i64,
        command: ViewportControlAction,
        platform: &str,
        edge_ref: Option<&str>,
    ) -> Result<InternalEdgeControlReceiptDto, String> {
        let url = format!(
            "{}/internal/v1/edge/control",
            self.config.tunnel_internal_url.trim_end_matches('/')
        );
        let resp = self
            .http
            .post(&url)
            .header(
                "x-internal-gateway-secret",
                self.config.internal_gateway_secret(),
            )
            .json(&json!({
                "tenant_id": tenant_id,
                "edge_agent_id": edge_agent_id,
                "device_id": device_id,
                "call_uid": call_uid,
                "binding_generation": binding_generation,
                "lease_id": lease_id,
                "lease_epoch": lease_epoch,
                "command": command,
                "platform": platform,
                "edge_ref": edge_ref,
            }))
            .send()
            .await
            .map_err(|e| format!("tunnel control call failed: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("tunnel control returned HTTP {status}: {text}"));
        }
        let env: ApiEnvelope<InternalEdgeControlReceiptDto> = resp
            .json()
            .await
            .map_err(|e| format!("invalid control receipt json: {e}"))?;
        Ok(env.data)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn start_edge_stream(
        &self,
        tenant_id: &str,
        edge_agent_id: &str,
        device_id: &str,
        target_fps: u8,
        dhash_threshold: u8,
        max_width: u32,
        platform: &str,
        edge_ref: Option<&str>,
    ) -> Result<String, String> {
        let url = format!(
            "{}/internal/v1/edge/stream/start",
            self.config.tunnel_internal_url.trim_end_matches('/')
        );
        let resp = self
            .http
            .post(&url)
            .header(
                "x-internal-gateway-secret",
                self.config.internal_gateway_secret(),
            )
            .json(&json!({
                "tenant_id": tenant_id,
                "edge_agent_id": edge_agent_id,
                "device_id": device_id,
                "target_fps": target_fps,
                "dhash_threshold": dhash_threshold,
                "max_width": max_width,
                "platform": platform,
                "edge_ref": edge_ref,
            }))
            .send()
            .await
            .map_err(|e| format!("tunnel stream start failed: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("tunnel stream start HTTP {status}: {text}"));
        }
        let env: ApiEnvelope<StreamStartData> = resp
            .json()
            .await
            .map_err(|e| format!("invalid stream start json: {e}"))?;
        Ok(env.data.stream_id)
    }

    pub(super) async fn poll_edge_stream_next(
        &self,
        stream_id: &str,
        after_seq: u64,
        min_received_at_ms: i64,
        timeout_ms: u64,
    ) -> Result<Option<InternalSkydiveFrameDto>, String> {
        let url = format!(
            "{}/internal/v1/edge/stream/{}/next?after_seq={}&min_received_at_ms={}&timeout_ms={}",
            self.config.tunnel_internal_url.trim_end_matches('/'),
            stream_id,
            after_seq,
            min_received_at_ms,
            timeout_ms
        );
        let resp = self
            .http
            .get(&url)
            .header(
                "x-internal-gateway-secret",
                self.config.internal_gateway_secret(),
            )
            .send()
            .await
            .map_err(|e| format!("tunnel stream poll failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("tunnel stream poll HTTP {}", resp.status()));
        }
        let env: ApiEnvelope<Option<InternalSkydiveFrameDto>> = resp
            .json()
            .await
            .map_err(|e| format!("invalid stream frame json: {e}"))?;
        Ok(env.data)
    }

    pub(super) async fn stop_edge_stream(&self, stream_id: &str) -> Result<(), String> {
        let url = format!(
            "{}/internal/v1/edge/stream/{}/stop",
            self.config.tunnel_internal_url.trim_end_matches('/'),
            stream_id
        );
        let _ = self
            .http
            .post(&url)
            .header(
                "x-internal-gateway-secret",
                self.config.internal_gateway_secret(),
            )
            .send()
            .await;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn store_evidence_image(
        &self,
        tenant_id: &str,
        project_id: &str,
        run_id: &str,
        step_index: u8,
        kind: &str,
        mime_type: &str,
        image_b64: &str,
    ) -> Option<String> {
        let bytes = STANDARD.decode(image_b64).ok()?;
        if bytes.is_empty() {
            return None;
        }
        let ext = if mime_type.contains("png") {
            "png"
        } else {
            "jpg"
        };
        let art_id = format!("dart_{}", ulid::Ulid::generate());
        let key = format!(
            "tenants/{tenant_id}/projects/{project_id}/device-agent/{run_id}/step-{step_index}-{kind}.{ext}"
        );
        let file_name = format!("step-{step_index}-{kind}.{ext}");
        let sha = sha256_hex(&hex::encode(&bytes));
        let size = bytes.len() as i64;
        self.storage.put_object(&key, bytes, mime_type).await.ok()?;

        let scope = TenantScope::with_project(tenant_id.to_string(), project_id.to_string());
        let tid = tenant_id.to_string();
        let pid = project_id.to_string();
        let rid = run_id.to_string();
        let aid = art_id.clone();
        let key_db = key;
        let ct = mime_type.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "INSERT INTO device_agent_artifacts
                        (id, tenant_id, project_id, run_id, object_key, content_type, size_bytes, sha256, artifact_kind, file_name)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'screenshot', $9)",
                )
                .bind(&aid)
                .bind(&tid)
                .bind(&pid)
                .bind(&rid)
                .bind(&key_db)
                .bind(&ct)
                .bind(size)
                .bind(&sha)
                .bind(&file_name)
                .execute(&mut **tx)
                .await?;
                Ok(())
            })
        })
        .await
        .ok()?;
        Some(art_id)
    }

    #[allow(clippy::too_many_arguments)]
    async fn store_evidence_file(
        &self,
        tenant_id: &str,
        project_id: &str,
        run_id: &str,
        artifact_kind: &str,
        file_name: &str,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> Option<Value> {
        if bytes.is_empty() {
            return None;
        }
        let art_id = format!("dart_{}", ulid::Ulid::generate());
        let key = format!(
            "tenants/{tenant_id}/projects/{project_id}/device-agent/{run_id}/{file_name}"
        );
        let sha = sha256_hex(&hex::encode(&bytes));
        let size = bytes.len() as i64;
        self.storage.put_object(&key, bytes, content_type).await.ok()?;

        let scope = TenantScope::with_project(tenant_id.to_string(), project_id.to_string());
        let tid = tenant_id.to_string();
        let pid = project_id.to_string();
        let rid = run_id.to_string();
        let aid = art_id.clone();
        let key_db = key;
        let ct = content_type.to_string();
        let kind_db = artifact_kind.to_string();
        let fname_db = file_name.to_string();
        let sha_db = sha.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "INSERT INTO device_agent_artifacts
                        (id, tenant_id, project_id, run_id, object_key, content_type, size_bytes, sha256, artifact_kind, file_name)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
                )
                .bind(&aid)
                .bind(&tid)
                .bind(&pid)
                .bind(&rid)
                .bind(&key_db)
                .bind(&ct)
                .bind(size)
                .bind(&sha_db)
                .bind(&kind_db)
                .bind(&fname_db)
                .execute(&mut **tx)
                .await?;
                Ok(())
            })
        })
        .await
        .ok()?;

        Some(json!({
            "artifact_id": art_id,
            "artifact_kind": artifact_kind,
            "file_name": file_name,
            "content_type": content_type,
            "size_bytes": size,
            "sha256": sha
        }))
    }

    async fn archive_run_evidence_files(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        project_id: &str,
        run_id: &str,
        engine_label: &str,
        compactions_triggered: usize,
    ) -> Option<ArchivedDossierMeta> {
        let dto = self.get_run(actor, project_id, run_id).await.ok()?;
        let steps = dto.steps.as_deref().unwrap_or(&[]);
        let total_steps = steps.len();
        let passed_steps = steps.iter().filter(|s| s.receipt_ok).count();
        let failed_steps = total_steps.saturating_sub(passed_steps);
        let total_duration_ms: i64 = steps.iter().map(|s| i64::from(s.duration_ms)).sum();

        let json_bytes = serde_json::to_vec_pretty(&json!({
            "schema_version": "ai-workbench.evidence-dossier.v1",
            "archived_at": self.clock.now().to_rfc3339(),
            "engine": engine_label,
            "compactions_triggered": compactions_triggered,
            "run": dto
        }))
        .unwrap_or_else(|_| b"{}".to_vec());
        let md_bytes = render_evidence_markdown(&dto).into_bytes();

        let mut proof_files = Vec::new();
        let mut json_sha256 = None;
        if let Some(f) = self
            .store_evidence_file(
                tenant_id,
                project_id,
                run_id,
                "evidence_json",
                &format!("evidence-dossier-{run_id}.json"),
                "application/json; charset=utf-8",
                json_bytes,
            )
            .await
        {
            json_sha256 = f.get("sha256").and_then(Value::as_str).map(str::to_string);
            proof_files.push(f);
        }
        if let Some(f) = self
            .store_evidence_file(
                tenant_id,
                project_id,
                run_id,
                "report_markdown",
                &format!("test-report-{run_id}.md"),
                "text/markdown; charset=utf-8",
                md_bytes,
            )
            .await
        {
            proof_files.push(f);
        }

        let device_label = dto
            .evidence_summary
            .as_ref()
            .and_then(|e| e.pointer("/target_device/device_name"))
            .and_then(Value::as_str)
            .unwrap_or(&dto.device_id)
            .to_string();
        let executor_label = dto
            .evidence_summary
            .as_ref()
            .and_then(|e| e.pointer("/executor/display_name"))
            .and_then(Value::as_str)
            .unwrap_or(&dto.owner_user_id)
            .to_string();

        let patch = json!({
            "metrics": {
                "engine": engine_label,
                "total_steps": total_steps,
                "passed_steps": passed_steps,
                "failed_steps": failed_steps,
                "total_duration_ms": total_duration_ms,
                "compactions_triggered": compactions_triggered
            },
            "proof_files": proof_files
        });
        let scope = TenantScope::with_project(tenant_id.to_string(), project_id.to_string());
        let tid = tenant_id.to_string();
        let pid = project_id.to_string();
        let rid = run_id.to_string();
        let _ = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "UPDATE device_agent_runs
                     SET evidence_summary = COALESCE(evidence_summary, '{}'::jsonb) || $4::jsonb
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&rid)
                .bind(&patch)
                .execute(&mut **tx)
                .await?;
                Ok(())
            })
        })
        .await;

        Some(ArchivedDossierMeta {
            total_steps,
            passed_steps,
            failed_steps,
            total_duration_ms,
            json_sha256,
            device_label,
            executor_label,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn record_step(
        &self,
        tenant_id: &str,
        project_id: &str,
        run_id: &str,
        step_index: u8,
        mode: DeviceAgentMode,
        decision: &VlmAgentDecision,
        receipt_ok: bool,
        receipt_summary: &str,
        dhash_hex: Option<&str>,
        changed_bits: i32,
        ui_nodes_count: i32,
        before_artifact_id: Option<&str>,
        after_artifact_id: Option<&str>,
        duration_ms: i32,
    ) {
        let scope = TenantScope::with_project(tenant_id.to_string(), project_id.to_string());
        let step_id = format!("das_{}", ulid::Ulid::generate());
        let tid = tenant_id.to_string();
        let pid = project_id.to_string();
        let rid = run_id.to_string();
        let mode_s = mode.as_str().to_string();
        let thought = decision.thought.clone();
        let action_type = decision.action.clone();
        let action_payload = serde_json::to_value(decision).unwrap_or_else(|_| json!({}));
        let input_payload = build_step_input_payload(decision, mode);
        let output_payload = build_step_output_payload(
            receipt_ok,
            receipt_summary,
            dhash_hex,
            changed_bits,
            ui_nodes_count,
            duration_ms,
            before_artifact_id,
            after_artifact_id,
        );
        let summary = receipt_summary.to_string();
        let dhash = dhash_hex.map(|s| s.to_string());
        let before_id = before_artifact_id.map(|s| s.to_string());
        let after_id = after_artifact_id.map(|s| s.to_string());

        let _ = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "INSERT INTO device_agent_steps
                        (id, tenant_id, project_id, run_id, step_index, mode, thought, action_type,
                         action_payload, input_payload, output_payload,
                         receipt_ok, receipt_summary, dhash_hex, changed_bits,
                         ui_nodes_count, before_artifact_id, after_artifact_id, duration_ms)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19)",
                )
                .bind(&step_id)
                .bind(&tid)
                .bind(&pid)
                .bind(&rid)
                .bind(i32::from(step_index))
                .bind(&mode_s)
                .bind(&thought)
                .bind(&action_type)
                .bind(&action_payload)
                .bind(&input_payload)
                .bind(&output_payload)
                .bind(receipt_ok)
                .bind(&summary)
                .bind(&dhash)
                .bind(changed_bits)
                .bind(ui_nodes_count)
                .bind(&before_id)
                .bind(&after_id)
                .bind(duration_ms)
                .execute(&mut **tx)
                .await?;
                Ok(())
            })
        })
        .await;
    }

    /// 按“显式绑定模型 -> 租户 vision 默认路由 -> 租户 chat 默认路由 -> 环境变量 LLM_URL”解析有效视觉/对话模型目标。
    /// 若系统显式以 `LLM_CONNECTOR_MODE=stub` 运行，返回 `Ok(None)` 走离线确定性 Stub 规划器。
    async fn resolve_device_llm_target(
        &self,
        scope: &TenantScope,
        tenant_id: &str,
        project_id: &str,
        bound: &BoundAgentProfile,
    ) -> Result<Option<ResolvedDeviceLlmTarget>, AppError> {
        if self.config.llm_connector_mode == crate::config::ConnectorMode::Stub {
            return Ok(None);
        }

        let tid = tenant_id.to_string();
        let pid = project_id.to_string();
        let explicit_id = if bound.model_mode.as_deref() == Some("explicit") {
            bound.primary_model_id.clone()
        } else {
            None
        };
        let is_explicit = bound.model_mode.as_deref() == Some("explicit");
        let cipher = self.cipher.clone();

        let from_db = run_in_tenant_tx(&self.pool, scope, move |tx| {
            Box::pin(async move {
                let candidate_ids: Vec<String> = if let Some(eid) = explicit_id {
                    vec![eid]
                } else {
                    let rt: Option<(Value,)> =
                        sqlx::query_as("SELECT routes FROM llm_routing WHERE tenant_id = $1")
                            .bind(&tid)
                            .fetch_optional(&mut **tx)
                            .await?;
                    let routes = rt
                        .and_then(|(v,)| serde_json::from_value::<Vec<RouteEntry>>(v).ok())
                        .unwrap_or_default();
                    let mut ids = Vec::new();
                    for prof in ["vision"] {
                        if let Some(mid) = routes
                            .iter()
                            .find(|r| r.profile == prof)
                            .and_then(|r| r.primary_model_id.clone())
                        {
                            if !ids.contains(&mid) {
                                ids.push(mid);
                            }
                        }
                    }
                    ids
                };

                for mid in candidate_ids {
                    #[derive(sqlx::FromRow)]
                    struct TargetRow {
                        display_name: String,
                        upstream_model_id: String,
                        provider_type: String,
                        base_url: String,
                        api_key_encrypted: Option<String>,
                        scope: String,
                        project_ids: Value,
                        model_version: i64,
                        provider_version: i64,
                    }
                    let row: Option<TargetRow> = sqlx::query_as(
                        "SELECT m.display_name, m.upstream_model_id, p.provider_type, p.base_url, p.api_key_encrypted,
                                m.scope, m.project_ids, m.config_version AS model_version,
                                p.config_version AS provider_version
                         FROM llm_models m
                         JOIN llm_provider_configs p
                           ON p.tenant_id = m.tenant_id AND p.id = m.provider_id
                         WHERE m.tenant_id = $1 AND m.id = $2
                           AND m.enabled = TRUE AND m.verified_version = m.config_version
                           AND m.capabilities ? 'vision'
                           AND p.enabled = TRUE AND p.revoked_at IS NULL",
                    )
                    .bind(&tid)
                    .bind(&mid)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let Some(r) = row else {
                        continue;
                    };
                    let visible = r.scope == "tenant"
                        || serde_json::from_value::<Vec<String>>(r.project_ids)
                            .unwrap_or_default()
                            .iter()
                            .any(|x| x == &pid);
                    if !visible {
                        continue;
                    }
                    let api_key = match r.api_key_encrypted {
                        Some(enc) => Some(cipher.decrypt(&enc)?),
                        None => None,
                    };
                    return Ok(Some(ResolvedDeviceLlmTarget {
                        provider_type: Some(r.provider_type),
                        base_url: r.base_url,
                        api_key,
                        upstream_model: r.upstream_model_id,
                        display_label: r.display_name,
                        config_pin: Some((mid, r.model_version, r.provider_version)),
                    }));
                }
                Ok(None)
            })
        })
        .await?;

        if from_db.is_some() {
            return Ok(from_db);
        }
        if is_explicit {
            return Err(AppError::BadRequest("绑定的视觉模型未启用、未通过校验或对本项目不可用".into()));
        }

        Ok(self
            .config
            .resolve_llm_live()
            .ok()
            .flatten()
            .map(|c| ResolvedDeviceLlmTarget {
                provider_type: None,
                base_url: c.base_url,
                api_key: Some(c.api_key),
                upstream_model: c.model.clone(),
                display_label: c.model,
                config_pin: None,
            }))
    }
}

/// 将 `public.test_cases` 中的结构化步骤定义（JSON 数组或对象）拼装为云端视觉 Agent 执行指令。
fn synthesize_goal_from_test_case(
    title: &str,
    preconditions: Option<&str>,
    steps_spec: &Value,
) -> String {
    let mut parts = vec![format!("执行云端测试用例「{title}」")];
    if let Some(pre) = preconditions.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("前置条件：{pre}"));
    }
    if let Some(arr) = steps_spec.as_array() {
        let lines: Vec<String> = arr
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                if let Some(s) = item.as_str() {
                    Some(format!("{}) {}", idx + 1, s.trim()))
                } else if let Some(obj) = item.as_object() {
                    let action = obj
                        .get("detail")
                        .or_else(|| obj.get("action"))
                        .or_else(|| obj.get("step"))
                        .or_else(|| obj.get("description"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let expect = obj
                        .get("expected")
                        .or_else(|| obj.get("assertion"))
                        .or_else(|| obj.get("expected_result"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if action.is_empty() && expect.is_empty() {
                        None
                    } else if expect.is_empty() {
                        Some(format!("{}) {}", idx + 1, action.trim()))
                    } else {
                        Some(format!("{}) {}（预期：{}）", idx + 1, action.trim(), expect.trim()))
                    }
                } else {
                    None
                }
            })
            .collect();
        if !lines.is_empty() {
            parts.push(format!("步骤：{}", lines.join("；")));
        }
    } else if let Some(s) = steps_spec
        .get("goal")
        .or_else(|| steps_spec.get("summary"))
        .and_then(Value::as_str)
    {
        parts.push(s.trim().to_string());
    } else if let Some(s) = steps_spec.as_str() {
        parts.push(s.trim().to_string());
    }
    parts.push("全部步骤验证通过后请输出 assert_done 并逐项汇总结果。".to_string());
    parts.join("。")
}

fn frozen_assertions(steps: &Value) -> Vec<Value> {
    steps.as_array().into_iter().flatten().enumerate().filter_map(|(index, step)| {
        let expected = ["expected", "assertion", "expected_result"]
            .iter()
            .find_map(|field| step.get(*field).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty()))?;
        Some(json!({
            "id": format!("step-{}", index + 1),
            "step_index": index + 1,
            "expected": expected,
            "verification": "unverified"
        }))
    }).collect()
}
