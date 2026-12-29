pub mod storage;

pub use storage::{StoragePathsInfo, WorkbenchStoragePaths};

use serde::{Deserialize, Serialize};

// ============================================================================
// 本地桌面端与边缘硬件运行时共享协议类型（零云端、零业务存储依赖）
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
pub struct LocalRuntimeStatus {
    pub mode: String,
    pub prevent_sleep: bool,
    pub os_type: String,
    pub hostname: String,
    pub local_device_count: usize,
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

/// 本地受控设备操作载荷（Android ADB / HarmonyOS HDC / macOS & Windows 宿主机 / 本地浏览器）。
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
    NavigateUrl {
        url: String,
        #[serde(default = "default_reuse_single_tab")]
        reuse_single_tab: bool,
    },
    LaunchApp {
        bundle_name: String,
        #[serde(default)]
        ability_name: Option<String>,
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

/// 剪枝后的可交互控件树节点（`ref_id: e1..e120`）。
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

/// 本地硬件驱动与感知层输出帧/观测结果（供 `edge-runtime` 与 `local-engine` 共享）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EdgeToCloudPacket {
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
    TelemetryTick {
        device_id: String,
        cpu_pct: f32,
        mem_mb: u32,
        #[serde(default)]
        temp_c: Option<f32>,
        #[serde(default)]
        battery_pct: Option<u8>,
    },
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
}

/// 单次本地设备截图与控件树观测 DTO（返回给前端或本地测试 Agent）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalDeviceObservation {
    pub edge_ref: String,
    pub ok: bool,
    pub width: u32,
    pub height: u32,
    pub mime_type: String,
    pub image_b64: String,
    pub dhash_hex: String,
    pub ui_tree: Vec<PrunedUiNode>,
    pub error: Option<String>,
}

/// 本地设备单次操作结果 DTO。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalDeviceActionResult {
    pub edge_ref: String,
    pub ok: bool,
    pub summary: String,
    pub privacy_blurred: bool,
}

/// 宿主机自动化测试依赖包检测条目。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostPackageCheckItem {
    pub id: String,
    pub name: String,
    pub target_platform: String,
    pub required_for_connected: bool,
    pub status: String, // "ready" | "missing" | "needs_authorization"
    pub installed_path: Option<String>,
    pub version: Option<String>,
    pub auto_installable: bool,
    pub detail: String,
}

/// 单台连接设备的自动调试通讯校验项。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceDebugCheckStep {
    pub check_name: String,
    pub ok: bool,
    pub detail: String,
}

/// 单台连接设备的自动调试与通讯验证报告。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceAutoDebugReport {
    pub edge_ref: String,
    pub display_name: String,
    pub platform: String,
    pub comm_ok: bool,
    pub action_taken: String,
    pub next_hint: Option<String>,
    pub checks: Vec<DeviceDebugCheckStep>,
}

/// 宿主机依赖自动检测、按设备自动安装及连接设备自动调试综合报告。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostProvisionReport {
    pub connected_platforms: Vec<String>,
    pub packages: Vec<HostPackageCheckItem>,
    pub installed_actions: Vec<String>,
    pub device_reports: Vec<DeviceAutoDebugReport>,
    pub all_connected_ready: bool,
    pub summary: String,
}
