use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::{DateTime, Utc};
use serde::Deserialize;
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
use crate::modules::audit::{append_audit_log, NewAuditEntry};
use crate::modules::authz::domain::PermissionKey;
use crate::modules::authz::service::AuthzService;
use crate::modules::device_agent::domain::{
    validate_start_request, BatchRunDispatchDto, BatchRunErrorDto, BudgetCheck,
    CreateDeviceTestCaseRequest, CreateTestCredentialRequest, DeviceAgentMode, DeviceAgentRunDto,
    DeviceAgentStepDto, DeviceTestCaseDto, RunBudgetGuard, StartBatchDeviceAgentRunRequest,
    StartDeviceAgentRunRequest, TestCredentialDto, VlmAgentDecision,
};
use crate::modules::device_agent::planner::{DeviceAgentPlanner, PlannerContext};
use crate::modules::edge::leases::{AcquireLeaseRequest, DeviceLeaseService};
use crate::modules::identity::domain::{sha256_hex, ActorContext};
use crate::modules::memories::service::MemoryService;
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

#[derive(Debug, Clone, Default)]
struct BoundAgentProfile {
    agent_id: Option<String>,
    agent_name: Option<String>,
    system_prompt: Option<String>,
    skills_context: Option<String>,
    long_term_memory_context: Option<String>,
    temperature: Option<f32>,
    test_case_id: Option<String>,
    test_case_title: Option<String>,
    /// 仅在云端内存驻留的加密凭据解密映射（cred_id -> (username, plaintext_password)），严禁进入日志/模型上下文/DB。
    credential_secrets: HashMap<String, (String, String)>,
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
    cipher: SecretCipher,
    http: reqwest::Client,
    active_cancels: Arc<RwLock<HashMap<String, watch::Sender<bool>>>>,
}

impl DeviceAgentService {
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
            cipher,
            http,
            active_cancels: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn with_memories(mut self, memories: MemoryService) -> Self {
        self.memories = Some(memories);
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
                        reason: "单次批量调度上限为 20 个并发任务".to_string(),
                    });
                    continue;
                }
                dispatched += 1;
                let single = StartDeviceAgentRunRequest {
                    device_id: device_id.clone(),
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
                    owner_user_id: Option<String>,
                    visibility_scope: String,
                    title: String,
                    platform: String,
                    preconditions: Option<String>,
                    steps_spec: Value,
                    tags: Value,
                    updated_at: DateTime<Utc>,
                }
                let rows: Vec<Row> = sqlx::query_as(
                    "SELECT id, project_id, owner_user_id, visibility_scope, title, platform,
                            preconditions, steps_spec, tags, updated_at
                     FROM test_cases
                     WHERE tenant_id = $1 AND project_id = $2
                       AND (visibility_scope = 'project' OR owner_user_id = $3)
                     ORDER BY updated_at DESC
                     LIMIT 60",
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
                        owner_user_id: r.owner_user_id,
                        visibility_scope: r.visibility_scope,
                        title: r.title,
                        platform: r.platform,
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
            owner_user_id: Some(user.user_id.clone()),
            visibility_scope: vis,
            title,
            platform,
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
        req: StartDeviceAgentRunRequest,
    ) -> Result<DeviceAgentRunDto, AppError> {
        validate_start_request(&req)?;
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRun)?;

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
                let (aname, aprompt, atemp, askills): (String, String, f32, Option<String>) =
                    run_in_tenant_tx(&self.pool, &scope, move |tx| {
                        Box::pin(async move {
                            let row: Option<(String, String, f32, Value)> = sqlx::query_as(
                                "SELECT name, system_prompt, temperature, bound_skill_ids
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
                            let Some((name, prompt, temp, skill_ids_val)) = row else {
                                return Err(AppError::NotFound);
                            };
                            let skill_ids: Vec<String> =
                                serde_json::from_value(skill_ids_val).unwrap_or_default();
                            let skills_ctx = if skill_ids.is_empty() {
                                None
                            } else {
                                let srows: Vec<(String, String)> = sqlx::query_as(
                                    "SELECT name, content_md FROM skills
                                     WHERE tenant_id = $1 AND enabled = TRUE AND id = ANY($2)
                                       AND (visibility_scope IN ('project', 'tenant') OR owner_user_id = $3)",
                                )
                                .bind(&tid)
                                .bind(&skill_ids)
                                .bind(&uid)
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
                            Ok((name, prompt, temp, skills_ctx))
                        })
                    })
                    .await?;
                bound.agent_id = Some(aid);
                bound.agent_name = Some(aname);
                bound.system_prompt = Some(aprompt);
                bound.temperature = Some(atemp);
                bound.skills_context = askills;
            }
        }

        let mut effective_goal = req.goal.trim().to_string();
        if let Some(ref tcid_raw) = req.test_case_id {
            let tcid = tcid_raw.trim().to_string();
            if !tcid.is_empty() {
                let tid = authz.tenant_id.clone();
                let pid = authz.project_id.clone();
                let uid = user.user_id.clone();
                let tcid_q = tcid.clone();
                let (ctitle, cpre, csteps): (String, Option<String>, Value) =
                    run_in_tenant_tx(&self.pool, &scope, move |tx| {
                        Box::pin(async move {
                            let row: Option<(String, Option<String>, Value)> = sqlx::query_as(
                                "SELECT title, preconditions, steps_spec
                                 FROM test_cases
                                 WHERE tenant_id = $1 AND project_id = $2 AND id = $3
                                   AND (visibility_scope = 'project' OR owner_user_id = $4)",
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
                bound.test_case_title = Some(ctitle.clone());
                if effective_goal.is_empty() {
                    effective_goal = synthesize_goal_from_test_case(&ctitle, cpre.as_deref(), &csteps);
                }
            }
        }

        // 加载本次授权挂载的加密测试账号凭据：仅将安全占位符注入 Agent 提示词，明文仅驻留云端内存供物理下发瞬间替换
        if !req.credential_ids.is_empty() {
            let tid = authz.tenant_id.clone();
            let pid = authz.project_id.clone();
            let uid = user.user_id.clone();
            let cred_ids = req.credential_ids.clone();
            #[derive(sqlx::FromRow)]
            struct CredRow {
                id: String,
                label: String,
                target_scope: String,
                username: String,
                password_encrypted: String,
                notes: String,
            }
            let creds: Vec<CredRow> = run_in_tenant_tx(&self.pool, &scope, move |tx| {
                Box::pin(async move {
                    let rows: Vec<CredRow> = sqlx::query_as(
                        "SELECT id, label, target_scope, username, password_encrypted, notes
                         FROM project_test_credentials
                         WHERE tenant_id = $1 AND project_id = $2 AND id = ANY($3)
                           AND (visibility_scope = 'project' OR owner_user_id = $4)",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&cred_ids)
                    .bind(&uid)
                    .fetch_all(&mut **tx)
                    .await?;
                    Ok(rows)
                })
            })
            .await?;

            if !creds.is_empty() {
                let mut cred_lines = vec![
                    "【已授权加密测试账号（云端安全代填协议，严禁猜测明文密码）】".to_string(),
                    "当界面需要输入账号或密码登录时，请直接在 input_text 的 text 字段中输出下方占位符，云端安全网关将在物理输入瞬间解密替换，且绝不向日志与模型暴露明文：".to_string(),
                ];
                for c in creds {
                    if let Ok(plain_pwd) = self.cipher.decrypt(&c.password_encrypted) {
                        let user_hint: String = c.username.chars().take(3).collect();
                        cred_lines.push(format!(
                            "- 账号标签「{}」(适用目标: {} | 备注: {}): 用户名占位符=`{{{{CRED:{}:username}}}}`(前缀提示 {}***), 密码占位符=`{{{{CRED:{}:password}}}}`",
                            c.label,
                            if c.target_scope.is_empty() { "当前被测应用" } else { &c.target_scope },
                            if c.notes.is_empty() { "无" } else { &c.notes },
                            c.id,
                            user_hint,
                            c.id
                        ));
                        bound
                            .credential_secrets
                            .insert(c.id, (c.username, plain_pwd));
                    }
                }
                let block = cred_lines.join("\n");
                bound.skills_context = Some(match bound.skills_context.take() {
                    Some(prev) if !prev.trim().is_empty() => format!("{prev}\n\n{block}"),
                    _ => block,
                });
            }
        }

        // 1. 先申请独占控制租约（自动复核设备可见性、device.takeover/机主权限、无冲突租约并获取绑定代）
        let lease_res = self
            .leases
            .acquire_lease(
                actor,
                project_id,
                &req.device_id,
                AcquireLeaseRequest {
                    duration_minutes: 15,
                },
            )
            .await?;
        let lease = lease_res.lease;

        // 2. 读取设备平台与 edge_ref 路由元数据
        let tid = authz.tenant_id.clone();
        let did = req.device_id.clone();
        let (platform, edge_ref): (String, Option<String>) =
            run_in_tenant_tx(&self.pool, &scope, move |tx| {
                Box::pin(async move {
                    let row: Option<(String, Option<String>)> = sqlx::query_as(
                        "SELECT d.platform,
                                (SELECT o.edge_ref FROM edge_device_observations o
                                 WHERE o.tenant_id = d.tenant_id AND o.edge_agent_id = d.edge_agent_id
                                   AND o.device_uid = d.device_uid
                                 ORDER BY o.seen_at DESC LIMIT 1) AS edge_ref
                         FROM devices d
                         WHERE d.tenant_id = $1 AND d.id = $2",
                    )
                    .bind(&tid)
                    .bind(&did)
                    .fetch_optional(&mut **tx)
                    .await?;
                    row.ok_or(AppError::NotFound)
                })
            })
            .await?;

        // 3. 持久化 device_agent_runs（默认私有 visibility_scope='private'，严格遵循 12 专册）
        let run_id = format!("dar_{}", ulid::Ulid::generate());
        let now = self.clock.now();
        let model_name = self.planner.model_label();
        let tid_ins = authz.tenant_id.clone();
        let pid_ins = authz.project_id.clone();
        let uid_ins = user.user_id.clone();
        let run_id_ins = run_id.clone();
        let dev_id_ins = req.device_id.clone();
        let edge_id_ins = lease.edge_agent_id.clone();
        let mode_str = req.mode.as_str().to_string();
        let goal_trimmed = effective_goal.clone();
        let max_steps_i32 = i32::from(req.max_steps);
        let model_ins = model_name.clone();
        let lease_id_ins = lease.lease_id.clone();
        let aid_ins = bound.agent_id.clone();
        let aname_ins = bound.agent_name.clone();
        let tcid_ins = bound.test_case_id.clone();
        let tctitle_ins = bound.test_case_title.clone();
        let prd_id_ins = req.prd_document_id.clone();
        let cred_ids_ins = json!(req.credential_ids);

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "INSERT INTO device_agent_runs
                        (id, tenant_id, project_id, device_id, edge_agent_id, owner_user_id,
                         visibility_scope, agent_id, agent_name, test_case_id, test_case_title,
                         prd_document_id, credential_ids,
                         mode, goal, max_steps, status, model_name,
                         started_at, created_at, updated_at)
                     VALUES ($1, $2, $3, $4, $5, $6, 'private', $7, $8, $9, $10, $11, $12, $13, $14, $15, 'running', $16, $17, $17, $17)",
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
                .bind(&mode_str)
                .bind(&goal_trimmed)
                .bind(max_steps_i32)
                .bind(&model_ins)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid_ins,
                        project_id: Some(&pid_ins),
                        actor_id: &uid_ins,
                        actor_type: "user",
                        action: "device_agent.run.started",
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
                            "model": model_ins,
                            "lease_id": lease_id_ins
                        }),
                        client_ip: None,
                    },
                )
                .await?;
                Ok(())
            })
        })
        .await?;

        let (cancel_tx, cancel_rx) = watch::channel(false);
        self.active_cancels
            .write()
            .await
            .insert(run_id.clone(), cancel_tx);

        // 4. 在云端后台 Tokio 任务启动闭环推理与真机驱动（结束后强制释放独占租约与 Skydive 流）
        let svc = self.clone();
        let actor_bg = actor.clone();
        let tid_bg = authz.tenant_id.clone();
        let pid_bg = authz.project_id.clone();
        let uid_bg = user.user_id.clone();
        let run_id_bg = run_id.clone();
        let mut req_bg = req.clone();
        req_bg.goal = effective_goal.clone();
        let lease_bg = lease.clone();
        let plat_bg = platform.clone();
        let eref_bg = edge_ref.clone();
        let bound_bg = bound.clone();

        tokio::spawn(async move {
            svc.execute_run_loop(
                actor_bg, tid_bg, pid_bg, uid_bg, run_id_bg, req_bg, lease_bg, plat_bg, eref_bg,
                bound_bg, cancel_rx,
            )
            .await;
        });

        Ok(DeviceAgentRunDto {
            id: run_id,
            project_id: authz.project_id,
            device_id: req.device_id,
            edge_agent_id: lease.edge_agent_id,
            owner_user_id: user.user_id.clone(),
            visibility_scope: "private".to_string(),
            agent_id: bound.agent_id,
            agent_name: bound.agent_name,
            test_case_id: bound.test_case_id,
            test_case_title: bound.test_case_title,
            mode: req.mode.as_str().to_string(),
            goal: effective_goal,
            max_steps: max_steps_i32,
            status: "running".to_string(),
            verdict: None,
            model_name: Some(model_name),
            stream_frames_observed: 0,
            stream_frames_skipped_static: 0,
            started_at: now,
            finished_at: None,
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
                }
                let rows: Vec<Row> = sqlx::query_as(
                    "SELECT id, project_id, device_id, edge_agent_id, owner_user_id,
                            visibility_scope, agent_id, agent_name, test_case_id, test_case_title,
                            mode, goal, max_steps, status, verdict, model_name,
                            stream_frames_observed, stream_frames_skipped_static,
                            started_at, finished_at
                     FROM device_agent_runs
                     WHERE tenant_id = $1 AND project_id = $2
                       AND (visibility_scope = 'project' OR owner_user_id = $3)
                     ORDER BY created_at DESC
                     LIMIT 30",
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
                        test_case_id: r.test_case_id,
                        test_case_title: r.test_case_title,
                        mode: r.mode,
                        goal: r.goal,
                        max_steps: r.max_steps,
                        status: r.status,
                        verdict: r.verdict,
                        model_name: r.model_name,
                        stream_frames_observed: r.stream_frames_observed,
                        stream_frames_skipped_static: r.stream_frames_skipped_static,
                        started_at: r.started_at,
                        finished_at: r.finished_at,
                        steps: None,
                    })
                    .collect())
            })
        })
        .await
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
                }
                let run: Option<RunRow> = sqlx::query_as(
                    "SELECT id, project_id, device_id, edge_agent_id, owner_user_id,
                            visibility_scope, agent_id, agent_name, test_case_id, test_case_title,
                            mode, goal, max_steps, status, verdict, model_name,
                            stream_frames_observed, stream_frames_skipped_static,
                            started_at, finished_at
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

                let steps = step_rows
                    .into_iter()
                    .map(|s| DeviceAgentStepDto {
                        id: s.id,
                        step_index: s.step_index,
                        mode: s.mode,
                        thought: s.thought,
                        action_type: s.action_type,
                        action_payload: s.action_payload,
                        receipt_ok: s.receipt_ok,
                        receipt_summary: s.receipt_summary,
                        dhash_hex: s.dhash_hex,
                        changed_bits: s.changed_bits,
                        ui_nodes_count: s.ui_nodes_count,
                        before_artifact_id: s.before_artifact_id,
                        after_artifact_id: s.after_artifact_id,
                        duration_ms: s.duration_ms,
                        created_at: s.created_at,
                    })
                    .collect();

                Ok(DeviceAgentRunDto {
                    id: r.id,
                    project_id: r.project_id,
                    device_id: r.device_id,
                    edge_agent_id: r.edge_agent_id,
                    owner_user_id: r.owner_user_id,
                    visibility_scope: r.visibility_scope,
                    agent_id: r.agent_id,
                    agent_name: r.agent_name,
                    test_case_id: r.test_case_id,
                    test_case_title: r.test_case_title,
                    mode: r.mode,
                    goal: r.goal,
                    max_steps: r.max_steps,
                    status: r.status,
                    verdict: r.verdict,
                    model_name: r.model_name,
                    stream_frames_observed: r.stream_frames_observed,
                    stream_frames_skipped_static: r.stream_frames_skipped_static,
                    started_at: r.started_at,
                    finished_at: r.finished_at,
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

        let exists: Option<(String,)> = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query_as(
                    "SELECT id FROM device_agent_runs
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3 AND owner_user_id = $4",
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
        if exists.is_none() {
            return Err(AppError::NotFound);
        }

        if let Some(tx) = self.active_cancels.read().await.get(run_id) {
            let _ = tx.send(true);
        }
        Ok(json!({ "run_id": run_id, "cancel_requested": true }))
    }

    pub async fn download_artifact(
        &self,
        actor: &ActorContext,
        project_id: &str,
        run_id: &str,
        artifact_id: &str,
    ) -> Result<(Vec<u8>, String), AppError> {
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

        let row: Option<(String, String)> = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query_as(
                    "SELECT a.object_key, a.content_type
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

        let Some((object_key, content_type)) = row else {
            return Err(AppError::NotFound);
        };
        let obj = self
            .storage
            .get_object(&object_key, None, None)
            .await
            .map_err(|_| AppError::NotFound)?;
        Ok((obj.bytes, content_type))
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

        let outcome: Result<(String, String), String> = match req.mode {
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
        };

        // 1. 停止 Skydive 边缘实时帧流
        if let Some(ref sid) = active_stream_id {
            let _ = self.stop_edge_stream(sid).await;
        }
        self.active_cancels.write().await.remove(&run_id);

        // 2. 强制归还独占设备租约并触发边缘隐私洗消（无论成功、失败或取消）
        if let Err(err) = self
            .leases
            .release_lease(&actor, &project_id, &req.device_id, false)
            .await
        {
            warn!(run_id = %run_id, device_id = %req.device_id, error = %err, "failed releasing device lease after agent run");
        }

        // 3. 落库终态与审计日志
        let (final_status, verdict) = match outcome {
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

        let _ = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "UPDATE device_agent_runs
                     SET status = $4, verdict = $5,
                         stream_frames_observed = $6, stream_frames_skipped_static = $7,
                         finished_at = $8, updated_at = $8
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&rid)
                .bind(&st_db)
                .bind(&ver_db)
                .bind(frames_observed)
                .bind(frames_skipped_static)
                .bind(finished_at)
                .execute(&mut **tx)
                .await?;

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
                            "status": st_db,
                            "verdict": ver_db,
                            "stream_frames_observed": frames_observed,
                            "stream_frames_skipped_static": frames_skipped_static
                        }),
                        client_ip: None,
                    },
                )
                .await?;
                Ok(())
            })
        })
        .await;

        info!(
            run_id = %run_id,
            mode = req.mode.as_str(),
            status = %final_status,
            recalled_memories = recalled_memory_ids.len(),
            frames_observed,
            frames_skipped_static,
            "cloud device agent run finished"
        );

        // 4. 异步提炼高价值经验写入操作者个人长期记忆（仅在正常通过或失败复盘时触发，绝不阻断主运行收尾）
        if matches!(final_status.as_str(), "passed" | "failed" | "circuit_broken") {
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
                    lease,
                    &req.device_id,
                    platform,
                    edge_ref,
                    &decision,
                    &bound.credential_secrets,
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
                    lease,
                    &req.device_id,
                    platform,
                    edge_ref,
                    &decision,
                    &bound.credential_secrets,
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
    async fn dispatch_decision_action(
        &self,
        tenant_id: &str,
        lease: &crate::modules::edge::leases::DeviceLeaseDto,
        device_id: &str,
        platform: &str,
        edge_ref: Option<&str>,
        decision: &VlmAgentDecision,
        credential_secrets: &HashMap<String, (String, String)>,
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

            let raw_text = decision.text.clone().unwrap_or_default();
            let (resolved_text, used_secret) =
                resolve_credential_placeholders(&raw_text, credential_secrets);

            let receipt = self
                .call_edge_control(
                    tenant_id,
                    &lease.edge_agent_id,
                    device_id,
                    lease.binding_generation,
                    &lease.lease_id,
                    lease.lease_epoch,
                    ViewportControlAction::ManualInputText {
                        text: resolved_text,
                        submit: decision.submit.unwrap_or(false),
                        clear_first: decision.clear_first.unwrap_or(false),
                    },
                    platform,
                    edge_ref,
                )
                .await?;
            let safe_summary = if used_secret {
                format!("{prefix}[安全凭据代填] 已完成加密测试凭据物理输入（明文未落盘）")
            } else {
                format!("{prefix}{}", receipt.summary)
            };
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
    async fn call_edge_observe(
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
        let call_uid = format!("agt_{}", ulid::Ulid::generate());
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
    async fn start_edge_stream(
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

    async fn poll_edge_stream_next(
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

    async fn stop_edge_stream(&self, stream_id: &str) -> Result<(), String> {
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
    async fn store_evidence_image(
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
                        (id, tenant_id, project_id, run_id, object_key, content_type, size_bytes, sha256)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
                )
                .bind(&aid)
                .bind(&tid)
                .bind(&pid)
                .bind(&rid)
                .bind(&key_db)
                .bind(&ct)
                .bind(size)
                .bind(&sha)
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
    async fn record_step(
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
        let summary = receipt_summary.to_string();
        let dhash = dhash_hex.map(|s| s.to_string());
        let before_id = before_artifact_id.map(|s| s.to_string());
        let after_id = after_artifact_id.map(|s| s.to_string());

        let _ = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "INSERT INTO device_agent_steps
                        (id, tenant_id, project_id, run_id, step_index, mode, thought, action_type,
                         action_payload, receipt_ok, receipt_summary, dhash_hex, changed_bits,
                         ui_nodes_count, before_artifact_id, after_artifact_id, duration_ms)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)",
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

/// 在云端物理下发瞬间将 `{{CRED:<id>:username}}` / `{{CRED:<id>:password}}` 替换为真实账号/密码。
/// 返回 `(resolved_text, used_secret_password)`；严禁将返回值写入日志、数据库或模型上下文。
fn resolve_credential_placeholders(
    raw: &str,
    secrets: &HashMap<String, (String, String)>,
) -> (String, bool) {
    if secrets.is_empty() || !raw.contains("{{CRED:") {
        return (raw.to_string(), false);
    }
    let mut out = raw.to_string();
    let mut used_secret = false;
    for (cred_id, (username, password)) in secrets {
        let user_ph = format!("{{{{CRED:{cred_id}:username}}}}");
        if out.contains(&user_ph) {
            out = out.replace(&user_ph, username);
        }
        let pwd_ph = format!("{{{{CRED:{cred_id}:password}}}}");
        if out.contains(&pwd_ph) {
            out = out.replace(&pwd_ph, password);
            used_secret = true;
        }
    }
    (out, used_secret)
}
