use std::path::PathBuf;

use edge_runtime::EdgeRuntime;
use local_engine::adk_runtime::ModelBenchmarkResultDto;
use local_engine::agents::{AgentDto, UpsertAgentRequest};
use local_engine::case_edit::{
    ApplyCaseProposalRequest, CaseChangeProposalDto, CaseEditSessionDto,
    CreateCaseEditSessionRequest, ProposalApplyResultDto, SendCaseEditMessageRequest,
};
use local_engine::chat::{ChatMessageDto, SendChatMessageResponse};
use local_engine::feishu_bots::{FeishuBotDto, FeishuBotProbeResultDto, UpsertFeishuBotRequest};
use local_engine::mcp::{McpProbeResultDto, McpServerDto, ProbeMcpRequest, UpsertMcpServerRequest};
use local_engine::models::{
    DiscoverRemoteModelsRequest, DiscoverRemoteModelsResultDto, LlmModelDto, ModelProbeResultDto,
    UpsertLlmModelRequest,
};
use local_engine::requirements::{
    ApproveBaselineRequest, ApproveBaselineResultDto, CasePreflightResultDto,
    QueueImportJobRequest, RequirementBaselineDto, RequirementDto, RequirementImportJobDto,
    ResplitRequirementRequest, SplitRequirementRequest, SyncOperationDto, TestCaseDto,
    TestCaseRevisionDto, UpsertTestCaseRequest,
};
use local_engine::skills::{ImportSkillArchiveResult, SkillDto, UpsertSkillRequest};
use local_engine::test_credentials::{CreateTestCredentialRequest, TestCredentialDto};
use local_engine::test_data::{
    ExecuteTestDataPlanRequest, GenerateTestDataPlanRequest, ImportFeishuAccountsRequest,
    ImportFeishuAccountsResultDto, PublishDataPlanFeishuRequest, PublishDataPlanFeishuResultDto,
    TestAccountBindingDto, TestDataItemDto, TestDataPlanDetailDto, TestDataPlanDto,
    UpsertTestDataItemRequest,
};
use local_engine::test_runs::{
    BatchExecuteResultDto, DeviceFailureDiagnosisDto, ExecuteBatchTestRequest,
    ExecuteDeviceTestRequest, ExecuteWebTestRequest, ExportRunReportResultDto, TestBatchDto,
    TestRunDetailDto, TestRunSummaryDto,
};
use local_engine::wasm_assertions::{
    execute_wasm_assertion, WasmAssertionRequest, WasmAssertionResult,
};
use local_engine::LocalEngine;
use serde::Deserialize;
use shared_protocol::{
    AuthorizedCodeWorkspace, CodingCliCandidate, DependencyHealthItem, DevicePrivacyHygienePolicy,
    EdgeRevokeResult, HostProvisionReport, LocalDeviceActionResult, LocalDeviceObservation,
    LocalDeviceSummary, LocalRuntimeStatus, StoragePathsInfo, ViewportControlAction,
    WorkbenchStoragePaths,
};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;
use url::Url;

fn map_err<E: std::fmt::Display>(err: E) -> String {
    err.to_string()
}

// ============================================================================
// 本地设备发现与硬件控制 IPC
// ============================================================================

#[derive(Debug, Deserialize)]
pub struct UpdateDevicePolicyPayload {
    pub edge_ref: String,
    pub allow_schedule: bool,
    pub visibility_scope: String,
    pub privacy_policy: DevicePrivacyHygienePolicy,
}

#[derive(Debug, Deserialize)]
pub struct OwnerForceRevokePayload {
    pub edge_ref: String,
    pub reason: String,
}

#[derive(Debug, Deserialize)]
pub struct CaptureDevicePayload {
    pub edge_ref: String,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default = "default_true")]
    pub include_ui_tree: bool,
    #[serde(default = "default_obs_width")]
    pub max_width: u32,
}

fn default_true() -> bool {
    true
}

fn default_obs_width() -> u32 {
    960
}

#[derive(Debug, Deserialize)]
pub struct ControlDevicePayload {
    pub edge_ref: String,
    #[serde(default)]
    pub platform: Option<String>,
    pub command: ViewportControlAction,
}

#[tauri::command]
async fn edge_get_runtime_status(
    engine: State<'_, LocalEngine>,
) -> Result<LocalRuntimeStatus, String> {
    let rt = engine.edge.clone();
    tokio::task::spawn_blocking(move || rt.get_runtime_status())
        .await
        .map_err(|_| "获取本机运行状态失败".to_string())
}

#[tauri::command]
async fn edge_list_local_devices(
    engine: State<'_, LocalEngine>,
) -> Result<Vec<LocalDeviceSummary>, String> {
    let rt = engine.edge.clone();
    tokio::task::spawn_blocking(move || rt.list_local_devices())
        .await
        .map_err(|_| "扫描本机设备失败".to_string())
}

#[tauri::command]
async fn edge_capture_device(
    engine: State<'_, LocalEngine>,
    payload: CaptureDevicePayload,
) -> Result<LocalDeviceObservation, String> {
    let rt = engine.edge.clone();
    tokio::task::spawn_blocking(move || {
        rt.capture_device_observation(
            &payload.edge_ref,
            payload.platform.as_deref(),
            payload.include_ui_tree,
            payload.max_width,
        )
    })
    .await
    .map_err(|_| "采集设备画面失败".to_string())
}

#[tauri::command]
async fn edge_control_device(
    engine: State<'_, LocalEngine>,
    payload: ControlDevicePayload,
) -> Result<LocalDeviceActionResult, String> {
    let rt = engine.edge.clone();
    tokio::task::spawn_blocking(move || {
        rt.execute_device_action(
            &payload.edge_ref,
            payload.platform.as_deref(),
            &payload.command,
        )
    })
    .await
    .map_err(|_| "执行设备操作失败".to_string())
}

#[tauri::command]
async fn edge_list_device_apps(
    engine: State<'_, LocalEngine>,
    edge_ref: String,
    platform: Option<String>,
) -> Result<Vec<String>, String> {
    let rt = engine.edge.clone();
    tokio::task::spawn_blocking(move || rt.list_device_apps(&edge_ref, platform.as_deref()))
        .await
        .map_err(|_| "枚举设备已安装应用失败".to_string())
}

#[tauri::command]
fn edge_update_device_policy(
    engine: State<'_, LocalEngine>,
    payload: UpdateDevicePolicyPayload,
) -> Result<(), String> {
    engine.edge.update_device_policy(
        &payload.edge_ref,
        payload.allow_schedule,
        &payload.visibility_scope,
        payload.privacy_policy,
    )
}

#[tauri::command]
fn edge_owner_force_revoke(
    engine: State<'_, LocalEngine>,
    payload: OwnerForceRevokePayload,
) -> EdgeRevokeResult {
    engine
        .edge
        .owner_force_revoke(&payload.edge_ref, &payload.reason)
}

#[tauri::command]
fn edge_list_authorized_workspaces(engine: State<'_, LocalEngine>) -> Vec<AuthorizedCodeWorkspace> {
    engine.edge.list_authorized_workspaces()
}

#[tauri::command]
fn edge_authorize_code_dir(
    engine: State<'_, LocalEngine>,
    workspace_path: String,
    isolation_mode: String,
) -> Result<AuthorizedCodeWorkspace, String> {
    engine
        .edge
        .authorize_code_dir(&PathBuf::from(workspace_path), &isolation_mode)
        .map_err(map_err)
}

#[tauri::command]
async fn edge_pick_and_authorize_code_dir(
    app: AppHandle,
    engine: State<'_, LocalEngine>,
    isolation_mode: String,
) -> Result<Option<AuthorizedCodeWorkspace>, String> {
    let workspace_root = engine.storage.workspace_dir();
    let picked = app
        .dialog()
        .file()
        .set_directory(&workspace_root)
        .blocking_pick_folder();
    let Some(folder) = picked else {
        return Ok(None);
    };
    let path = folder
        .into_path()
        .map_err(|_| "所选目录无法转换为本地文件路径".to_string())?;
    let registered = engine
        .edge
        .authorize_code_dir(&path, &isolation_mode)
        .map_err(map_err)?;
    Ok(Some(registered))
}

#[tauri::command]
fn storage_get_paths(engine: State<'_, LocalEngine>) -> StoragePathsInfo {
    engine.storage_info()
}

#[tauri::command]
fn storage_export_file(
    engine: State<'_, LocalEngine>,
    filename: String,
    content: String,
) -> Result<String, String> {
    engine.export_file(&filename, &content).map_err(map_err)
}

#[tauri::command]
fn storage_save_custom_script(
    engine: State<'_, LocalEngine>,
    relative_path: String,
    content: String,
) -> Result<String, String> {
    engine
        .save_custom_script(&relative_path, &content)
        .map_err(map_err)
}

#[tauri::command]
async fn edge_run_env_doctor(
    engine: State<'_, LocalEngine>,
) -> Result<Vec<DependencyHealthItem>, String> {
    let rt = engine.edge.clone();
    tokio::task::spawn_blocking(move || rt.run_env_doctor())
        .await
        .map_err(|_| "运行环境诊断失败".to_string())
}

#[tauri::command]
async fn edge_inspect_host_readiness(
    engine: State<'_, LocalEngine>,
) -> Result<HostProvisionReport, String> {
    let rt = engine.edge.clone();
    tokio::task::spawn_blocking(move || rt.inspect_host_readiness())
        .await
        .map_err(|_| "宿主机自动化依赖检测失败".to_string())
}

#[tauri::command]
async fn edge_auto_provision_and_debug(
    engine: State<'_, LocalEngine>,
    install_missing: bool,
    requested_platforms: Vec<String>,
) -> Result<HostProvisionReport, String> {
    let rt = engine.edge.clone();
    tokio::task::spawn_blocking(move || {
        rt.auto_provision_and_debug(install_missing, &requested_platforms)
    })
    .await
    .map_err(|_| "自动安装依赖或设备调试任务失败".to_string())
}

#[tauri::command]
async fn edge_discover_coding_clis() -> Result<Vec<CodingCliCandidate>, String> {
    tokio::task::spawn_blocking(edge_runtime::coding_cli::discover_coding_clis)
        .await
        .map_err(|_| "本机 Coding CLI 扫描失败".to_string())
}

#[tauri::command]
fn edge_set_sleep_inhibitor(engine: State<'_, LocalEngine>, enabled: bool) -> bool {
    engine.edge.set_sleep_inhibitor(enabled)
}

#[tauri::command]
fn system_open_external_url(app: AppHandle, url: String) -> Result<(), String> {
    let parsed = Url::parse(url.trim()).map_err(|_| "无效的 URL".to_string())?;
    let allowed = parsed.scheme() == "https"
        || (parsed.scheme() == "http"
            && matches!(parsed.host_str(), Some("127.0.0.1") | Some("localhost")));
    if !allowed {
        return Err("仅允许打开 https:// 或本机 localhost 链接".to_string());
    }
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn system_open_local_path(
    engine: State<'_, LocalEngine>,
    app: AppHandle,
    path: String,
) -> Result<(), String> {
    let trimmed = path.trim();
    let root = engine
        .storage
        .root_dir()
        .canonicalize()
        .map_err(|e| format!("无法定位受控工作目录：{e}"))?;
    let target = if trimmed.is_empty() {
        root.clone()
    } else {
        PathBuf::from(trimmed)
            .canonicalize()
            .map_err(|e| format!("路径不存在或无法访问：{e}"))?
    };
    if !target.starts_with(&root) {
        return Err("安全限制：仅允许在系统文件管理器中打开受控存储目录及其子目录".to_string());
    }
    app.opener()
        .open_path(target.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| format!("打开系统目录失败：{e}"))
}

// ============================================================================
// 模型配置 IPC
// ============================================================================

#[tauri::command]
async fn models_list(engine: State<'_, LocalEngine>) -> Result<Vec<LlmModelDto>, String> {
    engine.models.list_models().await.map_err(map_err)
}

#[tauri::command]
async fn models_create(
    engine: State<'_, LocalEngine>,
    payload: UpsertLlmModelRequest,
) -> Result<LlmModelDto, String> {
    engine.models.create_model(payload).await.map_err(map_err)
}

#[tauri::command]
async fn models_update(
    engine: State<'_, LocalEngine>,
    id: String,
    payload: UpsertLlmModelRequest,
) -> Result<LlmModelDto, String> {
    engine
        .models
        .update_model(&id, payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn models_set_default(
    engine: State<'_, LocalEngine>,
    id: String,
) -> Result<LlmModelDto, String> {
    engine.models.set_default_model(&id).await.map_err(map_err)
}

#[tauri::command]
async fn models_delete(engine: State<'_, LocalEngine>, id: String) -> Result<(), String> {
    engine.models.delete_model(&id).await.map_err(map_err)
}

#[tauri::command]
async fn models_probe(
    engine: State<'_, LocalEngine>,
    id: String,
) -> Result<ModelProbeResultDto, String> {
    engine.models.probe_model(&id).await.map_err(map_err)
}

#[tauri::command]
async fn models_discover_remote(
    engine: State<'_, LocalEngine>,
    payload: DiscoverRemoteModelsRequest,
) -> Result<DiscoverRemoteModelsResultDto, String> {
    engine
        .models
        .discover_remote_models(payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn models_run_benchmark(
    engine: State<'_, LocalEngine>,
    id: String,
) -> Result<ModelBenchmarkResultDto, String> {
    engine.models.run_model_benchmark(&id).await.map_err(map_err)
}

#[tauri::command]
async fn models_latest_benchmark(
    engine: State<'_, LocalEngine>,
    id: String,
) -> Result<Option<ModelBenchmarkResultDto>, String> {
    engine
        .models
        .latest_model_benchmark(&id)
        .await
        .map_err(map_err)
}

// ============================================================================
// SKILL 管理 IPC
// ============================================================================

#[tauri::command]
async fn skills_list(engine: State<'_, LocalEngine>) -> Result<Vec<SkillDto>, String> {
    engine.skills.list_skills().await.map_err(map_err)
}

#[tauri::command]
async fn skills_create(
    engine: State<'_, LocalEngine>,
    payload: UpsertSkillRequest,
) -> Result<SkillDto, String> {
    engine.skills.create_skill(payload).await.map_err(map_err)
}

#[tauri::command]
async fn skills_update(
    engine: State<'_, LocalEngine>,
    id: String,
    payload: UpsertSkillRequest,
) -> Result<SkillDto, String> {
    engine
        .skills
        .update_skill(&id, payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn skills_delete(engine: State<'_, LocalEngine>, id: String) -> Result<(), String> {
    engine.skills.delete_skill(&id).await.map_err(map_err)
}

#[tauri::command]
async fn skills_pick_and_import_archive(
    app: AppHandle,
    engine: State<'_, LocalEngine>,
    default_category: Option<String>,
    overwrite_existing: bool,
) -> Result<Option<ImportSkillArchiveResult>, String> {
    let app_clone = app.clone();
    let picked = tokio::task::spawn_blocking(move || {
        app_clone
            .dialog()
            .file()
            .set_title("选择要导入的 SKILL 压缩包")
            .add_filter(
                "SKILL 压缩包 (.zip, .skill, .tar.gz, .tgz, .tar)",
                &["zip", "skill", "tgz", "tar", "gz"],
            )
            .blocking_pick_file()
    })
    .await
    .map_err(|_| "打开文件选择器失败".to_string())?;

    let Some(file_path) = picked else {
        return Ok(None);
    };
    let path = file_path
        .into_path()
        .map_err(|_| "所选文件无法转换为本地文件路径".to_string())?;

    let res = engine
        .skills
        .import_archive_path(&path, default_category.as_deref(), overwrite_existing)
        .await
        .map_err(map_err)?;
    Ok(Some(res))
}

#[tauri::command]
async fn skills_import_archive_base64(
    engine: State<'_, LocalEngine>,
    filename: String,
    data_b64: String,
    default_category: Option<String>,
    overwrite_existing: bool,
) -> Result<ImportSkillArchiveResult, String> {
    engine
        .skills
        .import_archive_base64(
            &filename,
            &data_b64,
            default_category.as_deref(),
            overwrite_existing,
        )
        .await
        .map_err(map_err)
}

// ============================================================================
// MCP 管理 IPC
// ============================================================================

#[tauri::command]
async fn mcp_list(engine: State<'_, LocalEngine>) -> Result<Vec<McpServerDto>, String> {
    engine.mcps.list_servers().await.map_err(map_err)
}

#[tauri::command]
async fn mcp_create(
    engine: State<'_, LocalEngine>,
    payload: UpsertMcpServerRequest,
) -> Result<McpServerDto, String> {
    engine.mcps.create_server(payload).await.map_err(map_err)
}

#[tauri::command]
async fn mcp_update(
    engine: State<'_, LocalEngine>,
    id: String,
    payload: UpsertMcpServerRequest,
) -> Result<McpServerDto, String> {
    engine
        .mcps
        .update_server(&id, payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn mcp_delete(engine: State<'_, LocalEngine>, id: String) -> Result<(), String> {
    engine.mcps.delete_server(&id).await.map_err(map_err)
}

#[tauri::command]
async fn mcp_probe(
    engine: State<'_, LocalEngine>,
    payload: ProbeMcpRequest,
) -> Result<McpProbeResultDto, String> {
    engine.mcps.probe_server(payload).await.map_err(map_err)
}

// ============================================================================
// Agent 管理 IPC（含 1-to-1 飞书机器人绑定）
// ============================================================================

#[tauri::command]
async fn agents_list(engine: State<'_, LocalEngine>) -> Result<Vec<AgentDto>, String> {
    engine.agents.list_agents().await.map_err(map_err)
}

#[tauri::command]
async fn agents_create(
    engine: State<'_, LocalEngine>,
    payload: UpsertAgentRequest,
) -> Result<AgentDto, String> {
    engine.agents.create_agent(payload).await.map_err(map_err)
}

#[tauri::command]
async fn agents_update(
    engine: State<'_, LocalEngine>,
    id: String,
    payload: UpsertAgentRequest,
) -> Result<AgentDto, String> {
    engine
        .agents
        .update_agent(&id, payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn agents_clone(engine: State<'_, LocalEngine>, id: String) -> Result<AgentDto, String> {
    engine.agents.clone_agent(&id).await.map_err(map_err)
}

#[tauri::command]
async fn agents_set_enabled(
    engine: State<'_, LocalEngine>,
    id: String,
    enabled: bool,
) -> Result<AgentDto, String> {
    engine
        .agents
        .set_agent_enabled(&id, enabled)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn agents_delete(engine: State<'_, LocalEngine>, id: String) -> Result<(), String> {
    engine.agents.delete_agent(&id).await.map_err(map_err)
}

#[tauri::command]
async fn agents_bind_feishu_bot(
    engine: State<'_, LocalEngine>,
    agent_id: String,
    feishu_bot_id: Option<String>,
) -> Result<AgentDto, String> {
    engine
        .agents
        .bind_feishu_bot(&agent_id, feishu_bot_id.as_deref())
        .await
        .map_err(map_err)
}

// ============================================================================
// 飞书机器人管理 IPC（多机器人长连接 + 1-to-1 Agent 绑定）
// ============================================================================

#[tauri::command]
async fn feishu_bots_list(engine: State<'_, LocalEngine>) -> Result<Vec<FeishuBotDto>, String> {
    engine.feishu_bots.list_bots().await.map_err(map_err)
}

#[tauri::command]
async fn feishu_bots_create(
    engine: State<'_, LocalEngine>,
    payload: UpsertFeishuBotRequest,
) -> Result<FeishuBotDto, String> {
    engine
        .feishu_bots
        .create_bot(payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn feishu_bots_update(
    engine: State<'_, LocalEngine>,
    id: String,
    payload: UpsertFeishuBotRequest,
) -> Result<FeishuBotDto, String> {
    engine
        .feishu_bots
        .update_bot(&id, payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn feishu_bots_delete(engine: State<'_, LocalEngine>, id: String) -> Result<(), String> {
    engine.feishu_bots.delete_bot(&id).await.map_err(map_err)
}

#[tauri::command]
async fn feishu_bots_probe(
    engine: State<'_, LocalEngine>,
    id: String,
) -> Result<FeishuBotProbeResultDto, String> {
    engine.feishu_bots.probe_bot(&id).await.map_err(map_err)
}

#[tauri::command]
async fn feishu_bots_bind_agent(
    engine: State<'_, LocalEngine>,
    bot_id: String,
    agent_id: Option<String>,
) -> Result<FeishuBotDto, String> {
    engine
        .feishu_bots
        .bind_bot_to_agent(&bot_id, agent_id.as_deref())
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn feishu_bots_connect(engine: State<'_, LocalEngine>, id: String) -> Result<(), String> {
    engine
        .feishu_bots
        .restart_bot_connection(&id)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn feishu_bots_disconnect(engine: State<'_, LocalEngine>, id: String) -> Result<(), String> {
    engine.feishu_bots.stop_bot_connection(&id).await;
    Ok(())
}

#[tauri::command]
async fn feishu_bots_send_test_notification(
    engine: State<'_, LocalEngine>,
    id: String,
) -> Result<String, String> {
    engine
        .feishu_bots
        .send_test_notification(&id)
        .await
        .map_err(map_err)
}

// ============================================================================
// 需求拆分为测试用例 IPC
// ============================================================================

#[derive(Debug, Deserialize)]
pub struct SplitFeishuDocPayload {
    pub doc_url_or_token: String,
    #[serde(default = "default_web")]
    pub default_platform: String,
    #[serde(default)]
    pub platforms: Vec<String>,
    #[serde(default)]
    pub default_target_url: String,
    #[serde(default)]
    pub feishu_bot_id: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub publish_feishu_mindmap: bool,
}

fn default_web() -> String {
    "web".to_string()
}

#[tauri::command]
async fn requirements_list(engine: State<'_, LocalEngine>) -> Result<Vec<RequirementDto>, String> {
    engine
        .requirements
        .list_requirements()
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn requirements_split(
    engine: State<'_, LocalEngine>,
    payload: SplitRequirementRequest,
) -> Result<RequirementDto, String> {
    let (model_id, prompt) = if let Some(ref aid) = payload.agent_id {
        match engine.agents.get_agent(aid).await {
            Ok(a) => (a.model_id, Some(a.system_prompt)),
            Err(_) => (None, None),
        }
    } else {
        (None, None)
    };
    engine
        .requirements
        .split_and_save_requirement(payload, model_id.as_deref(), prompt.as_deref())
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn requirements_split_feishu_doc(
    engine: State<'_, LocalEngine>,
    payload: SplitFeishuDocPayload,
) -> Result<RequirementDto, String> {
    let saved = engine
        .split_feishu_requirement(
            &payload.doc_url_or_token,
            &payload.default_platform,
            payload.platforms,
            &payload.default_target_url,
            payload.feishu_bot_id.as_deref(),
            payload.agent_id.as_deref(),
        )
        .await
        .map_err(map_err)?;
    if payload.publish_feishu_mindmap {
        match engine
            .requirements
            .publish_feishu_mindmap(&saved.id, payload.feishu_bot_id.as_deref())
            .await
        {
            Ok(updated) => return Ok(updated),
            Err(err) => {
                tracing::warn!(error = %err, requirement_id = %saved.id, "同步发布飞书白板思维导图失败（需求已保存）");
            }
        }
    }
    Ok(saved)
}

#[tauri::command]
async fn requirements_resplit(
    engine: State<'_, LocalEngine>,
    payload: ResplitRequirementRequest,
) -> Result<RequirementDto, String> {
    engine
        .requirements
        .resplit_requirement(payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn requirements_queue_resplit_job(
    engine: State<'_, LocalEngine>,
    payload: ResplitRequirementRequest,
) -> Result<RequirementImportJobDto, String> {
    engine
        .requirements
        .queue_resplit_job(payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn requirements_publish_feishu_mindmap(
    engine: State<'_, LocalEngine>,
    requirement_id: String,
    feishu_bot_id: Option<String>,
) -> Result<RequirementDto, String> {
    engine
        .requirements
        .publish_feishu_mindmap(&requirement_id, feishu_bot_id.as_deref())
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn requirements_queue_import_job(
    engine: State<'_, LocalEngine>,
    payload: QueueImportJobRequest,
) -> Result<RequirementImportJobDto, String> {
    engine
        .requirements
        .queue_import_job(payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn requirements_list_import_jobs(
    engine: State<'_, LocalEngine>,
) -> Result<Vec<RequirementImportJobDto>, String> {
    engine
        .requirements
        .list_import_jobs()
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn requirements_delete_import_job(
    engine: State<'_, LocalEngine>,
    job_id: String,
) -> Result<(), String> {
    engine
        .requirements
        .delete_import_job(&job_id)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn requirements_clear_failed_import_jobs(
    engine: State<'_, LocalEngine>,
) -> Result<i64, String> {
    engine
        .requirements
        .clear_failed_import_jobs()
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn requirements_retry_import_job(
    engine: State<'_, LocalEngine>,
    job_id: String,
    payload: QueueImportJobRequest,
) -> Result<RequirementImportJobDto, String> {
    engine
        .requirements
        .retry_import_job(&job_id, payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn requirements_approve_baseline(
    engine: State<'_, LocalEngine>,
    payload: ApproveBaselineRequest,
) -> Result<ApproveBaselineResultDto, String> {
    engine
        .requirements
        .approve_baseline_and_sync(payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn requirements_list_baselines(
    engine: State<'_, LocalEngine>,
    requirement_id: Option<String>,
) -> Result<Vec<RequirementBaselineDto>, String> {
    engine
        .requirements
        .list_baselines(requirement_id.as_deref())
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn requirements_withdraw_baseline(
    engine: State<'_, LocalEngine>,
    id: String,
    reason: String,
) -> Result<RequirementBaselineDto, String> {
    engine
        .requirements
        .withdraw_baseline(&id, &reason)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn requirements_list_sync_operations(
    engine: State<'_, LocalEngine>,
    requirement_id: Option<String>,
) -> Result<Vec<SyncOperationDto>, String> {
    engine
        .requirements
        .list_sync_operations(requirement_id.as_deref())
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn requirements_retry_sync_operation(
    engine: State<'_, LocalEngine>,
    operation_key: String,
    feishu_bot_id: Option<String>,
) -> Result<SyncOperationDto, String> {
    engine
        .requirements
        .retry_sync_operation(&operation_key, feishu_bot_id.as_deref())
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn requirements_delete(engine: State<'_, LocalEngine>, id: String) -> Result<(), String> {
    engine
        .requirements
        .delete_requirement(&id)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_cases_list(
    engine: State<'_, LocalEngine>,
    requirement_id: Option<String>,
) -> Result<Vec<TestCaseDto>, String> {
    engine
        .requirements
        .list_test_cases(requirement_id.as_deref())
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_cases_create(
    engine: State<'_, LocalEngine>,
    payload: UpsertTestCaseRequest,
) -> Result<TestCaseDto, String> {
    engine
        .requirements
        .create_test_case(payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_cases_update(
    engine: State<'_, LocalEngine>,
    id: String,
    payload: UpsertTestCaseRequest,
) -> Result<TestCaseDto, String> {
    engine
        .requirements
        .update_test_case(&id, payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_cases_archive(
    engine: State<'_, LocalEngine>,
    id: String,
    archived: bool,
    expected_revision: Option<i32>,
    reason: Option<String>,
) -> Result<TestCaseDto, String> {
    engine
        .requirements
        .archive_test_case(&id, archived, expected_revision, reason.as_deref(), "human_edit")
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_cases_revisions(
    engine: State<'_, LocalEngine>,
    id: String,
) -> Result<Vec<TestCaseRevisionDto>, String> {
    engine
        .requirements
        .list_test_case_revisions(&id)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_cases_preflight(
    engine: State<'_, LocalEngine>,
    id: String,
) -> Result<CasePreflightResultDto, String> {
    engine
        .requirements
        .preflight_test_case(&id)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_cases_delete(engine: State<'_, LocalEngine>, id: String) -> Result<(), String> {
    engine
        .requirements
        .delete_test_case(&id)
        .await
        .map_err(map_err)
}

// ============================================================================
// 对话式修改用例（Proposal-Based Case-Edit Agent）IPC
// ============================================================================

#[tauri::command]
async fn case_edit_create_session(
    engine: State<'_, LocalEngine>,
    payload: CreateCaseEditSessionRequest,
) -> Result<CaseEditSessionDto, String> {
    engine
        .case_edit
        .create_session(payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn case_edit_list_sessions(
    engine: State<'_, LocalEngine>,
    requirement_id: String,
) -> Result<Vec<CaseEditSessionDto>, String> {
    engine
        .case_edit
        .list_sessions(&requirement_id)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn case_edit_get_session(
    engine: State<'_, LocalEngine>,
    session_id: String,
) -> Result<CaseEditSessionDto, String> {
    engine
        .case_edit
        .get_session(&session_id)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn case_edit_send_message(
    engine: State<'_, LocalEngine>,
    payload: SendCaseEditMessageRequest,
) -> Result<CaseEditSessionDto, String> {
    engine
        .case_edit
        .send_message(payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn case_edit_apply_proposal(
    engine: State<'_, LocalEngine>,
    payload: ApplyCaseProposalRequest,
) -> Result<ProposalApplyResultDto, String> {
    engine
        .case_edit
        .apply_proposal(payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn case_edit_reject_proposal(
    engine: State<'_, LocalEngine>,
    proposal_id: String,
) -> Result<CaseChangeProposalDto, String> {
    engine
        .case_edit
        .reject_proposal(&proposal_id)
        .await
        .map_err(map_err)
}

// ============================================================================
// 本地加密测试账号库 IPC
// ============================================================================

#[tauri::command]
async fn test_credentials_list(
    engine: State<'_, LocalEngine>,
) -> Result<Vec<TestCredentialDto>, String> {
    engine
        .test_credentials
        .list_credentials()
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_credentials_create(
    engine: State<'_, LocalEngine>,
    payload: CreateTestCredentialRequest,
) -> Result<TestCredentialDto, String> {
    engine
        .test_credentials
        .create_credential(payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_credentials_delete(
    engine: State<'_, LocalEngine>,
    id: String,
) -> Result<(), String> {
    engine
        .test_credentials
        .delete_credential(&id)
        .await
        .map_err(map_err)
}

// ============================================================================
// 阶段二：跨系统测试数据构造与飞书账本 IPC
// ============================================================================

#[tauri::command]
async fn test_data_list_plans(
    engine: State<'_, LocalEngine>,
    requirement_id: Option<String>,
) -> Result<Vec<TestDataPlanDto>, String> {
    engine
        .test_data
        .list_plans(requirement_id.as_deref())
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_data_get_plan(
    engine: State<'_, LocalEngine>,
    plan_id: String,
) -> Result<TestDataPlanDetailDto, String> {
    engine
        .test_data
        .get_plan_detail(&plan_id)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_data_delete_plan(
    engine: State<'_, LocalEngine>,
    plan_id: String,
) -> Result<(), String> {
    engine
        .test_data
        .delete_plan(&plan_id)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_data_import_feishu_accounts(
    engine: State<'_, LocalEngine>,
    payload: ImportFeishuAccountsRequest,
) -> Result<ImportFeishuAccountsResultDto, String> {
    engine
        .test_data
        .import_accounts_from_feishu_doc(payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_data_generate_plan(
    engine: State<'_, LocalEngine>,
    payload: GenerateTestDataPlanRequest,
) -> Result<TestDataPlanDetailDto, String> {
    engine
        .test_data
        .generate_plan_for_requirement(payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_data_upsert_item(
    engine: State<'_, LocalEngine>,
    plan_id: String,
    payload: UpsertTestDataItemRequest,
) -> Result<TestDataItemDto, String> {
    engine
        .test_data
        .upsert_item(&plan_id, payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_data_update_accounts(
    engine: State<'_, LocalEngine>,
    plan_id: String,
    bindings: Vec<TestAccountBindingDto>,
) -> Result<TestDataPlanDetailDto, String> {
    engine
        .test_data
        .update_plan_account_bindings(&plan_id, bindings)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_data_delete_item(
    engine: State<'_, LocalEngine>,
    plan_id: String,
    item_id: String,
) -> Result<(), String> {
    engine
        .test_data
        .delete_item(&plan_id, &item_id)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_data_execute_plan(
    engine: State<'_, LocalEngine>,
    payload: ExecuteTestDataPlanRequest,
) -> Result<TestDataPlanDetailDto, String> {
    engine
        .test_data
        .execute_plan(payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_data_start_execute_plan(
    engine: State<'_, LocalEngine>,
    payload: ExecuteTestDataPlanRequest,
) -> Result<TestDataPlanDetailDto, String> {
    engine
        .test_data
        .start_execute_plan(payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_data_cancel_plan(
    engine: State<'_, LocalEngine>,
    plan_id: String,
) -> Result<bool, String> {
    engine
        .test_data
        .cancel_plan(&plan_id)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_data_publish_feishu(
    engine: State<'_, LocalEngine>,
    payload: PublishDataPlanFeishuRequest,
) -> Result<PublishDataPlanFeishuResultDto, String> {
    engine
        .test_data
        .publish_plan_to_feishu(payload)
        .await
        .map_err(map_err)
}

// ============================================================================
// 测试用例自动化测试 IPC
// ============================================================================

#[tauri::command]
async fn test_runs_list(
    engine: State<'_, LocalEngine>,
    limit: Option<i64>,
) -> Result<Vec<TestRunSummaryDto>, String> {
    engine
        .test_runs
        .list_runs(limit.unwrap_or(50))
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_runs_detail(
    engine: State<'_, LocalEngine>,
    run_id: String,
) -> Result<TestRunDetailDto, String> {
    engine
        .test_runs
        .get_run_detail(&run_id)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_runs_execute_web(
    engine: State<'_, LocalEngine>,
    payload: ExecuteWebTestRequest,
) -> Result<TestRunDetailDto, String> {
    engine
        .test_runs
        .execute_web_test(payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_runs_execute_device(
    engine: State<'_, LocalEngine>,
    payload: ExecuteDeviceTestRequest,
) -> Result<TestRunDetailDto, String> {
    let model_id = if let Some(ref aid) = payload.agent_id {
        engine
            .agents
            .get_agent(aid)
            .await
            .ok()
            .and_then(|a| a.model_id)
    } else {
        None
    };
    engine
        .test_runs
        .execute_device_test(payload, model_id.as_deref())
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_runs_delete(engine: State<'_, LocalEngine>, run_id: String) -> Result<(), String> {
    engine.test_runs.delete_run(&run_id).await.map_err(map_err)
}

#[tauri::command]
async fn test_runs_execute_batch(
    engine: State<'_, LocalEngine>,
    payload: ExecuteBatchTestRequest,
) -> Result<BatchExecuteResultDto, String> {
    engine
        .test_runs
        .execute_batch_tests(payload)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_runs_start_batch(
    engine: State<'_, LocalEngine>,
    payload: ExecuteBatchTestRequest,
) -> Result<TestBatchDto, String> {
    tracing::info!(
        name = ?payload.name,
        cases = payload.test_case_ids.len(),
        devices = ?payload.device_refs,
        platforms = ?payload.platforms,
        data_plan_id = ?payload.data_plan_id,
        target_app_bundle = ?payload.target_app_bundle,
        "IPC test_runs_start_batch invoked"
    );
    match engine.test_runs.start_batch_tests(payload).await {
        Ok(batch) => {
            tracing::info!(batch_id = %batch.id, total = batch.total_items, "IPC test_runs_start_batch started");
            Ok(batch)
        }
        Err(err) => {
            tracing::warn!(error = %err, "IPC test_runs_start_batch failed");
            Err(map_err(err))
        }
    }
}

#[tauri::command]
async fn test_runs_list_batches(
    engine: State<'_, LocalEngine>,
    limit: Option<i64>,
) -> Result<Vec<TestBatchDto>, String> {
    engine
        .test_runs
        .list_batches(limit.unwrap_or(30))
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_runs_get_batch(
    engine: State<'_, LocalEngine>,
    batch_id: String,
) -> Result<TestBatchDto, String> {
    engine
        .test_runs
        .get_batch(&batch_id)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_runs_cancel_batch(
    engine: State<'_, LocalEngine>,
    batch_id: String,
) -> Result<bool, String> {
    engine
        .test_runs
        .cancel_batch(&batch_id)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_runs_cancel(engine: State<'_, LocalEngine>, run_id: String) -> Result<bool, String> {
    engine.test_runs.cancel_run(&run_id).await.map_err(map_err)
}

#[tauri::command]
async fn test_runs_diagnose_failure(
    engine: State<'_, LocalEngine>,
    run_id: String,
) -> Result<DeviceFailureDiagnosisDto, String> {
    engine
        .test_runs
        .diagnose_run_failure(&run_id)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_runs_export_report(
    engine: State<'_, LocalEngine>,
    run_id: String,
    format: String,
) -> Result<ExportRunReportResultDto, String> {
    engine
        .test_runs
        .export_run_report(&run_id, &format)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn test_runs_wasm_assertion(
    payload: WasmAssertionRequest,
) -> Result<WasmAssertionResult, String> {
    execute_wasm_assertion(payload).await.map_err(map_err)
}

// ============================================================================
// 全局 Agent 对话框 IPC（按 Agent 隔离历史，与飞书机器人实时同步）
// ============================================================================

#[tauri::command]
async fn chat_list_messages(
    engine: State<'_, LocalEngine>,
    agent_id: String,
) -> Result<Vec<ChatMessageDto>, String> {
    engine
        .chat
        .list_messages(&agent_id)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn chat_send_message(
    engine: State<'_, LocalEngine>,
    agent_id: String,
    content: String,
) -> Result<SendChatMessageResponse, String> {
    engine
        .chat
        .send_message(&agent_id, &content, "desktop", None, None)
        .await
        .map_err(map_err)
}

#[tauri::command]
async fn chat_clear_messages(
    engine: State<'_, LocalEngine>,
    agent_id: String,
) -> Result<(), String> {
    engine
        .chat
        .clear_messages(&agent_id)
        .await
        .map_err(map_err)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new(
                    "ai_workbench_desktop=info,local_engine=info,edge_runtime=info",
                )
            }),
        )
        .try_init();
    local_engine::init_tls_crypto_provider();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let storage = WorkbenchStoragePaths::default_home()
                .expect("failed to initialize ~/ai-workbench storage root");
            // 兜底加密主密钥文件与 ~/ai-workbench 物理隔离，存放在系统私有应用数据目录
            let key_fallback_dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| std::env::temp_dir().join("ai-workbench-desktop-keys"));
            let edge = EdgeRuntime::new_with_storage_and_store(
                storage.clone(),
                std::sync::Arc::new(edge_runtime::credentials::OsKeychainStore::new()),
            );

            let engine = tauri::async_runtime::block_on(LocalEngine::open(
                storage.clone(),
                &key_fallback_dir,
                edge,
            ))
            .expect("failed to initialize local workbench engine");

            // 将后台引擎事件（飞书消息实时同步、机器人连接状态变化、数据变更）实时推送到桌面前端
            let app_handle = app.handle().clone();
            let mut rx = engine.subscribe_events();
            tauri::async_runtime::spawn(async move {
                while let Ok(evt) = rx.recv().await {
                    let _ = app_handle.emit("workbench:engine-event", &evt);
                }
            });

            // 启动所有已启用飞书机器人的官方 WebSocket 长连接
            let bg_engine = engine.clone();
            tauri::async_runtime::spawn(async move {
                bg_engine.start_background_services().await;
            });

            tracing::info!(
                storage_root = %storage.root_dir().display(),
                "started AI Workbench standalone local desktop runtime"
            );
            app.manage(engine);

            // 可选客户端自测入口：仅当显式设置 WORKBENCH_CLIENT_E2E_SCENARIO=data_prep_item:<seq> 时生效，
            // 在真实 AI Workbench.app 的 WKWebView 内执行真实 DOM 点击（完整经过 React -> Tauri IPC -> LocalEngine）。
            if let Ok(scenario) = std::env::var("WORKBENCH_CLIENT_E2E_SCENARIO") {
                let scenario = scenario.trim().to_string();
                if let Some(seq_str) = scenario.strip_prefix("data_prep_item:") {
                    if let Ok(target_seq) = seq_str.trim().parse::<u32>() {
                        let e2e_handle = app.handle().clone();
                        tauri::async_runtime::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_millis(2800)).await;
                            if let Some(win) = e2e_handle.get_webview_window("main") {
                                let js = format!(
                                    r#"(async () => {{
                                      const wait = (ms) => new Promise(r => setTimeout(r, ms));
                                      const clickText = async (txt, selectors, timeoutMs = 10000) => {{
                                        const end = Date.now() + timeoutMs;
                                        while (Date.now() < end) {{
                                          const els = Array.from(document.querySelectorAll(selectors));
                                          const hit = els.find(el => (el.innerText || '').trim().includes(txt) && el.offsetParent !== null && el.getBoundingClientRect().width > 20 && el.getBoundingClientRect().height < 110);
                                          if (hit) {{ hit.click(); return true; }}
                                          await wait(250);
                                        }}
                                        return false;
                                      }};
                                      await clickText('需求拆分与用例', 'button, a');
                                      await wait(700);
                                      await clickText('智课学生端成长页需求文档', 'button, div');
                                      await wait(700);
                                      await clickText('造测试数据与飞书账本', 'button, [role="tab"]');
                                      const tag = '#{target_seq}';
                                      const endItem = Date.now() + 12000;
                                      while (Date.now() < endItem) {{
                                        const badge = Array.from(document.querySelectorAll('span')).find(s => (s.textContent || '').trim() === tag);
                                        const row = badge && badge.parentElement && badge.parentElement.parentElement;
                                        if (row) {{
                                          row.scrollIntoView({{ behavior: 'instant', block: 'center' }});
                                          await wait(400);
                                          const runBtn = Array.from(row.querySelectorAll('button')).find(b => (b.textContent || '').includes('AI 执行'));
                                          if (runBtn) {{ runBtn.click(); break; }}
                                        }}
                                        await wait(300);
                                      }}
                                    }})();"#,
                                );
                                let _ = win.eval(&js);
                            }
                        });
                    }
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            storage_get_paths,
            storage_export_file,
            storage_save_custom_script,
            edge_get_runtime_status,
            edge_list_local_devices,
            edge_capture_device,
            edge_control_device,
            edge_list_device_apps,
            edge_update_device_policy,
            edge_owner_force_revoke,
            edge_list_authorized_workspaces,
            edge_authorize_code_dir,
            edge_pick_and_authorize_code_dir,
            edge_run_env_doctor,
            edge_inspect_host_readiness,
            edge_auto_provision_and_debug,
            edge_discover_coding_clis,
            edge_set_sleep_inhibitor,
            system_open_external_url,
            system_open_local_path,
            models_list,
            models_create,
            models_update,
            models_set_default,
            models_delete,
            models_probe,
            models_discover_remote,
            models_run_benchmark,
            models_latest_benchmark,
            skills_list,
            skills_create,
            skills_update,
            skills_delete,
            skills_pick_and_import_archive,
            skills_import_archive_base64,
            mcp_list,
            mcp_create,
            mcp_update,
            mcp_delete,
            mcp_probe,
            agents_list,
            agents_create,
            agents_update,
            agents_clone,
            agents_set_enabled,
            agents_delete,
            agents_bind_feishu_bot,
            feishu_bots_list,
            feishu_bots_create,
            feishu_bots_update,
            feishu_bots_delete,
            feishu_bots_probe,
            feishu_bots_bind_agent,
            feishu_bots_connect,
            feishu_bots_disconnect,
            feishu_bots_send_test_notification,
            requirements_list,
            requirements_split,
            requirements_split_feishu_doc,
            requirements_resplit,
            requirements_queue_resplit_job,
            requirements_publish_feishu_mindmap,
            requirements_queue_import_job,
            requirements_list_import_jobs,
            requirements_delete_import_job,
            requirements_clear_failed_import_jobs,
            requirements_retry_import_job,
            requirements_approve_baseline,
            requirements_list_baselines,
            requirements_withdraw_baseline,
            requirements_list_sync_operations,
            requirements_retry_sync_operation,
            requirements_delete,
            test_cases_list,
            test_cases_create,
            test_cases_update,
            test_cases_archive,
            test_cases_revisions,
            test_cases_preflight,
            test_cases_delete,
            case_edit_create_session,
            case_edit_list_sessions,
            case_edit_get_session,
            case_edit_send_message,
            case_edit_apply_proposal,
            case_edit_reject_proposal,
            test_credentials_list,
            test_credentials_create,
            test_credentials_delete,
            test_data_list_plans,
            test_data_get_plan,
            test_data_delete_plan,
            test_data_import_feishu_accounts,
            test_data_generate_plan,
            test_data_upsert_item,
            test_data_update_accounts,
            test_data_delete_item,
            test_data_execute_plan,
            test_data_start_execute_plan,
            test_data_cancel_plan,
            test_data_publish_feishu,
            test_runs_list,
            test_runs_detail,
            test_runs_execute_web,
            test_runs_execute_device,
            test_runs_execute_batch,
            test_runs_start_batch,
            test_runs_list_batches,
            test_runs_get_batch,
            test_runs_cancel_batch,
            test_runs_cancel,
            test_runs_diagnose_failure,
            test_runs_export_report,
            test_runs_wasm_assertion,
            test_runs_delete,
            chat_list_messages,
            chat_send_message,
            chat_clear_messages,
        ])
        .run(tauri::generate_context!())
        .expect("error while running AI Workbench desktop application");
}
