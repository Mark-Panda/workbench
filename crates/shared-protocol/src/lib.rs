use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// 统一成功响应信封（见 03 API 专册 §3.1 与 p0-test-runs.openapi.yaml）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiSuccess<T> {
    pub code: &'static str,
    pub message: String,
    pub request_id: String,
    pub data: T,
}

impl<T> ApiSuccess<T> {
    pub fn ok(request_id: String, data: T) -> Self {
        Self {
            code: "OK",
            message: "success".to_string(),
            request_id,
            data,
        }
    }
}

/// 统一错误响应信封，严禁包含隐藏资源标题、原始凭据或内部异常堆栈。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiErrorBody {
    pub code: String,
    pub message: String,
    pub request_id: String,
}

/// 稳定业务错误码（英文大写下划线）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    AuthRequired,
    AuthTokenExpired,
    EmailNotVerified,
    InvalidCredentials,
    RbacPermissionDenied,
    ResourceNotFound,
    RunStateConflict,
    IdempotencyConflict,
    CandidateMismatch,
    GateBlocked,
    RunControlStale,
    InvalidRange,
    InvalidRunInput,
    PreconditionRequired,
    TenantQuotaExceeded,
    ServiceUnavailable,
    InvitationInvalid,
    CursorStale,
    Conflict,
    BadRequest,
    ChatopsForbidden,
    InterventionChanged,
    ChatopsActionExpired,
    StepUpRequired,
    ModelInUse,
    ModelConfigStale,
    ModelCapabilityMismatch,
    ModelNotVerified,
    DeviceLockConflict,
    DeviceTransferBlocked,
    DeviceConfigStale,
}

impl ErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AuthRequired => "AUTH_REQUIRED",
            Self::AuthTokenExpired => "AUTH_TOKEN_EXPIRED",
            Self::EmailNotVerified => "EMAIL_NOT_VERIFIED",
            Self::InvalidCredentials => "INVALID_CREDENTIALS",
            Self::RbacPermissionDenied => "RBAC_PERMISSION_DENIED",
            Self::ResourceNotFound => "RESOURCE_NOT_FOUND",
            Self::RunStateConflict => "RUN_STATE_CONFLICT",
            Self::IdempotencyConflict => "IDEMPOTENCY_CONFLICT",
            Self::CandidateMismatch => "CANDIDATE_MISMATCH",
            Self::GateBlocked => "GATE_BLOCKED",
            Self::RunControlStale => "RUN_CONTROL_STALE",
            Self::InvalidRange => "INVALID_RANGE",
            Self::InvalidRunInput => "INVALID_RUN_INPUT",
            Self::PreconditionRequired => "PRECONDITION_REQUIRED",
            Self::TenantQuotaExceeded => "TENANT_QUOTA_EXCEEDED",
            Self::ServiceUnavailable => "SERVICE_UNAVAILABLE",
            Self::InvitationInvalid => "INVITATION_INVALID",
            Self::CursorStale => "CURSOR_STALE",
            Self::Conflict => "CONFLICT",
            Self::BadRequest => "BAD_REQUEST",
            Self::ChatopsForbidden => "CHATOPS_FORBIDDEN",
            Self::InterventionChanged => "INTERVENTION_CHANGED",
            Self::ChatopsActionExpired => "CHATOPS_ACTION_EXPIRED",
            Self::StepUpRequired => "STEP_UP_REQUIRED",
            Self::ModelInUse => "MODEL_IN_USE",
            Self::ModelConfigStale => "MODEL_CONFIG_STALE",
            Self::ModelCapabilityMismatch => "MODEL_CAPABILITY_MISMATCH",
            Self::ModelNotVerified => "MODEL_NOT_VERIFIED",
            Self::DeviceLockConflict => "DEVICE_LOCK_CONFLICT",
            Self::DeviceTransferBlocked => "DEVICE_TRANSFER_BLOCKED",
            Self::DeviceConfigStale => "DEVICE_CONFIG_STALE",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Queued,
    Running,
    Pausing,
    PausedManual,
    PausedWaitingDevice,
    PausedWaitingModel,
    WaitingUser,
    WaitingReconcile,
    Stopping,
    Completed,
    Failed,
    Cancelled,
    TimedOut,
}

impl RunStatus {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "queued" => Some(Self::Queued),
            "running" => Some(Self::Running),
            "pausing" => Some(Self::Pausing),
            "paused_manual" => Some(Self::PausedManual),
            "paused_waiting_device" => Some(Self::PausedWaitingDevice),
            "paused_waiting_model" => Some(Self::PausedWaitingModel),
            "waiting_user" => Some(Self::WaitingUser),
            "waiting_reconcile" => Some(Self::WaitingReconcile),
            "stopping" => Some(Self::Stopping),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            "timed_out" => Some(Self::TimedOut),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Pausing => "pausing",
            Self::PausedManual => "paused_manual",
            Self::PausedWaitingDevice => "paused_waiting_device",
            Self::PausedWaitingModel => "paused_waiting_model",
            Self::WaitingUser => "waiting_user",
            Self::WaitingReconcile => "waiting_reconcile",
            Self::Stopping => "stopping",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisibilityScope {
    Private,
    Project,
}

impl VisibilityScope {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "private" => Some(Self::Private),
            "project" => Some(Self::Project),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Project => "project",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunCountsDto {
    pub total: u64,
    pub passed: u64,
    pub failed: u64,
    pub completed: u64,
    pub unknown: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSummaryDto {
    pub test_run_id: String,
    pub name: String,
    pub status: RunStatus,
    pub visibility_scope: VisibilityScope,
    pub deadline_at: Option<DateTime<Utc>>,
    pub projection_version: i64,
    pub observed_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    pub cleanup_pending: bool,
    pub counts: RunCountsDto,
    pub allowed_actions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunListDto {
    pub items: Vec<RunSummaryDto>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveStepDto {
    pub execution_id: String,
    pub case_id: String,
    pub current_step: u32,
    pub total_steps: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveMatrixDto {
    pub run: RunSummaryDto,
    pub stream_cursor: String,
    pub active_steps: Vec<ActiveStepDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressEventDto {
    pub run: RunSummaryDto,
    pub active_steps: Vec<ActiveStepDto>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResyncReason {
    CursorExpired,
    StreamGap,
    ProjectionRebuilt,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResyncEventDto {
    pub reason: ResyncReason,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceItemDto {
    pub artifact_id: String,
    pub content_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrozenItemReportDto {
    pub execution_id: String,
    pub case_id: String,
    pub case_record_id: String,
    pub case_revision: i32,
    pub title: String,
    pub state: String,
    pub first_outcome: Option<String>,
    pub latest_outcome: Option<String>,
    pub attempt_count: i32,
    #[serde(default)]
    pub acceptance_id: Option<String>,
    #[serde(default)]
    pub frozen_steps: serde_json::Value,
    #[serde(default)]
    pub verdict_reason: Option<String>,
    #[serde(default)]
    pub failure_category: Option<String>,
    #[serde(default)]
    pub execution_path: Option<String>,
    #[serde(default)]
    pub environment_fingerprint: Option<serde_json::Value>,
    #[serde(default)]
    pub artifact_id: Option<String>,
    #[serde(default)]
    pub executed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunReportDto {
    pub run: RunSummaryDto,
    pub evidence: Vec<EvidenceItemDto>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<FrozenItemReportDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptedRunDto {
    pub test_run_id: String,
    pub status: RunStatus,
}

/// 跨服务/流网关传播的实时权限撤销事件（不含敏感内容或凭证）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthzRevocationEvent {
    pub tenant_id: String,
    pub project_id: Option<String>,
    pub user_id: Option<String>,
    pub authz_revision: i64,
}

// ============================================================================
// 边缘运行时与 Tauri 桌面壳共享协议类型（03/04/08 专册，零业务存储依赖）
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceReadiness {
    Ready,
    NeedsAuthorization,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DevicePrivacyHygienePolicy {
    #[serde(default)]
    pub allowed_bundle_ids: Vec<String>,
    #[serde(default = "default_true")]
    pub blur_on_escape: bool,
    #[serde(default = "default_true")]
    pub clear_clipboard_on_release: bool,
    #[serde(default = "default_true")]
    pub force_stop_app_on_release: bool,
    #[serde(default)]
    pub clear_app_data_on_release: bool,
}

fn default_true() -> bool {
    true
}

impl Default for DevicePrivacyHygienePolicy {
    fn default() -> Self {
        Self {
            allowed_bundle_ids: Vec::new(),
            blur_on_escape: true,
            clear_clipboard_on_release: true,
            force_stop_app_on_release: true,
            clear_app_data_on_release: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalDeviceSummary {
    pub edge_ref: String,
    pub attach_session_id: String,
    pub platform: String,
    pub display_name: String,
    pub masked_identity: String,
    pub readiness: DeviceReadiness,
    pub readiness_reason: String,
    pub capabilities: Vec<String>,
    pub allow_schedule: bool,
    pub visibility_scope: String,
    pub privacy_policy: DevicePrivacyHygienePolicy,
    pub transport_mode: String,
    pub active_run_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TunnelRuntimeMetrics {
    pub state: String,
    pub rtt_ms: Option<u64>,
    pub gateway_endpoint: Option<String>,
    pub pending_spool: u32,
    pub prevent_sleep: bool,
    pub edge_agent_paired: bool,
    pub os_type: String,
    pub hostname: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DependencyHealthItem {
    pub id: String,
    pub name: String,
    pub status: String,
    pub version: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodingCliKind {
    ClaudeCode,
    Codex,
    GeminiCli,
    OpenCode,
}

/// Local executable discovery only. This does not claim a successful ACP handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodingCliCandidate {
    pub kind: CodingCliKind,
    pub acp_entrypoint_detected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthorizedCodeWorkspace {
    pub workspace_path: String,
    pub isolation_mode: String,
    pub git_branch: Option<String>,
    pub aiignore_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdgeRevokeResult {
    pub edge_ref: String,
    pub revoked_run_id: Option<String>,
    pub hygiene_applied: bool,
    pub reason: String,
}

// ============================================================================
// 边缘反向隧道、WebRTC 信令与实时投屏控制协议（03 §4.2 / 04 §1.1 / 08 §2）
// ============================================================================

/// 跨云端角色（api-orchestrator <-> tunnel-gateway）传播的实时隧道与租约状态变更事件。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TunnelControlEvent {
    pub tenant_id: String,
    pub kind: String,
    pub agent_id: Option<String>,
    pub device_id: Option<String>,
    pub lease_id: Option<String>,
    pub binding_generation: Option<i64>,
    pub lease_epoch: Option<i64>,
    pub reason: String,
    pub privacy_policy: Option<DevicePrivacyHygienePolicy>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub edge_ref: Option<String>,
}

/// 浏览器或工作流向边缘设备下发的受控操作载荷（仅当控制权与绑定代校验通过时转发）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ViewportControlAction {
    ManualPointer {
        kind: String,
        from_x: f32,
        from_y: f32,
        #[serde(default)]
        to_x: Option<f32>,
        #[serde(default)]
        to_y: Option<f32>,
        #[serde(default)]
        duration_ms: Option<u32>,
    },
    ManualInputText {
        text: String,
        #[serde(default)]
        submit: bool,
        #[serde(default)]
        clear_first: bool,
    },
    ManualKey {
        key: String,
    },
    /// 受控浏览器单标签页导航（严禁无限制新建标签页，优先原地复用当前/同站测试标签页）。
    NavigateUrl {
        url: String,
        #[serde(default = "default_reuse_single_tab")]
        reuse_single_tab: bool,
    },
    SyncClipboard {
        text: String,
    },
    InterruptAi {
        reason: String,
    },
    ResumeAi {
        #[serde(default)]
        operator_note: Option<String>,
    },
}

fn default_reuse_single_tab() -> bool {
    true
}

/// 边缘节点 -> 云端 tunnel-gateway 报文。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EdgeToCloudPacket {
    Hello {
        #[serde(default)]
        resume_from_cloud_seq: Option<u64>,
        #[serde(default)]
        app_version: String,
        #[serde(default)]
        hostname: String,
    },
    Heartbeat {
        sent_at_ms: i64,
    },
    Ack {
        seq_id: u64,
    },
    CommandReceipt {
        call_uid: String,
        device_id: String,
        ok: bool,
        summary: String,
        #[serde(default)]
        privacy_blurred: bool,
    },
    HygieneReceipt {
        lease_id: String,
        device_id: String,
        binding_generation: i64,
        ok: bool,
        detail: String,
    },
    ViewportFrame {
        device_id: String,
        width: u32,
        height: u32,
        #[serde(default)]
        privacy_blurred: bool,
        mime_type: String,
        frame_b64: String,
        #[serde(default)]
        caption: Option<String>,
    },
    #[serde(rename = "webrtc_signal")]
    WebRtcSignal {
        device_id: String,
        session_id: String,
        signal: serde_json::Value,
    },
    TelemetryTick {
        device_id: String,
        cpu_pct: f32,
        mem_mb: u32,
        #[serde(default)]
        temp_c: Option<f32>,
        #[serde(default)]
        battery_pct: Option<u8>,
    },
    /// 回合制图片+剪枝控件树（`turn_based`）观测回执。
    ObservationResult {
        request_id: String,
        device_id: String,
        ok: bool,
        width: u32,
        height: u32,
        mime_type: String,
        image_b64: String,
        #[serde(default)]
        dhash_hex: String,
        #[serde(default)]
        ui_tree: Vec<PrunedUiNode>,
        #[serde(default)]
        error: Option<String>,
    },
    /// 类 Skydive 实时流模式（`realtime_stream`）经边缘 dHash 去重后的高时效变化帧。
    StreamFrameObservation {
        stream_id: String,
        device_id: String,
        frame_seq: u64,
        captured_at_ms: i64,
        width: u32,
        height: u32,
        mime_type: String,
        image_b64: String,
        #[serde(default)]
        dhash_hex: String,
        #[serde(default)]
        changed_bits: u32,
        #[serde(default)]
        skipped_static_count: u64,
        #[serde(default)]
        source: String,
    },
    /// 边缘节点完成主动硬件扫描并上报快照后的回执。
    InventoryScanAck {
        request_id: String,
        device_count: usize,
    },
}

/// 边缘剪枝后的可交互控件树节点（`ref_id: e1..e120`，仅含必要布局与文案，绝不携带输入密码框明文）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrunedUiNode {
    pub ref_id: String,
    pub role: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub content_desc: String,
    #[serde(default)]
    pub resource_id: String,
    #[serde(default)]
    pub clickable: bool,
    pub bounds: [u32; 4],
    pub center_x: f32,
    pub center_y: f32,
}

/// 云端 tunnel-gateway -> 边缘节点报文。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CloudToEdgePacket {
    Welcome {
        agent_id: String,
        connection_epoch: i64,
        resumed_count: usize,
    },
    Ack {
        seq_id: u64,
    },
    Ping {
        sent_at_ms: i64,
    },
    ControlCommand {
        seq_id: u64,
        call_uid: String,
        device_id: String,
        binding_generation: i64,
        lease_id: String,
        lease_epoch: i64,
        command: ViewportControlAction,
        #[serde(default)]
        platform: Option<String>,
        #[serde(default)]
        edge_ref: Option<String>,
    },
    ReleaseAndHygiene {
        seq_id: u64,
        lease_id: String,
        device_id: String,
        binding_generation: i64,
        privacy_policy: DevicePrivacyHygienePolicy,
        reason: String,
        #[serde(default)]
        platform: Option<String>,
        #[serde(default)]
        edge_ref: Option<String>,
    },
    #[serde(rename = "webrtc_signal")]
    WebRtcSignal {
        device_id: String,
        session_id: String,
        signal: serde_json::Value,
        #[serde(default)]
        platform: Option<String>,
        #[serde(default)]
        edge_ref: Option<String>,
    },
    ViewportSubscribe {
        device_id: String,
        active_viewers: usize,
        #[serde(default)]
        platform: Option<String>,
        #[serde(default)]
        edge_ref: Option<String>,
    },
    /// 云端 Agent 请求采集一帧高清图片（可选附带剪枝控件树）。
    CaptureObservation {
        request_id: String,
        device_id: String,
        mode: String,
        #[serde(default)]
        include_ui_tree: bool,
        #[serde(default = "default_observation_max_width")]
        max_width: u32,
        #[serde(default)]
        platform: Option<String>,
        #[serde(default)]
        edge_ref: Option<String>,
    },
    /// 云端 Agent 启停类 Skydive 边缘实时帧流（dHash 本地去重 + 关键帧连续推送）。
    StreamObservationControl {
        stream_id: String,
        device_id: String,
        active: bool,
        #[serde(default = "default_stream_fps")]
        target_fps: u8,
        #[serde(default = "default_dhash_threshold")]
        dhash_threshold: u8,
        #[serde(default = "default_observation_max_width")]
        max_width: u32,
        #[serde(default)]
        platform: Option<String>,
        #[serde(default)]
        edge_ref: Option<String>,
    },
    /// 云端主动触发边缘节点立即扫描本地物理硬件并重新上报实时库存快照。
    RequestInventoryScan {
        request_id: String,
    },
    SessionRevoked {
        reason: String,
    },
}

fn default_observation_max_width() -> u32 {
    960
}

fn default_stream_fps() -> u8 {
    4
}

fn default_dhash_threshold() -> u8 {
    4
}

/// 浏览器投屏 WSS -> tunnel-gateway 客户端指令（03 专册 §4.2）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ViewportClientCommand {
    #[serde(rename = "webrtc_signal")]
    WebRtcSignal {
        signal: serde_json::Value,
    },
    InterruptAi {
        reason: String,
    },
    ResumeAi {
        #[serde(default)]
        operator_note: Option<String>,
    },
    ManualPointer {
        kind: String,
        from: NormalizedPoint,
        #[serde(default)]
        to: Option<NormalizedPoint>,
        #[serde(default)]
        duration_ms: Option<u32>,
    },
    ManualInputText {
        text: String,
        #[serde(default)]
        submit: bool,
        #[serde(default)]
        clear_first: bool,
    },
    ManualKey {
        key: String,
    },
    SyncClipboard {
        text: String,
    },
    RequestSnapshot,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct NormalizedPoint {
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ViewportViewerInfo {
    pub id: String,
    pub name: String,
}

/// tunnel-gateway -> 浏览器投屏 WSS 事件帧（03 专册 §4.2）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ViewportServerEvent {
    StreamMeta {
        width: u32,
        height: u32,
        transport: String,
        privacy_blurred: bool,
        edge_online: bool,
    },
    #[serde(rename = "webrtc_signal")]
    WebRtcSignal {
        from_edge_id: String,
        signal: serde_json::Value,
    },
    ControlState {
        mode: String,
        can_control: bool,
        controller_user_id: Option<String>,
        lease_id: Option<String>,
        lease_epoch: Option<i64>,
        viewers: Vec<ViewportViewerInfo>,
    },
    FrameUpdate {
        width: u32,
        height: u32,
        privacy_blurred: bool,
        mime_type: String,
        frame_b64: String,
        #[serde(default)]
        caption: Option<String>,
    },
    CommandAck {
        call_uid: String,
        ok: bool,
        summary: String,
        #[serde(default)]
        privacy_blurred: bool,
    },
    TelemetryTick {
        cpu_pct: f32,
        mem_mb: u32,
        #[serde(default)]
        temp_c: Option<f32>,
        #[serde(default)]
        battery_pct: Option<u8>,
    },
    ControlRejected {
        code: String,
        message: String,
    },
    SessionClosed {
        reason: String,
    },
}
