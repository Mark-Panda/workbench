use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;

use sha2::{Digest, Sha256};
use shared_protocol::{DevicePrivacyHygienePolicy, DeviceReadiness, LocalDeviceSummary};

#[derive(Debug, Clone)]
pub struct LocalPolicyOverride {
    pub allow_schedule: bool,
    pub visibility_scope: String,
    pub privacy_policy: DevicePrivacyHygienePolicy,
    pub active_run_id: Option<String>,
}

/// 供 `InventorySnapshot` 上报云端的完整本地观察条目（含归一化所需稳定硬件标识，绝不直接对未授权前端回显明文序列号）。
#[derive(Debug, Clone)]
pub struct RawObservedDevice {
    pub edge_ref: String,
    pub attach_session_id: String,
    pub platform: String,
    pub identity_kind: String,
    pub identity_value: String,
    pub display_name: String,
    pub os_version: Option<String>,
    pub readiness: DeviceReadiness,
    pub capabilities: Vec<String>,
}

/// 在桌面 GUI（不继承交互式 Shell PATH）与 CLI 环境中统一解析本机工具链路径。
pub fn resolve_tool_binary(
    name: &str,
    env_override: Option<&str>,
    extra_candidates: &[PathBuf],
) -> Option<PathBuf> {
    if let Some(env_key) = env_override {
        if let Ok(explicit) = std::env::var(env_key) {
            let p = PathBuf::from(explicit.trim());
            if p.is_file() {
                return Some(p);
            }
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let common_dirs = [
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
    ];
    for dir in common_dirs {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    for candidate in extra_candidates {
        if candidate.is_file() {
            return Some(candidate.clone());
        }
    }
    None
}

pub fn find_adb_binary() -> Option<PathBuf> {
    let mut extras = Vec::new();
    // 优先检查受控工作区 ~/ai-workbench/tools/android-platform-tools/adb
    if let Ok(storage) = shared_protocol::WorkbenchStoragePaths::default_home() {
        extras.push(
            storage
                .root_dir()
                .join("tools")
                .join("android-platform-tools")
                .join("adb"),
        );
    }
    if let Ok(home) = std::env::var("HOME") {
        extras.push(
            PathBuf::from(home)
                .join("Library")
                .join("Android")
                .join("sdk")
                .join("platform-tools")
                .join("adb"),
        );
    }
    resolve_tool_binary("adb", Some("WORKBENCH_ADB_PATH"), &extras)
}

pub fn find_hdc_binary() -> Option<PathBuf> {
    let mut extras = Vec::new();
    // 优先检查受控工作区 ~/ai-workbench/tools/hdc/hdc
    if let Ok(storage) = shared_protocol::WorkbenchStoragePaths::default_home() {
        extras.push(storage.root_dir().join("tools").join("hdc").join("hdc"));
    }
    extras.push(PathBuf::from(
        "/Applications/DevEco-Studio.app/Contents/sdk/default/openharmony/toolchains/hdc",
    ));
    if let Ok(home) = std::env::var("HOME") {
        let home_path = PathBuf::from(&home);
        // 常见安装位置：DevEco Studio / hap_installer / Command Line Tools / OpenHarmony SDK / Huawei SDK
        extras.push(
            home_path
                .join("Library")
                .join("Caches")
                .join("hap_installer")
                .join("hdc_tools")
                .join("hdc"),
        );
        extras.push(
            home_path
                .join("command-line-tools")
                .join("sdk")
                .join("default")
                .join("openharmony")
                .join("toolchains")
                .join("hdc"),
        );
        extras.push(
            home_path
                .join("Library")
                .join("OpenHarmony")
                .join("Sdk")
                .join("toolchains")
                .join("hdc"),
        );
        // 扫描 ~/Library/OpenHarmony/Sdk/<api-ver>/toolchains/hdc 与 ~/Library/Huawei/Sdk/<ver>/openharmony/toolchains/hdc
        for sdk_root in [
            home_path.join("Library").join("OpenHarmony").join("Sdk"),
            home_path.join("Library").join("Huawei").join("Sdk"),
        ] {
            if let Ok(entries) = std::fs::read_dir(&sdk_root) {
                for entry in entries.flatten() {
                    let base = entry.path();
                    if base.is_dir() {
                        extras.push(base.join("toolchains").join("hdc"));
                        extras.push(base.join("openharmony").join("toolchains").join("hdc"));
                        extras.push(base.join("hmscore").join("toolchains").join("hdc"));
                    }
                }
            }
        }
    }
    resolve_tool_binary("hdc", Some("WORKBENCH_HDC_PATH"), &extras)
}

pub fn find_ffmpeg_binary() -> Option<PathBuf> {
    resolve_tool_binary("ffmpeg", Some("WORKBENCH_FFMPEG_PATH"), &[])
}

pub fn find_scrcpy_binary() -> Option<PathBuf> {
    resolve_tool_binary("scrcpy", Some("WORKBENCH_SCRCPY_PATH"), &[])
}

pub fn find_scrcpy_server_jar() -> Option<(PathBuf, String)> {
    let scrcpy_bin = find_scrcpy_binary();
    let derived_from_bin = scrcpy_bin
        .as_deref()
        .and_then(|p| std::fs::canonicalize(p).ok().or_else(|| Some(p.to_path_buf())))
        .and_then(|p| p.parent().and_then(|d| d.parent()).map(|root| root.join("share").join("scrcpy").join("scrcpy-server")));
    let candidates = [
        std::env::var("WORKBENCH_SCRCPY_SERVER_PATH")
            .ok()
            .map(PathBuf::from),
        derived_from_bin,
        Some(PathBuf::from("/opt/homebrew/share/scrcpy/scrcpy-server")),
        Some(PathBuf::from("/usr/local/share/scrcpy/scrcpy-server")),
    ];
    let server_path = candidates.into_iter().flatten().find(|p| p.is_file())?;

    // 从同版本 scrcpy --version 读取精确服务端版本号（scrcpy Server 要求主版本号严格一致）
    let version = scrcpy_bin
        .and_then(|bin| Command::new(bin).arg("--version").output().ok())
        .filter(|o| o.status.success())
        .and_then(|o| {
            let txt = String::from_utf8_lossy(&o.stdout);
            txt.lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .map(|v| v.trim().to_string())
        })
        .unwrap_or_else(|| "3.1".to_string());

    Some((server_path, version))
}

/// 本地确定性设备与运行槽位发现器（08 专册 §1）。
/// 仅探测本机配置和物理连接（adb / hdc / iOS / 本地预置 Chromium 槽位），严禁扫描网段或上传配对凭据。
#[derive(Default)]
pub struct HardwareDiscovery {
    /// `edge_ref -> attach_session_id`：设备保持接入期间保持稳定，不随重连漂移。
    attach_sessions: HashMap<String, String>,
    policies: HashMap<String, LocalPolicyOverride>,
}

impl HardwareDiscovery {
    pub fn scan_local_devices(&mut self) -> Vec<LocalDeviceSummary> {
        let (summaries, _) = self.scan_both();
        summaries
    }

    pub fn scan_raw_observations(&mut self) -> Vec<RawObservedDevice> {
        let (_, raws) = self.scan_both();
        raws
    }

    fn scan_both(&mut self) -> (Vec<LocalDeviceSummary>, Vec<RawObservedDevice>) {
        let mut summaries = Vec::new();
        let mut raws = Vec::new();

        let (web_s, web_r) = self.probe_playwright_profile();
        summaries.extend(web_s);
        raws.extend(web_r);

        let (host_s, host_r) = self.probe_host_pc_desktop();
        summaries.extend(host_s);
        raws.extend(host_r);

        let (mut adb_s, mut adb_r, mut adb_serials) = self.probe_adb_devices();
        let (hdc_s, hdc_r, hdc_serials) = self.probe_hdc_devices();
        let (ios_s, ios_r, ios_serials) = self.probe_ios_devices();

        // macOS USB 总线辅助诊断：当真机已物理插线但 ADB 读不到任何在线 Android 设备时，
        // 先尝试自愈因 macOS USB bulk-in data overrun 卡死的 ADB FIFO 并重扫一次（20s 冷却防抖）。
        let mut known_serials = adb_serials.clone();
        known_serials.extend(hdc_serials.iter().cloned());
        known_serials.extend(ios_serials.iter().cloned());
        let mut uninitialized_usb = self.probe_uninitialized_usb_mobile_devices(&known_serials);
        let has_ready_android = adb_s
            .iter()
            .any(|d| d.platform == "android" && d.readiness == DeviceReadiness::Ready);
        let has_pending_android_usb = uninitialized_usb.iter().any(|d| d.platform == "android");
        if !has_ready_android && has_pending_android_usb {
            if let Some(adb_bin) = find_adb_binary() {
                if crate::adb_stability::try_recover_stuck_macos_usb_adb(&adb_bin) {
                    let (adb_s2, adb_r2, adb_serials2) = self.probe_adb_devices();
                    adb_s = adb_s2;
                    adb_r = adb_r2;
                    adb_serials = adb_serials2;
                    known_serials = adb_serials;
                    known_serials.extend(hdc_serials.iter().cloned());
                    known_serials.extend(ios_serials.iter().cloned());
                    uninitialized_usb = self.probe_uninitialized_usb_mobile_devices(&known_serials);
                }
            }
        }

        summaries.extend(adb_s);
        raws.extend(adb_r);
        summaries.extend(hdc_s);
        raws.extend(hdc_r);
        summaries.extend(ios_s);
        raws.extend(ios_r);
        summaries.extend(uninitialized_usb);

        // 清理已拔出设备的 attach_session_id（重新插线才会产生新会话）
        let present_refs: std::collections::HashSet<&str> =
            summaries.iter().map(|d| d.edge_ref.as_str()).collect();
        self.attach_sessions
            .retain(|k, _| present_refs.contains(k.as_str()));

        (summaries, raws)
    }

    pub fn update_policy(
        &mut self,
        edge_ref: &str,
        allow_schedule: bool,
        visibility_scope: &str,
        privacy_policy: DevicePrivacyHygienePolicy,
    ) -> Result<(), String> {
        let scope = match visibility_scope {
            "owner_only" | "project" | "tenant" => visibility_scope.to_string(),
            other => return Err(format!("invalid visibility_scope '{other}'")),
        };
        let entry = self
            .policies
            .entry(edge_ref.to_string())
            .or_insert_with(|| LocalPolicyOverride {
                allow_schedule: true,
                visibility_scope: "owner_only".to_string(),
                privacy_policy: DevicePrivacyHygienePolicy::default(),
                active_run_id: None,
            });
        entry.allow_schedule = allow_schedule;
        entry.visibility_scope = scope;
        entry.privacy_policy = privacy_policy;
        Ok(())
    }

    pub fn owner_force_revoke(&mut self, edge_ref: &str) -> Option<String> {
        let entry = self
            .policies
            .entry(edge_ref.to_string())
            .or_insert_with(|| LocalPolicyOverride {
                allow_schedule: false,
                visibility_scope: "owner_only".to_string(),
                privacy_policy: DevicePrivacyHygienePolicy::default(),
                active_run_id: None,
            });
        entry.allow_schedule = false;
        entry.visibility_scope = "owner_only".to_string();
        entry.active_run_id.take()
    }

    fn session_id_for(&mut self, edge_ref: &str) -> String {
        self.attach_sessions
            .entry(edge_ref.to_string())
            .or_insert_with(|| format!("att_{}", ulid::Ulid::generate()))
            .clone()
    }

    fn policy_for(&self, edge_ref: &str) -> LocalPolicyOverride {
        self.policies
            .get(edge_ref)
            .cloned()
            .unwrap_or_else(|| LocalPolicyOverride {
                allow_schedule: true,
                visibility_scope: "owner_only".to_string(),
                privacy_policy: DevicePrivacyHygienePolicy::default(),
                active_run_id: None,
            })
    }

    fn probe_playwright_profile(&mut self) -> (Vec<LocalDeviceSummary>, Vec<RawObservedDevice>) {
        let edge_ref = "web:playwright-default".to_string();
        let attach_session_id = self.session_id_for(&edge_ref);
        let policy = self.policy_for(&edge_ref);
        let chromium_path = find_local_chromium_executable();
        let (readiness, reason, capabilities) = if chromium_path.is_some() {
            (
                DeviceReadiness::Ready,
                "已就绪（本机 Chromium / Playwright 槽位可用）".to_string(),
                vec![
                    "web_playwright".to_string(),
                    "deterministic_assert".to_string(),
                    "screenshot_png".to_string(),
                    "webrtc_h264".to_string(),
                ],
            )
        } else {
            (
                DeviceReadiness::Unavailable,
                "未检测到本机 Chromium 可执行文件，请在环境医生检查 Playwright 浏览器".to_string(),
                vec![],
            )
        };

        let summary = LocalDeviceSummary {
            edge_ref: edge_ref.clone(),
            attach_session_id: attach_session_id.clone(),
            platform: "web".to_string(),
            display_name: "本机Chromium浏览器 (Playwright)".to_string(),
            masked_identity: mask_identity("playwright-default-profile"),
            readiness,
            readiness_reason: reason,
            capabilities: capabilities.clone(),
            allow_schedule: policy.allow_schedule,
            visibility_scope: policy.visibility_scope,
            privacy_policy: policy.privacy_policy,
            transport_mode: "local_edge".to_string(),
            active_run_id: policy.active_run_id,
        };
        let raw = RawObservedDevice {
            edge_ref,
            attach_session_id,
            platform: "web".to_string(),
            identity_kind: "local_profile".to_string(),
            identity_value: "playwright-default-profile".to_string(),
            display_name: "本机Chromium浏览器 (Playwright)".to_string(),
            os_version: Some(std::env::consts::OS.to_string()),
            readiness,
            capabilities,
        };
        (vec![summary], vec![raw])
    }

    fn probe_host_pc_desktop(&mut self) -> (Vec<LocalDeviceSummary>, Vec<RawObservedDevice>) {
        let probe = crate::host_pc_driver::probe_host_pc();
        let edge_ref = probe.edge_ref.clone();
        let attach_session_id = self.session_id_for(&edge_ref);
        // 宿主机 PC 桌面默认仅本人私用且默认不自动对外调度，须机主显式确认放开
        let policy = self
            .policies
            .get(&edge_ref)
            .cloned()
            .unwrap_or_else(|| LocalPolicyOverride {
                allow_schedule: false,
                visibility_scope: "owner_only".to_string(),
                privacy_policy: DevicePrivacyHygienePolicy {
                    allowed_bundle_ids: Vec::new(),
                    blur_on_escape: true,
                    clear_clipboard_on_release: true,
                    force_stop_app_on_release: false,
                    clear_app_data_on_release: false,
                },
                active_run_id: None,
            });

        let (computer_name, host_slug, host_model) = detect_host_identity();
        let display_name = match host_model {
            Some(ref m) if !m.is_empty() => format!("{computer_name} ({m})"),
            _ => format!("{computer_name} ({}x{})", probe.display_width, probe.display_height),
        };

        let (readiness, reason, capabilities) = if probe.screen_recording_granted {
            let mut caps = vec![
                "host_pc_screen".to_string(),
                "screencap_png".to_string(),
                "webrtc_h264".to_string(),
                "clipboard_sync".to_string(),
            ];
            let msg = if probe.accessibility_granted {
                caps.push("host_pc_input".to_string());
                "宿主机屏幕录制与辅助功能权限均已就绪，支持 60fps 实时投屏与键鼠操控".to_string()
            } else {
                "宿主机屏幕录制已就绪（只读投屏可用）；键鼠控制需在系统设置授予「辅助功能」权限"
                    .to_string()
            };
            (DeviceReadiness::Ready, msg, caps)
        } else {
            (
                DeviceReadiness::NeedsAuthorization,
                "需要宿主机系统授予「屏幕录制」与「辅助功能」权限（系统设置 → 隐私与安全性）"
                    .to_string(),
                vec!["clipboard_sync".to_string(), "webrtc_h264".to_string()],
            )
        };

        let summary = LocalDeviceSummary {
            edge_ref: edge_ref.clone(),
            attach_session_id: attach_session_id.clone(),
            platform: probe.platform.clone(),
            display_name: display_name.clone(),
            masked_identity: mask_identity(&format!("{host_slug}:{}", probe.edge_ref)),
            readiness,
            readiness_reason: reason,
            capabilities: capabilities.clone(),
            allow_schedule: policy.allow_schedule,
            visibility_scope: policy.visibility_scope,
            privacy_policy: policy.privacy_policy,
            transport_mode: "local_edge".to_string(),
            active_run_id: policy.active_run_id,
        };
        let raw = RawObservedDevice {
            edge_ref,
            attach_session_id,
            platform: probe.platform,
            identity_kind: "local_profile".to_string(),
            identity_value: format!("host-pc-{host_slug}"),
            display_name,
            os_version: probe.os_version,
            readiness,
            capabilities,
        };
        (vec![summary], vec![raw])
    }

    fn probe_adb_devices(
        &mut self,
    ) -> (
        Vec<LocalDeviceSummary>,
        Vec<RawObservedDevice>,
        std::collections::HashSet<String>,
    ) {
        let mut serials = std::collections::HashSet::new();
        let Some(adb_bin) = find_adb_binary() else {
            return (Vec::new(), Vec::new(), serials);
        };
        let mut adb_cmd = Command::new(&adb_bin);
        #[cfg(target_os = "macos")]
        if std::env::var_os("ADB_LIBUSB").is_none() {
            adb_cmd.env("ADB_LIBUSB", "1");
        }
        let output = match adb_cmd.args(["devices", "-l"]).output() {
            Ok(out) if out.status.success() => out,
            _ => return (Vec::new(), Vec::new(), serials),
        };
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let mut rows = parse_adb_devices_output(&stdout);

        // 清理上一次进程退出遗留的离线回环转发条目（127.0.0.1:* offline），避免污染设备列表
        let mut cleaned_stale_loopback = false;
        for (serial, state, _) in &rows {
            if state != "device" && serial.starts_with("127.0.0.1:") {
                let _ = Command::new(&adb_bin).args(["disconnect", serial]).output();
                cleaned_stale_loopback = true;
            }
        }
        if cleaned_stale_loopback {
            rows.retain(|(s, st, _)| !(st != "device" && s.starts_with("127.0.0.1:")));
        }

        // macOS 下对已就绪的 USB Android 设备自动升级建立 LAN TCP ADB（含双网卡 IP_BOUND_IF 中继），
        // 彻底规避 macOS USB 2.0 Hub 在 scrcpy / screencap 大包传输时触发 data overrun 断连。
        #[cfg(target_os = "macos")]
        {
            let ready_serials: Vec<String> = rows
                .iter()
                .filter(|(_, st, _)| st == "device")
                .map(|(s, _, _)| s.clone())
                .collect();
            let mut promoted_any = false;
            for (serial, state, _) in &rows {
                if state == "device" && !serial.contains(':') {
                    if let Some(tcp_target) =
                        crate::adb_stability::ensure_stable_adb_tcp_for_usb_device(
                            &adb_bin,
                            serial,
                            &ready_serials,
                        )
                    {
                        if !ready_serials.iter().any(|s| s == &tcp_target) {
                            promoted_any = true;
                        }
                    }
                }
            }
            if promoted_any {
                if let Ok(out2) = Command::new(&adb_bin).args(["devices", "-l"]).output() {
                    if out2.status.success() {
                        rows = parse_adb_devices_output(&String::from_utf8_lossy(&out2.stdout));
                    }
                }
            }
        }

        // 记录已有稳定 TCP 通道接管的物理 USB 序列号：既用于去重，也加入 known_serials 避免误报 usb_pending
        let ready_serials_now: Vec<String> = rows
            .iter()
            .filter(|(_, st, _)| st == "device")
            .map(|(s, _, _)| s.clone())
            .collect();
        let superseded_usb_serials: std::collections::HashSet<String> =
            crate::adb_stability::all_known_usb_serials_backed_by_live_tcp(&ready_serials_now)
                .into_iter()
                .collect();
        for usb_ser in &superseded_usb_serials {
            serials.insert(usb_ser.clone());
        }

        let mut parsed = Vec::new();
        let mut raws = Vec::new();
        for (serial, state, model) in rows {
            serials.insert(serial.clone());
            // 若同一部物理真机已有在线的 LAN TCP 通道，隐藏易 data overrun 的 USB 重复项，统一走稳定 TCP
            if !serial.contains(':') && superseded_usb_serials.contains(&serial) {
                continue;
            }
            // 清理已被本进程回环中继接管但残留的旧离线直连 IP 项，避免干扰设备列表
            if state != "device" && serial.contains(':') && !serial.starts_with("127.0.0.1:") {
                if !superseded_usb_serials.is_empty() {
                    continue;
                }
            }
            let edge_ref = format!("android:{serial}");
            let attach_session_id = self.session_id_for(&edge_ref);
            let policy = self.policy_for(&edge_ref);
            let (readiness, reason, capabilities, display_name, os_ver) = match state.as_str() {
                "device" => {
                    let (rich_name, rich_os) = query_adb_device_metadata(&adb_bin, &serial, model.as_deref());
                    (
                        DeviceReadiness::Ready,
                        "USB 调试已授权，可实时投屏、独占操控与自动化回归".to_string(),
                        vec![
                            "adb".to_string(),
                            "touch_input".to_string(),
                            "screencap_png".to_string(),
                            "webrtc_h264".to_string(),
                        ],
                        rich_name,
                        rich_os,
                    )
                }
                "unauthorized" => (
                    DeviceReadiness::NeedsAuthorization,
                    "等待真机屏幕确认「允许 USB 调试」授权".to_string(),
                    vec![],
                    model.unwrap_or_else(|| "Android 真机".to_string()),
                    None,
                ),
                _ => (
                    DeviceReadiness::Unavailable,
                    format!("设备当前状态为 {state}，暂不可用"),
                    vec![],
                    model.unwrap_or_else(|| "Android 真机".to_string()),
                    None,
                ),
            };

            let id_kind = if serial.contains(':') {
                "adb_tcp"
            } else {
                "serial"
            };
            parsed.push(LocalDeviceSummary {
                edge_ref: edge_ref.clone(),
                attach_session_id: attach_session_id.clone(),
                platform: "android".to_string(),
                display_name: display_name.clone(),
                masked_identity: mask_identity(&serial),
                readiness,
                readiness_reason: reason,
                capabilities: capabilities.clone(),
                allow_schedule: policy.allow_schedule,
                visibility_scope: policy.visibility_scope,
                privacy_policy: policy.privacy_policy,
                transport_mode: if serial.contains(':') {
                    "tcp_adb".to_string()
                } else {
                    "usb_adb".to_string()
                },
                active_run_id: policy.active_run_id,
            });
            raws.push(RawObservedDevice {
                edge_ref,
                attach_session_id,
                platform: "android".to_string(),
                identity_kind: id_kind.to_string(),
                identity_value: serial,
                display_name,
                os_version: os_ver,
                readiness,
                capabilities,
            });
        }
        (parsed, raws, serials)
    }

    fn probe_hdc_devices(
        &mut self,
    ) -> (
        Vec<LocalDeviceSummary>,
        Vec<RawObservedDevice>,
        std::collections::HashSet<String>,
    ) {
        let mut serials = std::collections::HashSet::new();
        let Some(hdc_bin) = find_hdc_binary() else {
            return (Vec::new(), Vec::new(), serials);
        };
        let mut cmd = Command::new(&hdc_bin);
        if let Some(parent) = hdc_bin.parent() {
            cmd.env("DYLD_LIBRARY_PATH", parent);
        }
        let output = match cmd.args(["list", "targets", "-v"]).output() {
            Ok(out) if out.status.success() => out,
            _ => return (Vec::new(), Vec::new(), serials),
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut parsed = Vec::new();
        let mut raws = Vec::new();
        for (serial, transport, conn_state) in parse_hdc_targets_verbose_output(&stdout) {
            serials.insert(serial.clone());
            let edge_ref = format!("harmony:{serial}");
            let attach_session_id = self.session_id_for(&edge_ref);
            let policy = self.policy_for(&edge_ref);
            let state_lower = conn_state.to_ascii_lowercase();
            let (readiness, reason, caps, display_name, os_ver) = if state_lower == "connected" {
                let (name, ver) = query_hdc_device_metadata(&hdc_bin, &serial);
                (
                    DeviceReadiness::Ready,
                    format!("HDC 调试通道已就绪（{transport}），可进行实时截屏、控件树感知与自动化测试"),
                    vec![
                        "hdc".to_string(),
                        "touch_input".to_string(),
                        "screencap".to_string(),
                        "uitest_layout".to_string(),
                        "webrtc_h264".to_string(),
                    ],
                    name,
                    ver,
                )
            } else if state_lower.contains("unauth") {
                (
                    DeviceReadiness::NeedsAuthorization,
                    "等待鸿蒙真机屏幕确认「允许 USB 调试」授权（请在手机端点击允许）".to_string(),
                    vec![],
                    format!("HarmonyOS 真机 ({})", &serial[..serial.len().min(6)]),
                    Some("HarmonyOS".to_string()),
                )
            } else {
                (
                    DeviceReadiness::Unavailable,
                    format!("鸿蒙设备当前 HDC 状态为 {conn_state}，暂不可用"),
                    vec![],
                    format!("HarmonyOS 真机 ({})", &serial[..serial.len().min(6)]),
                    Some("HarmonyOS".to_string()),
                )
            };

            parsed.push(LocalDeviceSummary {
                edge_ref: edge_ref.clone(),
                attach_session_id: attach_session_id.clone(),
                platform: "harmony".to_string(),
                display_name: display_name.clone(),
                masked_identity: mask_identity(&serial),
                readiness,
                readiness_reason: reason,
                capabilities: caps.clone(),
                allow_schedule: policy.allow_schedule,
                visibility_scope: policy.visibility_scope,
                privacy_policy: policy.privacy_policy,
                transport_mode: if transport.eq_ignore_ascii_case("TCP") {
                    "tcp_hdc".to_string()
                } else {
                    "usb_hdc".to_string()
                },
                active_run_id: policy.active_run_id,
            });
            raws.push(RawObservedDevice {
                edge_ref,
                attach_session_id,
                platform: "harmony".to_string(),
                identity_kind: "serial".to_string(),
                identity_value: serial,
                display_name,
                os_version: os_ver,
                readiness,
                capabilities: caps,
            });
        }
        (parsed, raws, serials)
    }

    fn probe_ios_devices(
        &mut self,
    ) -> (
        Vec<LocalDeviceSummary>,
        Vec<RawObservedDevice>,
        std::collections::HashSet<String>,
    ) {
        let mut serials = std::collections::HashSet::new();
        #[cfg(target_os = "macos")]
        {
            let Some(bin) = resolve_tool_binary("idevice_id", None, &[]) else {
                return (Vec::new(), Vec::new(), serials);
            };
            let output = match Command::new(&bin).arg("-l").output() {
                Ok(out) if out.status.success() => out,
                _ => return (Vec::new(), Vec::new(), serials),
            };
            let stdout = String::from_utf8_lossy(&output.stdout);
            let mut results = Vec::new();
            let mut raws = Vec::new();
            for udid in stdout
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
            {
                serials.insert(udid.to_string());
                let edge_ref = format!("ios:{udid}");
                let attach_session_id = self.session_id_for(&edge_ref);
                let policy = self.policy_for(&edge_ref);
                results.push(LocalDeviceSummary {
                    edge_ref: edge_ref.clone(),
                    attach_session_id: attach_session_id.clone(),
                    platform: "ios".to_string(),
                    display_name: "iOS / iPadOS 真机".to_string(),
                    masked_identity: mask_identity(udid),
                    readiness: DeviceReadiness::NeedsAuthorization,
                    readiness_reason: "已枚举 USB 连接，自动化前需确认信任状态与开发者模式"
                        .to_string(),
                    capabilities: vec!["usb_enumerated".to_string()],
                    allow_schedule: policy.allow_schedule,
                    visibility_scope: policy.visibility_scope,
                    privacy_policy: policy.privacy_policy,
                    transport_mode: "usbmuxd".to_string(),
                    active_run_id: policy.active_run_id,
                });
                raws.push(RawObservedDevice {
                    edge_ref,
                    attach_session_id,
                    platform: "ios".to_string(),
                    identity_kind: "udid".to_string(),
                    identity_value: udid.to_string(),
                    display_name: "iOS / iPadOS 真机".to_string(),
                    os_version: None,
                    readiness: DeviceReadiness::NeedsAuthorization,
                    capabilities: vec!["usb_enumerated".to_string()],
                });
            }
            (results, raws, serials)
        }
        #[cfg(not(target_os = "macos"))]
        {
            (Vec::new(), Vec::new(), serials)
        }
    }

    /// 仅用于本地桌面端提示：当 macOS USB 总线可见移动终端但尚未开启 USB/HDC 调试时给出明确引导。
    fn probe_uninitialized_usb_mobile_devices(
        &mut self,
        already_discovered: &std::collections::HashSet<String>,
    ) -> Vec<LocalDeviceSummary> {
        #[cfg(target_os = "macos")]
        {
            let output = match Command::new("ioreg")
                .args(["-p", "IOUSB", "-w", "0", "-c", "IOUSBHostDevice"])
                .output()
            {
                Ok(o) if o.status.success() => o,
                _ => return Vec::new(),
            };
            let text = String::from_utf8_lossy(&output.stdout);
            let mut out = Vec::new();
            for (vendor, product, serial) in parse_macos_usb_mobile_devices(&text) {
                if already_discovered.contains(&serial) {
                    continue;
                }
                let is_hdc = product.to_ascii_lowercase().contains("hdc");
                let platform = if vendor.to_ascii_lowercase().contains("apple") {
                    "ios"
                } else if is_hdc {
                    "harmony"
                } else {
                    "android"
                };
                let edge_ref = format!("usb_pending:{serial}");
                let attach_session_id = self.session_id_for(&edge_ref);
                let policy = self.policy_for(&edge_ref);
                let hint = if platform == "ios" {
                    if resolve_tool_binary("idevice_id", None, &[]).is_none() {
                        "已检测到 USB 接入的 iOS 真机，但本机尚未安装 libimobiledevice，请点击「一键安装缺失包并自动调试」自动安装"
                    } else {
                        "已检测到 USB 接入的 iOS 真机，请在设备屏幕点击「信任此电脑」并确认已开启开发者模式"
                    }
                } else if is_hdc {
                    if find_hdc_binary().is_none() {
                        "已检测到 USB 接入的鸿蒙真机，但本机尚未安装 HDC 工具链，请点击「一键安装缺失包并自动调试」自动安装至 ~/ai-workbench/tools/hdc/"
                    } else {
                        "已检测到 USB 接入的鸿蒙真机，请解锁手机并在真机端允许 USB 调试授权"
                    }
                } else if find_adb_binary().is_none() {
                    "已检测到 USB 接入的 Android 真机，但本机尚未安装 ADB 调试桥，请点击「一键安装缺失包并自动调试」自动安装至 ~/ai-workbench/tools/android-platform-tools/"
                } else {
                    "已检测到 USB 接入的移动真机但未开放 ADB 调试接口：请在真机「开发者选项」中开启「USB 调试」与「仅充电模式下允许 ADB 调试」"
                };
                out.push(LocalDeviceSummary {
                    edge_ref,
                    attach_session_id,
                    platform: platform.to_string(),
                    display_name: format!("{vendor} {product}"),
                    masked_identity: mask_identity(&serial),
                    readiness: DeviceReadiness::NeedsAuthorization,
                    readiness_reason: hint.to_string(),
                    capabilities: vec![],
                    allow_schedule: false,
                    visibility_scope: policy.visibility_scope,
                    privacy_policy: policy.privacy_policy,
                    transport_mode: "usb_detected_no_debug".to_string(),
                    active_run_id: None,
                });
            }
            out
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = already_discovered;
            Vec::new()
        }
    }
}

#[cfg(target_os = "macos")]
fn parse_macos_usb_mobile_devices(ioreg_output: &str) -> Vec<(String, String, String)> {
    const MOBILE_VENDORS: &[&str] = &[
        "huawei", "honor", "xiaomi", "google", "samsung", "oppo", "vivo", "oneplus", "realme",
        "meizu", "motorola", "nothing",
    ];
    let mut results = Vec::new();
    let mut vendor: Option<String> = None;
    let mut product: Option<String> = None;
    let mut serial: Option<String> = None;

    let flush = |v: &mut Option<String>,
                 p: &mut Option<String>,
                 s: &mut Option<String>,
                 out: &mut Vec<(String, String, String)>| {
        if let (Some(vs), Some(ps), Some(ss)) = (v.take(), p.take(), s.take()) {
            let vl = vs.to_ascii_lowercase();
            let pl = ps.to_ascii_lowercase();
            if MOBILE_VENDORS.iter().any(|m| vl.contains(m))
                || pl.contains("iphone")
                || pl.contains("ipad")
                || pl.contains("hdc device")
            {
                out.push((vs, ps, ss));
            }
        } else {
            *v = None;
            *p = None;
            *s = None;
        }
    };

    for line in ioreg_output.lines() {
        if line.contains("<class IOUSBHostDevice") {
            flush(&mut vendor, &mut product, &mut serial, &mut results);
            continue;
        }
        if let Some(val) = extract_quoted_value(line, "\"USB Vendor Name\" = ") {
            vendor = Some(val);
        } else if let Some(val) = extract_quoted_value(line, "\"USB Product Name\" = ") {
            product = Some(val);
        } else if let Some(val) = extract_quoted_value(line, "\"USB Serial Number\" = ") {
            serial = Some(val);
        }
    }
    flush(&mut vendor, &mut product, &mut serial, &mut results);
    results
}

#[cfg(target_os = "macos")]
fn extract_quoted_value(line: &str, key: &str) -> Option<String> {
    let idx = line.find(key)?;
    let rest = line[idx + key.len()..].trim();
    let inner = rest.strip_prefix('"')?.strip_suffix('"')?;
    if inner.is_empty() {
        None
    } else {
        Some(inner.to_string())
    }
}

pub fn parse_adb_devices_output(stdout: &str) -> Vec<(String, String, Option<String>)> {
    let mut rows = Vec::new();
    for line in stdout.lines().skip(1) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('*') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(serial) = parts.next() else {
            continue;
        };
        let Some(state) = parts.next() else {
            continue;
        };
        let model = parts
            .find_map(|p| p.strip_prefix("model:"))
            .map(|m| m.replace('_', " "));
        rows.push((serial.to_string(), state.to_string(), model));
    }
    rows
}

/// 解析 `hdc list targets -v` 输出（例如 `3AP0224B14128490\tUSB\tConnected\tlocalhost\thdc`）。
pub fn parse_hdc_targets_verbose_output(stdout: &str) -> Vec<(String, String, String)> {
    let mut rows = Vec::new();
    for line in stdout.lines().map(str::trim) {
        if line.is_empty() || line.eq_ignore_ascii_case("[Empty]") || line.starts_with('[') {
            continue;
        }
        let cols: Vec<&str> = line.split_whitespace().collect();
        let Some(serial) = cols.first().copied() else {
            continue;
        };
        let transport = cols.get(1).copied().unwrap_or("USB").to_string();
        let state = cols.get(2).copied().unwrap_or("Connected").to_string();
        rows.push((serial.to_string(), transport, state));
    }
    rows
}

pub fn find_local_chromium_executable() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("CHROMIUM_EXECUTABLE_PATH") {
        let p = PathBuf::from(explicit);
        if p.exists() {
            return Some(p);
        }
    }
    let mut cache_roots = Vec::new();
    // 优先检查受控工作区 ~/ai-workbench/tools/playwright-browsers
    if let Ok(storage) = shared_protocol::WorkbenchStoragePaths::default_home() {
        cache_roots.push(storage.root_dir().join("tools").join("playwright-browsers"));
    }
    if let Ok(home) = std::env::var("HOME") {
        cache_roots.push(
            PathBuf::from(&home)
                .join("Library")
                .join("Caches")
                .join("ms-playwright"),
        );
    }
    for cache in cache_roots {
        if let Ok(entries) = std::fs::read_dir(&cache) {
            let mut dirs: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|x| x.path()))
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|s| s.starts_with("chromium-"))
                        .unwrap_or(false)
                })
                .collect();
            dirs.sort();
            dirs.reverse();
            for dir in dirs {
                let mac_arm = dir
                    .join("chrome-mac-arm64")
                    .join("Google Chrome for Testing.app")
                    .join("Contents")
                    .join("MacOS")
                    .join("Google Chrome for Testing");
                if mac_arm.exists() {
                    return Some(mac_arm);
                }
                let mac_x64 = dir
                    .join("chrome-mac")
                    .join("Chromium.app")
                    .join("Contents")
                    .join("MacOS")
                    .join("Chromium");
                if mac_x64.exists() {
                    return Some(mac_x64);
                }
                let linux_bin = dir.join("chrome-linux").join("chrome");
                if linux_bin.exists() {
                    return Some(linux_bin);
                }
            }
        }
    }
    let mac_chrome = PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome");
    if mac_chrome.exists() {
        return Some(mac_chrome);
    }
    None
}

/// 读取真实宿主机名称（如「马贤飞的MacBook Pro」）、稳定短主机名与硬件型号（如 `Mac14,9`）。
fn detect_host_identity() -> (String, String, Option<String>) {
    #[cfg(target_os = "macos")]
    let computer_name = Command::new("scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());
    #[cfg(not(target_os = "macos"))]
    let computer_name: Option<String> = None;

    let host_slug = Command::new("hostname")
        .arg("-s")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::var("HOSTNAME")
                .or_else(|_| std::env::var("COMPUTERNAME"))
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| "local-workstation".to_string());

    #[cfg(target_os = "macos")]
    let model = Command::new("sysctl")
        .args(["-n", "hw.model"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());
    #[cfg(not(target_os = "macos"))]
    let model: Option<String> = None;

    let display = computer_name.unwrap_or_else(|| host_slug.clone());
    (display, host_slug, model)
}

/// 单次 `adb shell` 读取真机市场名、品牌、精确型号及系统版本（如 `HUAWEI MatePad Pro (MRR-W29)`）。
fn query_adb_device_metadata(
    adb_bin: &PathBuf,
    serial: &str,
    fallback_model: Option<&str>,
) -> (String, Option<String>) {
    let script = "getprop ro.config.marketing_name; echo '|||'; getprop ro.product.brand; echo '|||'; getprop ro.product.model; echo '|||'; getprop hw_sc.build.platform.version; echo '|||'; getprop ro.build.version.release";
    let out = Command::new(adb_bin)
        .args(["-s", serial, "shell", script])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    let parts: Vec<String> = out
        .split("|||")
        .map(|s| s.trim().to_string())
        .collect();
    let marketing = parts.first().map(String::as_str).unwrap_or("");
    let brand = parts.get(1).map(String::as_str).unwrap_or("");
    let prop_model = parts
        .get(2)
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .or(fallback_model)
        .unwrap_or("");
    let harmony_ver = parts.get(3).map(String::as_str).unwrap_or("");
    let android_ver = parts.get(4).map(String::as_str).unwrap_or("");

    let display_name = if !marketing.is_empty() && !prop_model.is_empty() && !marketing.eq_ignore_ascii_case(prop_model) {
        format!("{marketing} ({prop_model})")
    } else if !marketing.is_empty() {
        marketing.to_string()
    } else if !brand.is_empty() && !prop_model.is_empty() {
        if prop_model.to_ascii_lowercase().starts_with(&brand.to_ascii_lowercase()) {
            prop_model.to_string()
        } else {
            format!("{brand} {prop_model} ({prop_model})")
        }
    } else if !prop_model.is_empty() {
        prop_model.to_string()
    } else {
        "Android 真机".to_string()
    };

    let os_ver = match (!harmony_ver.is_empty(), !android_ver.is_empty()) {
        (true, true) => Some(format!("HarmonyOS {harmony_ver} / Android {android_ver}")),
        (true, false) => Some(format!("HarmonyOS {harmony_ver}")),
        (false, true) => Some(format!("Android {android_ver}")),
        (false, false) => None,
    };

    (display_name, os_ver)
}

/// 单次 `hdc shell` 读取鸿蒙真机市场名、型号与版本（如 `HUAWEI Mate 70 (CLS-AL00)` / `HarmonyOS 7.0.0.130`）。
fn query_hdc_device_metadata(hdc_bin: &PathBuf, serial: &str) -> (String, Option<String>) {
    let mut cmd = Command::new(hdc_bin);
    if let Some(parent) = hdc_bin.parent() {
        cmd.env("DYLD_LIBRARY_PATH", parent);
    }
    let script = "param get const.product.brand; echo '|||'; param get const.product.name; echo '|||'; param get const.product.model; echo '|||'; param get const.product.software.version; echo '|||'; param get const.ohos.fullname";
    let out = cmd
        .args(["-t", serial, "shell", script])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();

    let clean_param = |raw: &str| -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("Get parameter")
            || trimmed.contains("fail!")
            || trimmed.contains("errNum")
        {
            String::new()
        } else {
            trimmed.to_string()
        }
    };

    let parts: Vec<String> = out.split("|||").map(clean_param).collect();
    let brand = parts.first().map(String::as_str).unwrap_or("");
    let product_name = parts.get(1).map(String::as_str).unwrap_or("");
    let model = parts.get(2).map(String::as_str).unwrap_or("");
    let sw_ver = parts.get(3).map(String::as_str).unwrap_or("");
    let ohos_full = parts.get(4).map(String::as_str).unwrap_or("");

    let display_name = if !product_name.is_empty() && !model.is_empty() && !product_name.eq_ignore_ascii_case(model) {
        format!("{product_name} ({model})")
    } else if !product_name.is_empty() {
        product_name.to_string()
    } else if !brand.is_empty() && !model.is_empty() {
        format!("{brand} {model}")
    } else if !model.is_empty() {
        format!("HarmonyOS {model}")
    } else {
        format!("HarmonyOS 真机 ({})", &serial[..serial.len().min(6)])
    };

    // 提取干净版本号，例如 "CLS-AL00 7.0.0.130(SP6...)" -> "HarmonyOS 7.0.0.130"
    let os_ver = if !sw_ver.is_empty() {
        let ver_token = sw_ver
            .split_whitespace()
            .find(|tok| tok.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false))
            .map(|tok| tok.split('(').next().unwrap_or(tok))
            .unwrap_or(sw_ver);
        Some(format!("HarmonyOS {ver_token}"))
    } else if !ohos_full.is_empty() {
        Some(ohos_full.to_string())
    } else {
        Some("HarmonyOS".to_string())
    };

    (display_name, os_ver)
}

/// 08 专册要求云端/UI 列表默认展示脱敏设备标识，不直接泄露完整序列号。
pub fn mask_identity(raw: &str) -> String {
    let digest = hex::encode(Sha256::digest(raw.as_bytes()));
    format!("dev_{}", &digest[..10])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_adb_devices_and_distinguishes_unauthorized() {
        let sample = "List of devices attached\nR5CT1234567\tdevice usb:1-1 product:dm1q model:SM_S9110 device:dm1q\nABC987654\tunauthorized usb:1-2\nOFF000111\toffline\n";
        let rows = parse_adb_devices_output(sample);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].0, "R5CT1234567");
        assert_eq!(rows[0].1, "device");
        assert_eq!(rows[0].2.as_deref(), Some("SM S9110"));
        assert_eq!(rows[1].1, "unauthorized");
        assert_eq!(rows[2].1, "offline");
    }

    #[test]
    fn attach_session_id_stays_stable_across_rescans() {
        let mut disc = HardwareDiscovery::default();
        let first = disc.scan_local_devices();
        let second = disc.scan_local_devices();
        assert!(!first.is_empty());
        assert_eq!(first[0].edge_ref, second[0].edge_ref);
        assert_eq!(first[0].attach_session_id, second[0].attach_session_id);
    }

    #[test]
    fn parses_hdc_verbose_targets_and_distinguishes_unauthorized() {
        let sample = "3AP0224B14128490\t\tUSB\tConnected\tlocalhost\thdc\nABC0001\t\tUSB\tUnauthorized\tlocalhost\thdc\nOFF999\t\tTCP\tOffline\tlocalhost\thdc\n";
        let rows = parse_hdc_targets_verbose_output(sample);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0], ("3AP0224B14128490".to_string(), "USB".to_string(), "Connected".to_string()));
        assert_eq!(rows[1], ("ABC0001".to_string(), "USB".to_string(), "Unauthorized".to_string()));
        assert_eq!(rows[2], ("OFF999".to_string(), "TCP".to_string(), "Offline".to_string()));
    }
}
