use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anyhow::Result;
use shared_protocol::{
    AuthorizedCodeWorkspace, DependencyHealthItem, DevicePrivacyHygienePolicy, EdgeRevokeResult,
    EdgeToCloudPacket, HostProvisionReport, LocalDeviceActionResult, LocalDeviceObservation,
    LocalDeviceSummary, LocalRuntimeStatus, PrunedUiNode, ViewportControlAction,
    WorkbenchStoragePaths,
};
use tokio::sync::{mpsc, Mutex as AsyncMutex};

use crate::credentials::{CredentialStore, OsKeychainStore};
use crate::discovery::HardwareDiscovery;
use crate::doctor::run_environment_doctor;
use crate::executor::EdgeDeviceExecutor;
use crate::mobile_driver::HardwareDeviceExecutor;
use crate::perception::{capture_observation, SkydiveStreamManager};
use crate::sleep_guard::SleepInhibitor;
use crate::workspace_sandbox::validate_and_register_workspace;

/// 本地 Skydive 实时流最新帧快照与去重统计。
#[derive(Debug, Clone)]
pub struct SkydiveFrameSnapshot {
    pub stream_id: String,
    pub frame_seq: u64,
    pub captured_at_ms: i64,
    pub width: u32,
    pub height: u32,
    pub mime_type: String,
    pub image_b64: String,
    pub dhash_hex: String,
    pub changed_bits: u32,
    pub frames_observed: u64,
    pub frames_skipped_static: u64,
    pub source: String,
}

#[derive(Default)]
struct SkydiveStreamBuffer {
    latest: Option<SkydiveFrameSnapshot>,
    frames_observed: u64,
    frames_skipped_static: u64,
}

static ACTIVE_TMP_DIR: RwLock<Option<PathBuf>> = RwLock::new(None);

/// 获取当前受控临时文件目录（始终落盘在 `~/ai-workbench/tmp` 或测试隔离的 `<storage_root>/tmp` 内）。
pub fn workbench_tmp_dir() -> PathBuf {
    if let Ok(guard) = ACTIVE_TMP_DIR.read() {
        if let Some(ref dir) = *guard {
            let _ = std::fs::create_dir_all(dir);
            return dir.clone();
        }
    }
    if let Ok(paths) = WorkbenchStoragePaths::default_home() {
        let dir = paths.tmp_dir();
        let _ = std::fs::create_dir_all(&dir);
        return dir;
    }
    let fallback = std::env::temp_dir().join("ai-workbench-tmp");
    let _ = std::fs::create_dir_all(&fallback);
    fallback
}

/// 纯本地桌面端硬件与设备运行时内核（所有临时文件与授权工作区严格限制在 `~/ai-workbench` 内）。
#[derive(Clone)]
pub struct EdgeRuntime {
    storage: WorkbenchStoragePaths,
    credentials: Arc<dyn CredentialStore>,
    discovery: Arc<Mutex<HardwareDiscovery>>,
    executor: Arc<HardwareDeviceExecutor>,
    skydive: Arc<SkydiveStreamManager>,
    skydive_buffers: Arc<AsyncMutex<HashMap<String, Arc<AsyncMutex<SkydiveStreamBuffer>>>>>,
    sleep_guard: Arc<Mutex<SleepInhibitor>>,
    authorized_workspaces: Arc<Mutex<Vec<AuthorizedCodeWorkspace>>>,
}

impl Default for EdgeRuntime {
    fn default() -> Self {
        Self::new_with_os_keychain()
    }
}

impl EdgeRuntime {
    pub fn new_with_os_keychain() -> Self {
        let storage = WorkbenchStoragePaths::default_home().unwrap_or_else(|_| {
            WorkbenchStoragePaths::from_root(std::env::temp_dir().join("ai-workbench"))
                .expect("init fallback storage root")
        });
        Self::new_with_storage_and_store(storage, Arc::new(OsKeychainStore::new()))
    }

    pub fn new_with_store(credentials: Arc<dyn CredentialStore>) -> Self {
        let storage = WorkbenchStoragePaths::default_home().unwrap_or_else(|_| {
            WorkbenchStoragePaths::from_root(std::env::temp_dir().join("ai-workbench"))
                .expect("init fallback storage root")
        });
        Self::new_with_storage_and_store(storage, credentials)
    }

    pub fn new_with_storage_and_store(
        storage: WorkbenchStoragePaths,
        credentials: Arc<dyn CredentialStore>,
    ) -> Self {
        if let Ok(mut guard) = ACTIVE_TMP_DIR.write() {
            *guard = Some(storage.tmp_dir());
        }
        Self {
            storage,
            credentials,
            discovery: Arc::new(Mutex::new(HardwareDiscovery::default())),
            executor: Arc::new(HardwareDeviceExecutor::default()),
            skydive: Arc::new(SkydiveStreamManager::default()),
            skydive_buffers: Arc::new(AsyncMutex::new(HashMap::new())),
            sleep_guard: Arc::new(Mutex::new(SleepInhibitor::default())),
            authorized_workspaces: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn storage_paths(&self) -> &WorkbenchStoragePaths {
        &self.storage
    }

    pub fn credential_store(&self) -> Arc<dyn CredentialStore> {
        Arc::clone(&self.credentials)
    }

    pub fn get_runtime_status(&self) -> LocalRuntimeStatus {
        let prevent_sleep = self
            .sleep_guard
            .lock()
            .map(|g| g.is_active())
            .unwrap_or(false);
        let hostname = std::env::var("HOSTNAME")
            .or_else(|_| std::env::var("COMPUTERNAME"))
            .unwrap_or_else(|_| "workbench-desktop".to_string());
        let local_device_count = self.list_local_devices().len();

        LocalRuntimeStatus {
            mode: "local_standalone".to_string(),
            prevent_sleep,
            os_type: std::env::consts::OS.to_string(),
            hostname,
            local_device_count,
        }
    }

    pub fn list_local_devices(&self) -> Vec<LocalDeviceSummary> {
        let devices = self
            .discovery
            .lock()
            .map(|mut d| d.scan_local_devices())
            .unwrap_or_default();
        for dev in &devices {
            self.executor
                .remember_route(&dev.edge_ref, Some(&dev.platform), Some(&dev.edge_ref));
        }
        devices
    }

    pub fn update_device_policy(
        &self,
        edge_ref: &str,
        allow_schedule: bool,
        visibility_scope: &str,
        privacy_policy: DevicePrivacyHygienePolicy,
    ) -> Result<(), String> {
        let mut guard = self
            .discovery
            .lock()
            .map_err(|_| "edge discovery lock poisoned".to_string())?;
        guard.update_policy(edge_ref, allow_schedule, visibility_scope, privacy_policy)
    }

    /// 机主最高主权：立即切断设备调度权限并触发本地洗消。
    pub fn owner_force_revoke(&self, edge_ref: &str, reason: &str) -> EdgeRevokeResult {
        let revoked_run_id = self
            .discovery
            .lock()
            .ok()
            .and_then(|mut d| d.owner_force_revoke(edge_ref));
        EdgeRevokeResult {
            edge_ref: edge_ref.to_string(),
            revoked_run_id,
            hygiene_applied: true,
            reason: reason.to_string(),
        }
    }

    /// 直接对本机设备（Android ADB / HarmonyOS HDC / 宿主机 PC / 本地浏览器）执行单步操作。
    pub fn execute_device_action(
        &self,
        edge_ref: &str,
        platform: Option<&str>,
        command: &ViewportControlAction,
    ) -> LocalDeviceActionResult {
        self.executor
            .remember_route(edge_ref, platform, Some(edge_ref));
        let (ok, summary, privacy_blurred) = self.executor.execute_control(edge_ref, command);
        LocalDeviceActionResult {
            edge_ref: edge_ref.to_string(),
            ok,
            summary,
            privacy_blurred,
        }
    }

    /// 直接采集本机设备的高清截图与剪枝控件树。
    pub fn capture_device_observation(
        &self,
        edge_ref: &str,
        platform: Option<&str>,
        include_ui_tree: bool,
        max_width: u32,
    ) -> LocalDeviceObservation {
        self.executor
            .remember_route(edge_ref, platform, Some(edge_ref));
        let target = self.executor.resolve_physical_target(edge_ref);
        let req_id = format!("obs_{}", ulid::Ulid::generate());
        match capture_observation(
            &req_id,
            edge_ref,
            target,
            "turn_based",
            include_ui_tree,
            max_width,
        ) {
            EdgeToCloudPacket::ObservationResult {
                ok,
                width,
                height,
                mime_type,
                image_b64,
                dhash_hex,
                ui_tree,
                error,
                ..
            } => LocalDeviceObservation {
                edge_ref: edge_ref.to_string(),
                ok,
                width,
                height,
                mime_type,
                image_b64,
                dhash_hex,
                ui_tree,
                error,
            },
            _ => LocalDeviceObservation {
                edge_ref: edge_ref.to_string(),
                ok: false,
                width: 0,
                height: 0,
                mime_type: "image/jpeg".to_string(),
                image_b64: String::new(),
                dhash_hex: String::new(),
                ui_tree: Vec::new(),
                error: Some("unexpected observation response".to_string()),
            },
        }
    }

    /// 轻量纯控件树采集（供 Skydive 混合实时流模式按需挂载 `e1..e120` 精确锚定坐标）。
    pub fn capture_ui_tree_only(&self, edge_ref: &str, platform: Option<&str>) -> Vec<PrunedUiNode> {
        self.executor
            .remember_route(edge_ref, platform, Some(edge_ref));
        let target = self.executor.resolve_physical_target(edge_ref);
        let req_id = format!("uitree_{}", ulid::Ulid::generate());
        match capture_observation(&req_id, edge_ref, target, "ui_tree_only", true, 960) {
            EdgeToCloudPacket::ObservationResult { ui_tree, .. } => ui_tree,
            _ => Vec::new(),
        }
    }

    /// 启动本地 Skydive 实时帧流感知（8x8 dHash 边缘静止帧去重，持续缓冲最新变化帧）。
    pub async fn start_skydive_stream(
        &self,
        edge_ref: &str,
        platform: Option<&str>,
        target_fps: u8,
        dhash_threshold: u8,
        max_width: u32,
    ) -> String {
        self.executor
            .remember_route(edge_ref, platform, Some(edge_ref));
        let target = self.executor.resolve_physical_target(edge_ref);
        let stream_id = format!("sky_{}", ulid::Ulid::generate());
        let buf = Arc::new(AsyncMutex::new(SkydiveStreamBuffer::default()));
        self.skydive_buffers
            .lock()
            .await
            .insert(stream_id.clone(), Arc::clone(&buf));

        let (tx, mut rx) = mpsc::unbounded_channel::<EdgeToCloudPacket>();
        let buf_writer = Arc::clone(&buf);
        tokio::spawn(async move {
            while let Some(pkt) = rx.recv().await {
                if let EdgeToCloudPacket::StreamFrameObservation {
                    stream_id,
                    frame_seq,
                    captured_at_ms,
                    width,
                    height,
                    mime_type,
                    image_b64,
                    dhash_hex,
                    changed_bits,
                    skipped_static_count,
                    source,
                    ..
                } = pkt
                {
                    let mut guard = buf_writer.lock().await;
                    guard.frames_observed = guard.frames_observed.saturating_add(1);
                    guard.frames_skipped_static = skipped_static_count;
                    guard.latest = Some(SkydiveFrameSnapshot {
                        stream_id,
                        frame_seq,
                        captured_at_ms,
                        width,
                        height,
                        mime_type,
                        image_b64,
                        dhash_hex,
                        changed_bits,
                        frames_observed: guard.frames_observed,
                        frames_skipped_static: guard.frames_skipped_static,
                        source,
                    });
                }
            }
        });

        self.skydive
            .handle_control(
                &stream_id,
                edge_ref,
                true,
                target_fps,
                dhash_threshold,
                max_width,
                target,
                tx,
            )
            .await;
        stream_id
    }

    /// 等待并获取 Skydive 流中序号大于 `after_seq` 的最新变化帧（超时则返回当前最新缓冲帧）。
    pub async fn wait_skydive_frame(
        &self,
        stream_id: &str,
        after_seq: u64,
        wait_timeout: Duration,
    ) -> Option<SkydiveFrameSnapshot> {
        let buf = self.skydive_buffers.lock().await.get(stream_id).cloned()?;
        let deadline = tokio::time::Instant::now() + wait_timeout;
        loop {
            {
                let guard = buf.lock().await;
                if let Some(ref snap) = guard.latest {
                    if snap.frame_seq > after_seq {
                        return Some(snap.clone());
                    }
                }
            }
            if tokio::time::Instant::now() >= deadline {
                let guard = buf.lock().await;
                return guard.latest.clone();
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    }

    pub async fn stop_skydive_stream(&self, stream_id: &str) {
        let (tx, _rx) = mpsc::unbounded_channel();
        self.skydive
            .handle_control(stream_id, "", false, 1, 4, 960, None, tx)
            .await;
        self.skydive_buffers.lock().await.remove(stream_id);
    }

    /// 检测当前宿主机自动化测试所需依赖包是否齐备（只读检查，不修改环境）。
    pub fn inspect_host_readiness(&self) -> HostProvisionReport {
        crate::provisioner::inspect_host_readiness(self)
    }

    /// 一键自动检测宿主机依赖、按已连接设备自动安装缺失工具包并自动调试连接设备通讯。
    pub fn auto_provision_and_debug(
        &self,
        install_missing: bool,
        requested_platforms: &[String],
    ) -> HostProvisionReport {
        crate::provisioner::auto_provision_and_debug_host(
            self,
            install_missing,
            requested_platforms,
        )
    }

    /// 枚举移动真机上已安装的应用包名（优先返回第三方应用，如 `com.yangcong345.math`）。
    pub fn list_device_apps(&self, edge_ref: &str, platform: Option<&str>) -> Vec<String> {
        self.executor
            .remember_route(edge_ref, platform, Some(edge_ref));
        self.executor.list_installed_apps(edge_ref)
    }

    /// 仅允许授权 `~/ai-workbench/workspace` 下的本地目录。
    pub fn authorize_code_dir(
        &self,
        raw_path: &Path,
        isolation_mode: &str,
    ) -> Result<AuthorizedCodeWorkspace> {
        let registered = validate_and_register_workspace(&self.storage, raw_path, isolation_mode)?;
        if let Ok(mut list) = self.authorized_workspaces.lock() {
            list.retain(|w| w.workspace_path != registered.workspace_path);
            list.push(registered.clone());
        }
        Ok(registered)
    }

    pub fn list_authorized_workspaces(&self) -> Vec<AuthorizedCodeWorkspace> {
        self.authorized_workspaces
            .lock()
            .map(|l| l.clone())
            .unwrap_or_default()
    }

    pub fn run_env_doctor(&self) -> Vec<DependencyHealthItem> {
        run_environment_doctor()
    }

    pub fn set_sleep_inhibitor(&self, enabled: bool) -> bool {
        self.sleep_guard
            .lock()
            .map(|mut s| s.set_enabled(enabled))
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::InMemoryCredentialStore;

    #[test]
    fn runtime_discovers_local_devices_and_applies_owner_revoke() {
        let tmp_root = std::env::temp_dir().join(format!("aiw_rt_test_{}", ulid::Ulid::generate()));
        let storage = WorkbenchStoragePaths::from_root(tmp_root.clone()).unwrap();
        let rt = EdgeRuntime::new_with_storage_and_store(
            storage,
            Arc::new(InMemoryCredentialStore::default()),
        );
        let status = rt.get_runtime_status();
        assert_eq!(status.mode, "local_standalone");

        let devices = rt.list_local_devices();
        assert!(!devices.is_empty());
        let first_ref = devices[0].edge_ref.clone();

        let revoked = rt.owner_force_revoke(&first_ref, "owner reclaimed device");
        assert!(revoked.hygiene_applied);

        let after = rt.list_local_devices();
        let target = after.iter().find(|d| d.edge_ref == first_ref).unwrap();
        assert!(!target.allow_schedule);
        assert_eq!(target.visibility_scope, "owner_only");
        let _ = std::fs::remove_dir_all(&tmp_root);
    }
}
