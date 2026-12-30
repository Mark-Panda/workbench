use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use shared_protocol::{DevicePrivacyHygienePolicy, EdgeToCloudPacket, ViewportControlAction};
use tracing::{debug, warn};

use crate::discovery::{
    find_adb_binary, find_hdc_binary, find_scrcpy_server_jar, parse_adb_devices_output,
    parse_hdc_targets_verbose_output,
};
use crate::executor::{DeterministicEdgeExecutor, EdgeDeviceExecutor};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhysicalTarget {
    Adb { serial: String },
    Hdc { serial: String },
    HostPc { platform: String },
    LocalBrowser { browser_name: String },
}

#[derive(Debug, Clone, Default)]
struct DeviceRouteMeta {
    platform: Option<String>,
    edge_ref: Option<String>,
}

/// 每个 Android 设备序列号的轻量串行锁：避免 macOS ADB 37.x (`libadbusbconnection`)
/// 并发执行 `exec-out screencap -p` / `uiautomator dump` / `input` 引发 USB bulk-in `data overrun` 断连。
pub fn adb_serial_lock(serial: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let map_mutex = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = map_mutex.lock().unwrap_or_else(|e| e.into_inner());
    map.entry(serial.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// 真实物理移动设备 + 宿主机 PC 硬件驱动（Android ADB + HarmonyOS HDC + macOS/Windows 宿主机），
/// 未连对应物理设备时平滑回退确定性画布执行器。
#[derive(Default)]
pub struct HardwareDeviceExecutor {
    fallback: DeterministicEdgeExecutor,
    /// `cloud_device_id -> PhysicalTarget` 显式映射。
    bindings: Mutex<HashMap<String, PhysicalTarget>>,
    /// `cloud_device_id -> (platform, edge_ref)` 路由元数据，用于精确区分宿主机 PC、ADB、HDC 与 Web 槽位。
    routes: Mutex<HashMap<String, DeviceRouteMeta>>,
    screen_sizes: Mutex<HashMap<String, (u32, u32)>>,
}

impl HardwareDeviceExecutor {
    pub fn bind_device(&self, cloud_device_id: &str, target: PhysicalTarget) {
        if let Ok(mut map) = self.bindings.lock() {
            map.insert(cloud_device_id.to_string(), target);
        }
    }

    pub fn remember_route(
        &self,
        cloud_device_id: &str,
        platform: Option<&str>,
        edge_ref: Option<&str>,
    ) {
        if platform.is_none() && edge_ref.is_none() {
            return;
        }
        if let Ok(mut map) = self.routes.lock() {
            let entry = map.entry(cloud_device_id.to_string()).or_default();
            if let Some(p) = platform.filter(|s| !s.trim().is_empty()) {
                entry.platform = Some(p.trim().to_ascii_lowercase());
            }
            if let Some(r) = edge_ref.filter(|s| !s.trim().is_empty()) {
                entry.edge_ref = Some(r.trim().to_string());
            }
        }
    }

    pub fn resolve_physical_target(&self, device_id: &str) -> Option<PhysicalTarget> {
        if let Ok(map) = self.bindings.lock() {
            if let Some(t) = map.get(device_id) {
                return Some(t.clone());
            }
        }

        let route = self
            .routes
            .lock()
            .ok()
            .and_then(|m| m.get(device_id).cloned());
        if let Some(meta) = route {
            let plat = meta.platform.as_deref().unwrap_or("");
            let eref = meta.edge_ref.as_deref().unwrap_or("");
            if plat.starts_with("desktop_") || eref.starts_with("desktop:") {
                let effective_plat = if plat.starts_with("desktop_") {
                    plat.to_string()
                } else {
                    crate::host_pc_driver::probe_host_pc().platform
                };
                return Some(PhysicalTarget::HostPc {
                    platform: effective_plat,
                });
            }
            if plat == "web" || eref.starts_with("web:") {
                return Some(PhysicalTarget::LocalBrowser {
                    browser_name: "Google Chrome".to_string(),
                });
            }
            if let Some(serial) = eref.strip_prefix("android:") {
                if !serial.is_empty() {
                    return Some(PhysicalTarget::Adb {
                        serial: serial.to_string(),
                    });
                }
            }
            if let Some(serial) = eref.strip_prefix("harmony:") {
                if !serial.is_empty() {
                    return Some(PhysicalTarget::Hdc {
                        serial: serial.to_string(),
                    });
                }
            }
            if plat == "harmony" {
                return self.find_first_hdc_target();
            }
            if plat == "android" {
                return self.find_first_adb_target();
            }
        }

        // 未携带平台路由的旧客户端兜底：自动定位本机当前已授权就绪的物理真机（ADB 优先，其次 HDC）
        self.find_first_adb_target()
            .or_else(|| self.find_first_hdc_target())
    }

    fn find_first_adb_target(&self) -> Option<PhysicalTarget> {
        if let Some(adb_bin) = find_adb_binary() {
            if let Ok(out) = Command::new(&adb_bin).args(["devices", "-l"]).output() {
                if out.status.success() {
                    let text = String::from_utf8_lossy(&out.stdout);
                    if let Some((serial, _, _)) = parse_adb_devices_output(&text)
                        .into_iter()
                        .find(|(_, st, _)| st == "device")
                    {
                        return Some(PhysicalTarget::Adb { serial });
                    }
                }
            }
        }
        None
    }

    fn find_first_hdc_target(&self) -> Option<PhysicalTarget> {
        if let Some(hdc_bin) = find_hdc_binary() {
            let mut cmd = Command::new(&hdc_bin);
            if let Some(parent) = hdc_bin.parent() {
                cmd.env("DYLD_LIBRARY_PATH", parent);
            }
            if let Ok(out) = cmd.args(["list", "targets", "-v"]).output() {
                if out.status.success() {
                    let text = String::from_utf8_lossy(&out.stdout);
                    if let Some((serial, _, _)) = parse_hdc_targets_verbose_output(&text)
                        .into_iter()
                        .find(|(_, _, state)| state.eq_ignore_ascii_case("connected"))
                    {
                        return Some(PhysicalTarget::Hdc { serial });
                    }
                }
            }
        }
        None
    }

    pub fn query_hdc_screen_size(&self, hdc_bin: &PathBuf, serial: &str) -> (u32, u32) {
        if let Ok(cache) = self.screen_sizes.lock() {
            if let Some(&sz) = cache.get(serial) {
                return sz;
            }
        }
        let mut cmd = Command::new(hdc_bin);
        if let Some(parent) = hdc_bin.parent() {
            cmd.env("DYLD_LIBRARY_PATH", parent);
        }
        let parsed = cmd
            .args([
                "-t",
                serial,
                "shell",
                "hidumper -s RenderService -a screen",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| parse_hdc_render_screen_size(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or((1216, 2688));
        if let Ok(mut cache) = self.screen_sizes.lock() {
            cache.insert(serial.to_string(), parsed);
        }
        parsed
    }

    pub fn query_hdc_telemetry(&self, serial: &str) -> (Option<f32>, Option<u8>) {
        let Some(hdc_bin) = find_hdc_binary() else {
            return (None, None);
        };
        let mut cmd = Command::new(&hdc_bin);
        if let Some(parent) = hdc_bin.parent() {
            cmd.env("DYLD_LIBRARY_PATH", parent);
        }
        let Ok(out) = cmd
            .args(["-t", serial, "shell", "hidumper -s BatteryService -a -i"])
            .output()
        else {
            return (None, None);
        };
        if !out.status.success() {
            return (None, None);
        }
        parse_hdc_battery_info(&String::from_utf8_lossy(&out.stdout))
    }

    /// 枚举移动真机上已安装的应用包名（优先将第三方应用排在前面，便于快速定位如 `com.yangcong345.math`）。
    pub fn list_installed_apps(&self, device_id: &str) -> Vec<String> {
        match self.resolve_physical_target(device_id) {
            Some(PhysicalTarget::Hdc { serial }) => {
                let Some(hdc_bin) = find_hdc_binary() else {
                    return Vec::new();
                };
                let mut cmd = Command::new(&hdc_bin);
                if let Some(parent) = hdc_bin.parent() {
                    cmd.env("DYLD_LIBRARY_PATH", parent);
                }
                let Ok(out) = cmd.args(["-t", &serial, "shell", "bm dump -a"]).output() else {
                    return Vec::new();
                };
                if !out.status.success() {
                    return Vec::new();
                }
                let text = String::from_utf8_lossy(&out.stdout);
                let mut third_party = Vec::new();
                let mut system_apps = Vec::new();
                for line in text.lines().map(str::trim) {
                    if line.is_empty()
                        || line.contains(':')
                        || line.contains(' ')
                        || !line.contains('.')
                    {
                        continue;
                    }
                    if is_valid_bundle_ident(line) {
                        if line.starts_with("com.huawei.")
                            || line.starts_with("com.ohos.")
                            || line.starts_with("ohos.")
                        {
                            system_apps.push(line.to_string());
                        } else {
                            third_party.push(line.to_string());
                        }
                    }
                }
                third_party.sort();
                third_party.dedup();
                system_apps.sort();
                system_apps.dedup();
                third_party.extend(system_apps);
                third_party
            }
            Some(PhysicalTarget::Adb { serial }) => {
                let Some(adb_bin) = find_adb_binary() else {
                    return Vec::new();
                };
                let Ok(out) = Command::new(&adb_bin)
                    .args(["-s", &serial, "shell", "pm", "list", "packages", "-3"])
                    .output()
                else {
                    return Vec::new();
                };
                if !out.status.success() {
                    return Vec::new();
                }
                let mut pkgs: Vec<String> = String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .filter_map(|l| l.trim().strip_prefix("package:"))
                    .map(str::trim)
                    .filter(|s| is_valid_bundle_ident(s))
                    .map(str::to_string)
                    .collect();
                pkgs.sort();
                pkgs.dedup();
                pkgs
            }
            _ => Vec::new(),
        }
    }

    pub fn query_adb_screen_size(&self, adb_bin: &PathBuf, serial: &str) -> (u32, u32) {
        let serial_lock = adb_serial_lock(serial);
        let _guard = serial_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.query_adb_screen_size_unlocked(adb_bin, serial)
    }

    fn query_adb_screen_size_unlocked(&self, adb_bin: &PathBuf, serial: &str) -> (u32, u32) {
        // 每次仅发轻量级 ~60 字节命令读取物理分辨率与当前旋转朝向（避免 300KB dumpsys window displays
        // 与 scrcpy 并发传输触发 USB bulk-in 过载，且实时适配横竖屏切换）
        let parsed = Command::new(adb_bin)
            .args([
                "-s",
                serial,
                "shell",
                "wm size; dumpsys input | grep SurfaceOrientation",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| parse_wm_size_with_orientation(&String::from_utf8_lossy(&o.stdout)))
            .or_else(|| {
                Command::new(adb_bin)
                    .args(["-s", serial, "shell", "wm", "size"])
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .and_then(|o| parse_wm_size(&String::from_utf8_lossy(&o.stdout)))
            })
            .or_else(|| {
                self.screen_sizes
                    .lock()
                    .ok()
                    .and_then(|c| c.get(serial).copied())
            })
            .unwrap_or((1080, 2400));
        if let Ok(mut cache) = self.screen_sizes.lock() {
            cache.insert(serial.to_string(), parsed);
        }
        parsed
    }

    pub fn query_adb_telemetry(&self, serial: &str) -> (Option<f32>, Option<u8>) {
        let Some(adb_bin) = find_adb_binary() else {
            return (None, None);
        };
        let Ok(out) = Command::new(&adb_bin)
            .args(["-s", serial, "shell", "dumpsys", "battery"])
            .output()
        else {
            return (None, None);
        };
        if !out.status.success() {
            return (None, None);
        }
        parse_dumpsys_battery(&String::from_utf8_lossy(&out.stdout))
    }

    fn execute_adb_control(
        &self,
        adb_bin: &PathBuf,
        serial: &str,
        command: &ViewportControlAction,
    ) -> (bool, String, bool) {
        let serial_lock = adb_serial_lock(serial);
        let _guard = serial_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (w, h) = self.query_adb_screen_size_unlocked(adb_bin, serial);
        match command {
            ViewportControlAction::ManualPointer {
                kind,
                from_x,
                from_y,
                to_x,
                to_y,
                duration_ms,
            } => {
                let x1 = ((from_x.clamp(0.0, 1.0)) * (w as f32)).round() as u32;
                let y1 = ((from_y.clamp(0.0, 1.0)) * (h as f32)).round() as u32;
                if kind == "swipe" {
                    let x2 =
                        ((to_x.unwrap_or(*from_x).clamp(0.0, 1.0)) * (w as f32)).round() as u32;
                    let y2 =
                        ((to_y.unwrap_or(*from_y).clamp(0.0, 1.0)) * (h as f32)).round() as u32;
                    let dur = duration_ms.unwrap_or(280).clamp(50, 2000);
                    let res = Command::new(adb_bin)
                        .args([
                            "-s",
                            serial,
                            "shell",
                            "input",
                            "swipe",
                            &x1.to_string(),
                            &y1.to_string(),
                            &x2.to_string(),
                            &y2.to_string(),
                            &dur.to_string(),
                        ])
                        .output();
                    match res {
                        Ok(o) if o.status.success() => (
                            true,
                            format!("[ADB 真机] 已滑动 ({x1},{y1}) -> ({x2},{y2}) {dur}ms"),
                            false,
                        ),
                        Ok(o) => (
                            false,
                            format!(
                                "[ADB 真机] 滑动执行失败：{}",
                                format_adb_err(&o.stdout, &o.stderr)
                            ),
                            false,
                        ),
                        Err(e) => (false, format!("[ADB 真机] 滑动执行失败：{e}"), false),
                    }
                } else {
                    let res = Command::new(adb_bin)
                        .args([
                            "-s",
                            serial,
                            "shell",
                            "input",
                            "tap",
                            &x1.to_string(),
                            &y1.to_string(),
                        ])
                        .output();
                    match res {
                        Ok(o) if o.status.success() => (
                            true,
                            format!("[ADB 真机] 已点击真实像素 ({x1}, {y1})"),
                            false,
                        ),
                        Ok(o) => (
                            false,
                            format!(
                                "[ADB 真机] 点击指令执行失败：{}",
                                format_adb_err(&o.stdout, &o.stderr)
                            ),
                            false,
                        ),
                        Err(e) => (false, format!("[ADB 真机] 点击指令执行失败：{e}"), false),
                    }
                }
            }
            ViewportControlAction::ManualInputText {
                text,
                submit,
                clear_first,
            } => {
                // 优先通过 scrcpy-server 纯控制通道执行：
                // 1) clear_first：经控制 socket 发送 MOVE_END + 64×DEL + 16×FWD_DEL（<20ms，彻底解决 Android 10 不支持 keycombination 及 ColorOS/搜狗忽略 Ctrl+A 问题）；
                // 2) 文本输入：经 SET_CLIPBOARD(paste=true) 直接粘贴任意中英文/大小写混合密码，100% 绕过搜狗/百度/讯飞中文输入法联想拦截，粘贴后立即清空设备剪贴板保护隐私；
                // 3) 非 submit 时自动检测 mInputShown=true 并安全收起软键盘，避免 ADJUST_PAN 与键盘遮挡后续输入框或登录按钮。
                let mut used_scrcpy = false;
                let mut ok = false;
                let mut err_detail = String::new();

                if let Some((jar_path, server_ver)) = find_scrcpy_server_jar() {
                    match scrcpy_control_input_text(
                        adb_bin,
                        serial,
                        &jar_path,
                        &server_ver,
                        text,
                        *clear_first,
                        *submit,
                    ) {
                        Ok(()) => {
                            used_scrcpy = true;
                            ok = true;
                        }
                        Err(err) => {
                            warn!(
                                serial = %serial,
                                error = %err,
                                "scrcpy control channel input failed; falling back to adb shell input"
                            );
                            err_detail = err;
                        }
                    }
                }

                if !used_scrcpy {
                    if *clear_first {
                        // 兜底方案（无 scrcpy 时）：兼容 Android 10~15，避免依赖 Android 12 才引入的 keycombination
                        let _ = Command::new(adb_bin)
                            .args([
                                "-s",
                                serial,
                                "shell",
                                "input keyevent 123; input keyevent 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67; input keyevent 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67",
                            ])
                            .output();
                        std::thread::sleep(Duration::from_millis(150));
                    }
                    let escaped = escape_adb_input_text(text);
                    let res = Command::new(adb_bin)
                        .args(["-s", serial, "shell", "input", "text", &escaped])
                        .output();
                    if *submit {
                        std::thread::sleep(Duration::from_millis(120));
                        let _ = Command::new(adb_bin)
                            .args(["-s", serial, "shell", "input", "keyevent", "66"])
                            .output();
                    }
                    match res {
                        Ok(o) if o.status.success() => ok = true,
                        Ok(o) => err_detail = format_adb_err(&o.stdout, &o.stderr),
                        Err(e) => err_detail = e.to_string(),
                    }
                }

                let kb_dismissed = if ok && !*submit {
                    dismiss_adb_soft_keyboard_if_shown(adb_bin, serial)
                } else {
                    false
                };

                if ok {
                    let mode_tag = if used_scrcpy {
                        "剪贴板直贴·绕过输入法"
                    } else {
                        "ADB 输入"
                    };
                    let kb_note = if kb_dismissed { "，已自动收起软键盘" } else { "" };
                    (
                        true,
                        if *clear_first {
                            format!(
                                "[ADB 真机 · {mode_tag}] 已清空旧内容并输入 {} 字符{kb_note}",
                                text.chars().count()
                            )
                        } else {
                            format!(
                                "[ADB 真机 · {mode_tag}] 已输入 {} 字符{kb_note}",
                                text.chars().count()
                            )
                        },
                        false,
                    )
                } else {
                    (
                        false,
                        format!("[ADB 真机] 文本输入失败：{err_detail}"),
                        false,
                    )
                }
            }
            ViewportControlAction::ManualKey { key } => {
                if key.trim().eq_ignore_ascii_case("hide_keyboard") {
                    let dismissed = dismiss_adb_soft_keyboard_if_shown(adb_bin, serial);
                    return (
                        true,
                        if dismissed {
                            "[ADB 真机] 已安全收起当前软键盘".to_string()
                        } else {
                            "[ADB 真机] 当前软键盘未展开，无需收起".to_string()
                        },
                        false,
                    );
                }
                if matches!(
                    key.trim().to_ascii_lowercase().as_str(),
                    "ctrl+a" | "ctrl_a" | "select_all"
                ) {
                    if let Some((jar_path, server_ver)) = find_scrcpy_server_jar() {
                        if scrcpy_control_send_key(
                            adb_bin,
                            serial,
                            &jar_path,
                            &server_ver,
                            29,
                            0x3000,
                        )
                        .is_ok()
                        {
                            return (
                                true,
                                "[ADB 真机 · scrcpy] 已发送全选快捷键 CTRL+A".to_string(),
                                false,
                            );
                        }
                    }
                    let res = Command::new(adb_bin)
                        .args(["-s", serial, "shell", "input", "keycombination", "113", "29"])
                        .output();
                    return match res {
                        Ok(o) if o.status.success() => (
                            true,
                            "[ADB 真机] 已发送全选快捷键 CTRL+A".to_string(),
                            false,
                        ),
                        _ => (
                            false,
                            "[ADB 真机] 当前系统不支持 CTRL+A，请直接调用 input_text(clear_first=true) 清空重填".to_string(),
                            false,
                        ),
                    };
                }
                let code = match key.trim().to_ascii_lowercase().as_str() {
                    "back" => Some("4"),
                    "home" => Some("3"),
                    "enter" | "return" => Some("66"),
                    "search" => Some("84"),
                    "escape" | "esc" => Some("111"),
                    "delete" | "backspace" | "del" => Some("67"),
                    "forward_del" | "fwd_del" => Some("112"),
                    "move_home" => Some("122"),
                    "move_end" => Some("123"),
                    "tab" => Some("61"),
                    "app_switch" => Some("187"),
                    "wakeup" => Some("224"),
                    "rotate" => None,
                    _ => None,
                };
                if let Some(kc) = code {
                    let res = Command::new(adb_bin)
                        .args(["-s", serial, "shell", "input", "keyevent", kc])
                        .output();
                    match res {
                        Ok(o) if o.status.success() => {
                            (true, format!("[ADB 真机] 已发送物理按键 {key}"), false)
                        }
                        _ => (false, format!("[ADB 真机] 按键 {key} 发送失败"), false),
                    }
                } else {
                    (true, format!("[ADB 真机] 已受理控制键 {key}"), false)
                }
            }
            ViewportControlAction::SyncClipboard { text } => {
                let _ = Command::new(adb_bin)
                    .args(["-s", serial, "shell", "cmd", "clipboard", "set", text])
                    .output();
                (
                    true,
                    format!("[ADB 真机] 已同步剪贴板（{} 字符）", text.chars().count()),
                    false,
                )
            }
            ViewportControlAction::InterruptAi { reason } => (
                true,
                format!("[ADB 真机] 已打断自动化接管（{reason}）"),
                false,
            ),
            ViewportControlAction::NavigateUrl { url, .. } => {
                let clean = url.trim();
                if !(clean.starts_with("http://") || clean.starts_with("https://"))
                    || clean.len() > 2048
                    || clean.chars().any(|c| c.is_control() || c.is_whitespace())
                {
                    return (
                        false,
                        "[ADB 真机] 非法或不受支持的 URL 协议（仅允许 http/https）".to_string(),
                        false,
                    );
                }
                let res = Command::new(adb_bin)
                    .args([
                        "-s",
                        serial,
                        "shell",
                        "am",
                        "start",
                        "-a",
                        "android.intent.action.VIEW",
                        "-d",
                        clean,
                    ])
                    .output();
                match res {
                    Ok(o) if o.status.success() => {
                        (true, format!("[ADB 真机] 已打开目标链接 {clean}"), false)
                    }
                    _ => (false, "[ADB 真机] 打开目标链接失败".to_string(), false),
                }
            }
            ViewportControlAction::LaunchApp {
                bundle_name,
                ability_name,
            } => {
                let pkg = bundle_name.trim();
                if !is_valid_bundle_ident(pkg) {
                    return (
                        false,
                        format!("[ADB 真机] 非法应用包名：{pkg}"),
                        false,
                    );
                }
                let resolved_component = ability_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && is_valid_bundle_ident(s))
                    .map(|ab| format!("{pkg}/{ab}"))
                    .or_else(|| resolve_adb_launcher_component(adb_bin, serial, pkg));
                let res = if let Some(component) = resolved_component {
                    Command::new(adb_bin)
                        .args(["-s", serial, "shell", "am", "start", "-n", &component])
                        .output()
                } else {
                    Command::new(adb_bin)
                        .args([
                            "-s",
                            serial,
                            "shell",
                            "monkey",
                            "-p",
                            pkg,
                            "-c",
                            "android.intent.category.LAUNCHER",
                            "1",
                        ])
                        .output()
                };
                match res {
                    Ok(o) if o.status.success() => {
                        let out_txt = String::from_utf8_lossy(&o.stdout);
                        let err_txt = String::from_utf8_lossy(&o.stderr);
                        if out_txt.contains("No activities found")
                            || out_txt.contains("Error:")
                            || err_txt.contains("Error:")
                        {
                            (
                                false,
                                format!(
                                    "[ADB 真机] 启动应用 {pkg} 失败：{}",
                                    format_adb_err(&o.stdout, &o.stderr)
                                ),
                                false,
                            )
                        } else {
                            (true, format!("[ADB 真机] 已启动应用 {pkg}"), false)
                        }
                    }
                    Ok(o) => (
                        false,
                        format!(
                            "[ADB 真机] 启动应用 {pkg} 失败：{}",
                            format_adb_err(&o.stdout, &o.stderr)
                        ),
                        false,
                    ),
                    Err(e) => (false, format!("[ADB 真机] 启动应用 {pkg} 失败：{e}"), false),
                }
            }
            ViewportControlAction::ResumeAi { .. } => {
                (true, "[ADB 真机] 已恢复自动化执行".to_string(), false)
            }
        }
    }

    fn execute_hdc_control(
        &self,
        hdc_bin: &PathBuf,
        serial: &str,
        command: &ViewportControlAction,
    ) -> (bool, String, bool) {
        let run_hdc = |args: &[&str]| {
            let mut cmd = Command::new(hdc_bin);
            if let Some(parent) = hdc_bin.parent() {
                cmd.env("DYLD_LIBRARY_PATH", parent);
            }
            cmd.arg("-t").arg(serial).args(args).output()
        };
        let (w, h) = self.query_hdc_screen_size(hdc_bin, serial);
        match command {
            ViewportControlAction::ManualPointer {
                kind,
                from_x,
                from_y,
                to_x,
                to_y,
                ..
            } => {
                let x1 = ((from_x.clamp(0.0, 1.0)) * (w as f32)).round() as u32;
                let y1 = ((from_y.clamp(0.0, 1.0)) * (h as f32)).round() as u32;
                let x1s = x1.to_string();
                let y1s = y1.to_string();
                if kind == "swipe" {
                    let x2 =
                        ((to_x.unwrap_or(*from_x).clamp(0.0, 1.0)) * (w as f32)).round() as u32;
                    let y2 =
                        ((to_y.unwrap_or(*from_y).clamp(0.0, 1.0)) * (h as f32)).round() as u32;
                    let x2s = x2.to_string();
                    let y2s = y2.to_string();
                    match run_hdc(&[
                        "shell", "uitest", "uiInput", "swipe", &x1s, &y1s, &x2s, &y2s, "800",
                    ]) {
                        Ok(o) if o.status.success() => (
                            true,
                            format!("[HDC 鸿蒙真机] 已滑动 ({x1},{y1}) -> ({x2},{y2})"),
                            false,
                        ),
                        _ => (false, "[HDC 鸿蒙真机] 滑动执行失败".to_string(), false),
                    }
                } else {
                    match run_hdc(&["shell", "uitest", "uiInput", "click", &x1s, &y1s]) {
                        Ok(o) if o.status.success() => (
                            true,
                            format!("[HDC 鸿蒙真机] 已点击真实像素 ({x1}, {y1})"),
                            false,
                        ),
                        _ => (false, "[HDC 鸿蒙真机] 点击执行失败".to_string(), false),
                    }
                }
            }
            ViewportControlAction::ManualInputText {
                text,
                submit,
                clear_first,
            } => {
                if *clear_first {
                    let _ = run_hdc(&[
                        "shell",
                        "for i in 1 2 3 4 5 6 7 8 9 10 11 12; do uitest uiInput keyEvent 2055; done",
                    ]);
                    std::thread::sleep(std::time::Duration::from_millis(120));
                }
                let quoted = shell_single_quote(text);
                let shell_cmd = format!("uitest uiInput text {quoted}");
                let res = run_hdc(&["shell", &shell_cmd]);
                if *submit {
                    std::thread::sleep(std::time::Duration::from_millis(120));
                    let _ = run_hdc(&["shell", "uitest", "uiInput", "keyEvent", "2054"]);
                }
                match res {
                    Ok(o) if o.status.success() => (
                        true,
                        format!("[HDC 鸿蒙真机] 已输入 {} 字符", text.chars().count()),
                        false,
                    ),
                    _ => (false, "[HDC 鸿蒙真机] 文本输入失败".to_string(), false),
                }
            }
            ViewportControlAction::ManualKey { key } => {
                let k = match key.trim().to_ascii_lowercase().as_str() {
                    "home" => "Home",
                    "back" | "escape" | "esc" => "Back",
                    "power" | "wakeup" => "Power",
                    "enter" | "return" => "2054",
                    "delete" | "backspace" => "2055",
                    "app_switch" => "2076",
                    _ => "Back",
                };
                match run_hdc(&["shell", "uitest", "uiInput", "keyEvent", k]) {
                    Ok(o) if o.status.success() => {
                        (true, format!("[HDC 鸿蒙真机] 已触发按键 {k}"), false)
                    }
                    _ => (false, format!("[HDC 鸿蒙真机] 按键 {k} 执行失败"), false),
                }
            }
            ViewportControlAction::NavigateUrl { url, .. } => {
                let clean = url.trim();
                if !(clean.starts_with("http://") || clean.starts_with("https://"))
                    || clean.len() > 2048
                    || clean.chars().any(|c| c.is_control() || c.is_whitespace())
                {
                    return (
                        false,
                        "[HDC 鸿蒙真机] 非法或不受支持的 URL 协议（仅允许 http/https）".to_string(),
                        false,
                    );
                }
                let quoted = shell_single_quote(clean);
                let shell_cmd = format!("aa start -A ohos.want.action.viewData -U {quoted}");
                match run_hdc(&["shell", &shell_cmd]) {
                    Ok(o)
                        if o.status.success()
                            && !String::from_utf8_lossy(&o.stdout)
                                .to_ascii_lowercase()
                                .contains("error:") =>
                    {
                        (true, format!("[HDC 鸿蒙真机] 已拉起浏览器打开 {clean}"), false)
                    }
                    Ok(o) => (
                        false,
                        format!(
                            "[HDC 鸿蒙真机] 打开链接失败：{}",
                            String::from_utf8_lossy(&o.stdout).trim()
                        ),
                        false,
                    ),
                    Err(_) => (false, "[HDC 鸿蒙真机] 打开目标链接失败".to_string(), false),
                }
            }
            ViewportControlAction::LaunchApp {
                bundle_name,
                ability_name,
            } => {
                let pkg = bundle_name.trim();
                if !is_valid_bundle_ident(pkg) {
                    return (
                        false,
                        format!("[HDC 鸿蒙真机] 非法应用包名：{pkg}"),
                        false,
                    );
                }
                let ability = ability_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && is_valid_bundle_ident(s))
                    .map(str::to_string)
                    .or_else(|| resolve_hdc_main_ability(hdc_bin, serial, pkg))
                    .unwrap_or_else(|| "EntryAbility".to_string());

                let shell_cmd = format!("aa start -a {ability} -b {pkg}");
                match run_hdc(&["shell", &shell_cmd]) {
                    Ok(o) => {
                        let out_txt = String::from_utf8_lossy(&o.stdout).trim().to_string();
                        let err_txt = String::from_utf8_lossy(&o.stderr).trim().to_string();
                        let combined = format!("{out_txt} {err_txt}").to_ascii_lowercase();
                        if o.status.success()
                            && !combined.contains("error:")
                            && !combined.contains("fail")
                        {
                            (
                                true,
                                format!("[HDC 鸿蒙真机] 已启动应用 {pkg} ({ability})"),
                                false,
                            )
                        } else {
                            (
                                false,
                                format!(
                                    "[HDC 鸿蒙真机] 启动应用 {pkg} ({ability}) 失败：{}",
                                    if !out_txt.is_empty() { out_txt } else { err_txt }
                                ),
                                false,
                            )
                        }
                    }
                    Err(e) => (
                        false,
                        format!("[HDC 鸿蒙真机] 调用 hdc 启动应用失败：{e}"),
                        false,
                    ),
                }
            }
            ViewportControlAction::InterruptAi { reason } => (
                true,
                format!("[HDC 鸿蒙真机] 已打断自动化接管（{reason}）"),
                false,
            ),
            ViewportControlAction::ResumeAi { .. } => {
                (true, "[HDC 鸿蒙真机] 已恢复自动化执行".to_string(), false)
            }
            ViewportControlAction::SyncClipboard { text } => (
                true,
                format!(
                    "[HDC 鸿蒙真机] 已受理剪贴板文本（{} 字符，鸿蒙暂不支持直接写系统剪贴板）",
                    text.chars().count()
                ),
                false,
            ),
        }
    }
}

impl EdgeDeviceExecutor for HardwareDeviceExecutor {
    fn remember_device_route(
        &self,
        device_id: &str,
        platform: Option<&str>,
        edge_ref: Option<&str>,
    ) {
        self.remember_route(device_id, platform, edge_ref);
    }

    fn execute_control(
        &self,
        device_id: &str,
        command: &ViewportControlAction,
    ) -> (bool, String, bool) {
        match self.resolve_physical_target(device_id) {
            Some(PhysicalTarget::HostPc { .. }) => {
                crate::host_pc_driver::execute_host_pc_control(command)
            }
            Some(PhysicalTarget::LocalBrowser { .. }) => {
                crate::host_pc_driver::execute_local_browser_control(command)
            }
            Some(PhysicalTarget::Adb { serial }) => {
                if let Some(adb_bin) = find_adb_binary() {
                    let first = self.execute_adb_control(&adb_bin, &serial, command);
                    if !first.0 && is_adb_disconnect_error(&first.1) {
                        warn!(
                            device_id = %device_id,
                            serial = %serial,
                            error = %first.1,
                            "ADB device disconnected during action; attempting automatic recovery"
                        );
                        if let Some(recovered_serial) =
                            try_recover_adb_connection(&adb_bin, &serial)
                        {
                            if recovered_serial != serial {
                                self.bind_device(
                                    device_id,
                                    PhysicalTarget::Adb {
                                        serial: recovered_serial.clone(),
                                    },
                                );
                            }
                            let retry =
                                self.execute_adb_control(&adb_bin, &recovered_serial, command);
                            if retry.0 {
                                return (
                                    true,
                                    format!("{}（ADB 断连已自动恢复）", retry.1),
                                    retry.2,
                                );
                            }
                            return retry;
                        }
                    }
                    return first;
                }
                self.fallback.execute_control(device_id, command)
            }
            Some(PhysicalTarget::Hdc { serial }) => {
                if let Some(hdc_bin) = find_hdc_binary() {
                    return self.execute_hdc_control(&hdc_bin, &serial, command);
                }
                self.fallback.execute_control(device_id, command)
            }
            None => self.fallback.execute_control(device_id, command),
        }
    }

    fn execute_hygiene(
        &self,
        device_id: &str,
        policy: &DevicePrivacyHygienePolicy,
        reason: &str,
    ) -> (bool, String) {
        if matches!(
            self.resolve_physical_target(device_id),
            Some(PhysicalTarget::HostPc { .. } | PhysicalTarget::LocalBrowser { .. })
        ) {
            return crate::host_pc_driver::execute_host_pc_hygiene(policy, reason);
        }
        if let Some(PhysicalTarget::Adb { serial }) = self.resolve_physical_target(device_id) {
            if let Some(adb_bin) = find_adb_binary() {
                let mut done = Vec::new();
                if policy.clear_clipboard_on_release {
                    let _ = Command::new(&adb_bin)
                        .args(["-s", &serial, "shell", "cmd", "clipboard", "set", ""])
                        .output();
                    done.push("clipboard_cleared");
                }
                if policy.force_stop_app_on_release {
                    for pkg in &policy.allowed_bundle_ids {
                        if !pkg.trim().is_empty() {
                            let _ = Command::new(&adb_bin)
                                .args(["-s", &serial, "shell", "am", "force-stop", pkg.trim()])
                                .output();
                        }
                    }
                    done.push("apps_force_stopped");
                }
                if policy.clear_app_data_on_release {
                    for pkg in &policy.allowed_bundle_ids {
                        if !pkg.trim().is_empty() {
                            let _ = Command::new(&adb_bin)
                                .args(["-s", &serial, "shell", "pm", "clear", pkg.trim()])
                                .output();
                        }
                    }
                    done.push("app_data_cleared");
                }
                return (
                    true,
                    format!("adb_hygiene_ok:[{}];reason={reason}", done.join(",")),
                );
            }
        }
        if let Some(PhysicalTarget::Hdc { serial }) = self.resolve_physical_target(device_id) {
            if let Some(hdc_bin) = find_hdc_binary() {
                let mut done = Vec::new();
                let run_hdc = |shell_cmd: &str| {
                    let mut cmd = Command::new(&hdc_bin);
                    if let Some(parent) = hdc_bin.parent() {
                        cmd.env("DYLD_LIBRARY_PATH", parent);
                    }
                    cmd.args(["-t", &serial, "shell", shell_cmd]).output()
                };
                if policy.force_stop_app_on_release {
                    for pkg in &policy.allowed_bundle_ids {
                        let p = pkg.trim();
                        if is_valid_bundle_ident(p) {
                            let _ = run_hdc(&format!("aa force-stop {p}"));
                        }
                    }
                    done.push("hdc_apps_force_stopped");
                }
                if policy.clear_app_data_on_release {
                    for pkg in &policy.allowed_bundle_ids {
                        let p = pkg.trim();
                        if is_valid_bundle_ident(p) {
                            let _ = run_hdc(&format!("bm clean -n {p} -d"));
                        }
                    }
                    done.push("hdc_app_data_cleared");
                }
                return (
                    true,
                    format!("hdc_hygiene_ok:[{}];reason={reason}", done.join(",")),
                );
            }
        }
        self.fallback.execute_hygiene(device_id, policy, reason)
    }

    fn render_viewport_frame(
        &self,
        device_id: &str,
        caption: Option<&str>,
        privacy_blurred: bool,
    ) -> EdgeToCloudPacket {
        if let Some(PhysicalTarget::HostPc { .. }) = self.resolve_physical_target(device_id) {
            return crate::host_pc_driver::capture_host_pc_frame(
                device_id,
                caption,
                privacy_blurred,
            );
        }
        if let Some(PhysicalTarget::LocalBrowser { .. }) = self.resolve_physical_target(device_id) {
            return crate::host_pc_driver::capture_local_browser_frame(
                device_id,
                caption,
                privacy_blurred,
            );
        }
        if let Some(PhysicalTarget::Adb { serial }) = self.resolve_physical_target(device_id) {
            if let Some(adb_bin) = find_adb_binary() {
                match Command::new(&adb_bin)
                    .args(["-s", &serial, "exec-out", "screencap", "-p"])
                    .output()
                {
                    Ok(out)
                        if out.status.success() && out.stdout.starts_with(b"\x89PNG\r\n\x1a\n") =>
                    {
                        let (w, h) = parse_png_dimensions(&out.stdout).unwrap_or((1080, 2400));
                        if let Ok(mut cache) = self.screen_sizes.lock() {
                            cache.insert(serial.clone(), (w, h));
                        }
                        debug!(serial = %serial, width = w, height = h, bytes = out.stdout.len(), "captured real ADB PNG frame");
                        return EdgeToCloudPacket::ViewportFrame {
                            device_id: device_id.to_string(),
                            width: w,
                            height: h,
                            privacy_blurred,
                            mime_type: "image/png".to_string(),
                            frame_b64: STANDARD.encode(&out.stdout),
                            caption: Some(
                                caption
                                    .map(|s| s.to_string())
                                    .unwrap_or_else(|| format!("真机实拍画面 ({w}x{h})")),
                            ),
                        };
                    }
                    Err(err) => {
                        warn!(error = %err, "adb screencap failed; falling back to placeholder frame");
                    }
                    _ => {}
                }
            }
        }
        if let Some(PhysicalTarget::Hdc { serial }) = self.resolve_physical_target(device_id) {
            if let Some(hdc_bin) = find_hdc_binary() {
                if let Some((bytes, w, h)) = capture_hdc_jpeg(&hdc_bin, &serial) {
                    if let Ok(mut cache) = self.screen_sizes.lock() {
                        cache.insert(serial.clone(), (w, h));
                    }
                    debug!(serial = %serial, width = w, height = h, bytes = bytes.len(), "captured real HDC JPEG frame");
                    return EdgeToCloudPacket::ViewportFrame {
                        device_id: device_id.to_string(),
                        width: w,
                        height: h,
                        privacy_blurred,
                        mime_type: "image/jpeg".to_string(),
                        frame_b64: STANDARD.encode(&bytes),
                        caption: Some(
                            caption
                                .map(|s| s.to_string())
                                .unwrap_or_else(|| format!("鸿蒙真机实拍画面 ({w}x{h})")),
                        ),
                    };
                }
            }
        }
        self.fallback
            .render_viewport_frame(device_id, caption, privacy_blurred)
    }

    fn resolve_physical_target(&self, device_id: &str) -> Option<PhysicalTarget> {
        HardwareDeviceExecutor::resolve_physical_target(self, device_id)
    }

    fn read_telemetry(&self, device_id: &str) -> EdgeToCloudPacket {
        if matches!(
            self.resolve_physical_target(device_id),
            Some(PhysicalTarget::HostPc { .. } | PhysicalTarget::LocalBrowser { .. })
        ) {
            return crate::host_pc_driver::read_host_pc_telemetry(device_id);
        }
        if let Some(PhysicalTarget::Adb { serial }) = self.resolve_physical_target(device_id) {
            let (temp_c, battery_pct) = self.query_adb_telemetry(&serial);
            let mem_mb = find_adb_binary()
                .and_then(|adb_bin| {
                    Command::new(&adb_bin)
                        .args(["-s", &serial, "shell", "cat", "/proc/meminfo"])
                        .output()
                        .ok()
                })
                .filter(|o| o.status.success())
                .and_then(|o| parse_proc_meminfo_used_mb(&String::from_utf8_lossy(&o.stdout)))
                .unwrap_or(512);
            return EdgeToCloudPacket::TelemetryTick {
                device_id: device_id.to_string(),
                cpu_pct: 0.0,
                mem_mb,
                temp_c,
                battery_pct,
            };
        }
        if let Some(PhysicalTarget::Hdc { serial }) = self.resolve_physical_target(device_id) {
            let (temp_c, battery_pct) = self.query_hdc_telemetry(&serial);
            return EdgeToCloudPacket::TelemetryTick {
                device_id: device_id.to_string(),
                cpu_pct: 0.0,
                mem_mb: 0,
                temp_c,
                battery_pct,
            };
        }
        self.fallback.read_telemetry(device_id)
    }
}

/// 通过 HarmonyOS `hdc` 采集一帧真实原生分辨率 JPEG 画面，自动解析真实宽高并确保并发调用不冲突。
pub fn capture_hdc_jpeg(hdc_bin: &std::path::Path, serial: &str) -> Option<(Vec<u8>, u32, u32)> {
    let uid = ulid::Ulid::generate();
    let remote = format!("/data/local/tmp/wb_snap_{uid}.jpeg");
    let local = crate::runtime::workbench_tmp_dir().join(format!("wb_hdc_snap_{uid}.jpeg"));
    let run_hdc = |args: &[&str]| {
        let mut cmd = Command::new(hdc_bin);
        if let Some(parent) = hdc_bin.parent() {
            cmd.env("DYLD_LIBRARY_PATH", parent);
        }
        cmd.arg("-t").arg(serial).args(args).output()
    };

    let snap_ok = matches!(
        run_hdc(&["shell", "snapshot_display", "-f", &remote]),
        Ok(o) if o.status.success()
    );
    if !snap_ok {
        return None;
    }

    let local_str = local.to_string_lossy().to_string();
    let recv_ok = matches!(
        run_hdc(&["file", "recv", &remote, &local_str]),
        Ok(o) if o.status.success()
    );
    let _ = run_hdc(&["shell", "rm", "-f", &remote]);

    if !recv_ok {
        let _ = std::fs::remove_file(&local);
        return None;
    }
    let bytes = std::fs::read(&local).ok()?;
    let _ = std::fs::remove_file(&local);
    if bytes.len() <= 256 || !bytes.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let (w, h) = crate::host_pc_driver::parse_jpeg_dimensions(&bytes).unwrap_or((1216, 2688));
    Some((bytes, w, h))
}

pub fn parse_proc_meminfo_used_mb(raw: &str) -> Option<u32> {
    let mut total_kb: Option<u64> = None;
    let mut avail_kb: Option<u64> = None;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest.split_whitespace().next().and_then(|v| v.parse().ok());
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest.split_whitespace().next().and_then(|v| v.parse().ok());
        }
    }
    match (total_kb, avail_kb) {
        (Some(t), Some(a)) if t >= a => u32::try_from((t - a) / 1024).ok(),
        _ => None,
    }
}

pub fn parse_display_cur_size(raw: &str) -> Option<(u32, u32)> {
    for token in raw.split_whitespace() {
        if let Some(dim) = token.strip_prefix("cur=") {
            if let Some((w_str, h_str)) = dim.split_once('x') {
                if let (Ok(w), Ok(h)) = (w_str.parse::<u32>(), h_str.parse::<u32>()) {
                    if w > 0 && h > 0 {
                        return Some((w, h));
                    }
                }
            }
        }
    }
    None
}

pub fn parse_wm_size(raw: &str) -> Option<(u32, u32)> {
    // 优先取 Override size，否则取 Physical size
    let mut best: Option<(u32, u32)> = None;
    for line in raw.lines() {
        let Some((_, right)) = line.split_once(':') else {
            continue;
        };
        let Some((w_str, h_str)) = right.trim().split_once('x') else {
            continue;
        };
        if let (Ok(w), Ok(h)) = (w_str.trim().parse::<u32>(), h_str.trim().parse::<u32>()) {
            if w > 0 && h > 0 {
                best = Some((w, h));
            }
        }
    }
    best
}

/// 解析 `wm size; dumpsys input | grep SurfaceOrientation`（仅 ~60 字节），自动按横竖屏朝向交换宽高。
pub fn parse_wm_size_with_orientation(raw: &str) -> Option<(u32, u32)> {
    let (w, h) = parse_wm_size(raw)?;
    let orientation = raw
        .lines()
        .find_map(|line| {
            let trimmed = line.trim();
            trimmed
                .strip_prefix("SurfaceOrientation:")
                .and_then(|v| v.trim().parse::<u32>().ok())
        })
        .unwrap_or(0);
    if orientation == 1 || orientation == 3 {
        Some((h, w))
    } else {
        Some((w, h))
    }
}

pub fn parse_png_dimensions(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() < 24 || &png[0..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    Some((w, h))
}

pub fn parse_dumpsys_battery(raw: &str) -> (Option<f32>, Option<u8>) {
    let mut temp_c = None;
    let mut level = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(v) = trimmed.strip_prefix("level:") {
            level = v.trim().parse::<u8>().ok();
        } else if let Some(v) = trimmed.strip_prefix("temperature:") {
            temp_c = v.trim().parse::<f32>().ok().map(|t| t / 10.0);
        }
    }
    (temp_c, level)
}

fn escape_adb_input_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            ' ' => out.push_str("%s"),
            '\\' | '"' | '\'' | ';' | '&' | '|' | '$' | '`' | '(' | ')' | '<' | '>' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn shell_single_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

fn format_adb_err(stdout: &[u8], stderr: &[u8]) -> String {
    let err = String::from_utf8_lossy(stderr).trim().to_string();
    let out = String::from_utf8_lossy(stdout).trim().to_string();
    let raw = if !err.is_empty() { err } else { out };
    let snippet: String = raw.chars().take(180).collect();
    if snippet.is_empty() {
        "未知 ADB 错误".to_string()
    } else if snippet.contains("INJECT_EVENTS") || snippet.contains("SecurityException") {
        format!("{snippet}（请在手机开发者选项开启「禁止权限监控」/「USB 调试（安全设置）」）")
    } else {
        snippet
    }
}

/// 从 `adb shell cmd package resolve-activity --brief <pkg>` 解析 Android 应用主启动组件（如 `com.yangcong345.zhike/.splash.SplashActivity`）。
fn resolve_adb_launcher_component(
    adb_bin: &PathBuf,
    serial: &str,
    pkg: &str,
) -> Option<String> {
    let out = Command::new(adb_bin)
        .args([
            "-s",
            serial,
            "shell",
            "cmd",
            "package",
            "resolve-activity",
            "--brief",
            pkg,
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_adb_resolved_component(&String::from_utf8_lossy(&out.stdout), pkg)
}

fn parse_adb_resolved_component(raw: &str, pkg: &str) -> Option<String> {
    for line in raw.lines().rev().map(str::trim) {
        if let Some((p, act)) = line.split_once('/') {
            if p == pkg && !act.is_empty() && is_valid_bundle_ident(act) {
                return Some(line.to_string());
            }
        }
    }
    None
}

fn is_valid_bundle_ident(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 160
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '$'))
}

/// 解析 `hdc shell hidumper -s RenderService -a screen` 中的真实渲染分辨率（例如 `render resolution=1216x2688`）。
pub fn parse_hdc_render_screen_size(raw: &str) -> Option<(u32, u32)> {
    for needle in ["render resolution=", "physical resolution=", "activeMode: "] {
        if let Some(idx) = raw.find(needle) {
            let rest = &raw[idx + needle.len()..];
            let token = rest
                .split(|c: char| c == ',' || c.is_whitespace())
                .next()
                .unwrap_or("");
            if let Some((w_str, h_str)) = token.split_once('x') {
                if let (Ok(w), Ok(h)) = (w_str.parse::<u32>(), h_str.parse::<u32>()) {
                    if w > 0 && h > 0 {
                        return Some((w, h));
                    }
                }
            }
        }
    }
    None
}

/// 解析 `hdc shell hidumper -s BatteryService -a -i` 中的电量与温度（0.1℃ 单位）。
pub fn parse_hdc_battery_info(raw: &str) -> (Option<f32>, Option<u8>) {
    let mut temp_c = None;
    let mut capacity = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(v) = trimmed.strip_prefix("capacity:") {
            capacity = v.trim().parse::<u8>().ok();
        } else if let Some(v) = trimmed.strip_prefix("temperature:") {
            temp_c = v.trim().parse::<f32>().ok().map(|t| t / 10.0);
        }
    }
    (temp_c, capacity)
}

/// 从 `hdc shell bm dump -n <bundle>` 自动解析鸿蒙应用的主入口 Ability（如 `EntryAbility`）。
fn resolve_hdc_main_ability(
    hdc_bin: &PathBuf,
    serial: &str,
    bundle_name: &str,
) -> Option<String> {
    let mut cmd = Command::new(hdc_bin);
    if let Some(parent) = hdc_bin.parent() {
        cmd.env("DYLD_LIBRARY_PATH", parent);
    }
    let out = cmd
        .args(["-t", serial, "shell", &format!("bm dump -n {bundle_name}")])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let json_start = raw.find('{')?;
    let val: serde_json::Value = serde_json::from_str(&raw[json_start..]).ok()?;
    if let Some(mods) = val.get("hapModuleInfos").and_then(|v| v.as_array()) {
        for m in mods {
            for key in ["mainElementName", "mainAbility"] {
                if let Some(name) = m
                    .get(key)
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && is_valid_bundle_ident(s))
                {
                    return Some(name.to_string());
                }
            }
        }
    }
    None
}

/// 按设备序列号复用的 `scrcpy-server` 纯控制通道（`video=false audio=false control=true`），
/// 用于高速清空输入框与剪贴板直贴（绕过国产中文输入法联想拦截），避免重复拉起服务端进程。
struct ScrcpyControlSession {
    adb_bin: PathBuf,
    serial: String,
    local_port: u16,
    child: Child,
    stream: TcpStream,
    seq: u64,
}

impl ScrcpyControlSession {
    fn connect(
        adb_bin: &PathBuf,
        serial: &str,
        jar_path: &PathBuf,
        server_ver: &str,
    ) -> Result<Self, String> {
        let remote_jar = "/data/local/tmp/wb-scrcpy-server.jar";
        let jar_exists = Command::new(adb_bin)
            .args(["-s", serial, "shell", &format!("[ -s {remote_jar} ]")])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !jar_exists {
            let push = Command::new(adb_bin)
                .args([
                    "-s",
                    serial,
                    "push",
                    &jar_path.to_string_lossy(),
                    remote_jar,
                ])
                .output()
                .map_err(|e| format!("adb push scrcpy-server 失败: {e}"))?;
            if !push.status.success() {
                return Err(format!(
                    "adb push scrcpy-server 失败: {}",
                    format_adb_err(&push.stdout, &push.stderr)
                ));
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("分配本地控制端口失败: {e}"))?;
        let local_port = listener
            .local_addr()
            .map_err(|e| format!("读取本地端口失败: {e}"))?
            .port();
        drop(listener);

        let scid = format!("{:08x}", (ulid::Ulid::generate().0 as u32) & 0x7fff_ffff);
        let fwd = Command::new(adb_bin)
            .args([
                "-s",
                serial,
                "forward",
                &format!("tcp:{local_port}"),
                &format!("localabstract:scrcpy_{scid}"),
            ])
            .output()
            .map_err(|e| format!("adb forward 失败: {e}"))?;
        if !fwd.status.success() {
            return Err(format!(
                "adb forward 失败: {}",
                format_adb_err(&fwd.stdout, &fwd.stderr)
            ));
        }

        let shell_cmd = format!(
            "CLASSPATH={remote_jar} app_process / com.genymobile.scrcpy.Server {server_ver} \
             scid={scid} tunnel_forward=true video=false audio=false control=true cleanup=false"
        );
        let mut child = Command::new(adb_bin)
            .args(["-s", serial, "shell", &shell_cmd])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("启动 scrcpy 控制服务失败: {e}"))?;

        let mut connected: Option<TcpStream> = None;
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(120));
            if let Ok(Some(exit)) = child.try_wait() {
                let _ = Command::new(adb_bin)
                    .args(["-s", serial, "forward", "--remove", &format!("tcp:{local_port}")])
                    .output();
                return Err(format!("scrcpy 控制服务提前退出: {exit}"));
            }
            if let Ok(mut s) = TcpStream::connect_timeout(
                &format!("127.0.0.1:{local_port}").parse().unwrap(),
                Duration::from_millis(600),
            ) {
                let _ = s.set_read_timeout(Some(Duration::from_millis(1500)));
                let _ = s.set_write_timeout(Some(Duration::from_millis(1500)));
                let _ = s.set_nodelay(true);
                let mut dummy = [0u8; 1];
                if s.read_exact(&mut dummy).is_ok() {
                    connected = Some(s);
                    break;
                }
            }
        }

        let Some(stream) = connected else {
            let _ = child.kill();
            let _ = child.wait();
            let _ = Command::new(adb_bin)
                .args(["-s", serial, "forward", "--remove", &format!("tcp:{local_port}")])
                .output();
            return Err("连接 scrcpy 控制 socket 超时".to_string());
        };

        Ok(Self {
            adb_bin: adb_bin.clone(),
            serial: serial.to_string(),
            local_port,
            child,
            stream,
            seq: 1,
        })
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn send_key(&mut self, keycode: u32, metastate: u32) -> Result<(), String> {
        let down = encode_scrcpy_inject_keycode(0, keycode, 0, metastate);
        let up = encode_scrcpy_inject_keycode(1, keycode, 0, metastate);
        self.stream
            .write_all(&down)
            .and_then(|_| self.stream.write_all(&up))
            .map_err(|e| format!("写入 scrcpy 按键事件失败: {e}"))
    }

    fn clear_focused_field(&mut self) -> Result<(), String> {
        // 1) 优先发送 Ctrl+A（KEYCODE_A=29, AMETA_CTRL_ON|AMETA_CTRL_LEFT_ON=0x3000）+ DEL：
        //    对 Android WebView 多行 `<textarea>`（如百字数学解答题）可瞬间全选清空全部文本，避免旧答案残留混贴；
        // 2) 再补发 MOVE_END + 36×DEL + 8×FORWARD_DEL，兜底 ColorOS/搜狗安全键盘等忽略 Ctrl+A 的原生输入框；
        // 3) 留足 450ms 让 InputDispatcher 排空删除事件，防止后续 SET_CLIPBOARD(paste=true) 被误删。
        self.send_key(29, 0x3000)?; // CTRL + A
        self.send_key(67, 0)?; // KEYCODE_DEL
        let _ = self.stream.flush();
        std::thread::sleep(Duration::from_millis(80));
        self.send_key(123, 0)?; // KEYCODE_MOVE_END
        for _ in 0..36 {
            self.send_key(67, 0)?; // KEYCODE_DEL
        }
        for _ in 0..8 {
            self.send_key(112, 0)?; // KEYCODE_FORWARD_DEL
        }
        let _ = self.stream.flush();
        std::thread::sleep(Duration::from_millis(450));
        Ok(())
    }

    fn paste_text_and_wipe_clipboard(&mut self, text: &str) -> Result<(), String> {
        self.seq = self.seq.wrapping_add(1);
        let pkt = encode_scrcpy_set_clipboard(self.seq, true, text);
        self.stream
            .write_all(&pkt)
            .and_then(|_| self.stream.flush())
            .map_err(|e| format!("写入 scrcpy 剪贴板粘贴指令失败: {e}"))?;
        // 留足 350ms 让目标 EditText 完整消费 KEYCODE_PASTE 后再清空剪贴板
        std::thread::sleep(Duration::from_millis(350));

        // 隐私保护：粘贴后立即清空设备剪贴板，避免密码残留
        self.seq = self.seq.wrapping_add(1);
        let wipe = encode_scrcpy_set_clipboard(self.seq, false, "");
        let _ = self.stream.write_all(&wipe);
        let _ = self.stream.flush();
        std::thread::sleep(Duration::from_millis(60));
        Ok(())
    }
}

impl Drop for ScrcpyControlSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = Command::new(&self.adb_bin)
            .args([
                "-s",
                &self.serial,
                "forward",
                "--remove",
                &format!("tcp:{}", self.local_port),
            ])
            .output();
    }
}

fn scrcpy_control_sessions() -> &'static Mutex<HashMap<String, ScrcpyControlSession>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, ScrcpyControlSession>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 主动释放指定 Android 设备的 `scrcpy-server` 纯控制通道（测试结束或 ADB 断连恢复前调用，防止僵尸进程占满 USB 通道）。
pub fn release_scrcpy_control_session(serial: &str) {
    if let Ok(mut pool) = scrcpy_control_sessions().lock() {
        pool.remove(serial);
    }
}

/// 判断 ADB/HDC 报错文本是否属于底层硬件连接中断/设备离线类故障。
pub fn is_adb_disconnect_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    (lower.contains("device '") && lower.contains("not found"))
        || lower.contains("device offline")
        || lower.contains("no devices/emulators found")
        || lower.contains("device closed")
        || lower.contains("protocol fault")
        || lower.contains("cannot connect to")
        || lower.contains("broken pipe")
        || lower.contains("connection reset by peer")
        || lower.contains("connect target failed")
}

/// 尝试自动恢复断开的 ADB 连接：
/// 1) 立即清理旧 `scrcpy` 控制会话；
/// 2) TCP 设备执行 `adb connect`，USB 设备执行 `adb reconnect offline`；
/// 3) 最多等待 1.5s 检查原序列号是否恢复；若 USB 掉线但同物理机（`ro.serialno` 匹配）的 Wi-Fi ADB 在线，无缝切换至 Wi-Fi 通道。
pub fn try_recover_adb_connection(adb_bin: &std::path::Path, serial: &str) -> Option<String> {
    release_scrcpy_control_session(serial);

    if serial.contains(':') {
        let _ = Command::new(adb_bin).args(["connect", serial]).output();
    } else {
        if let Some(promoted) = crate::adb_stability::promoted_tcp_for_usb(serial) {
            let _ = Command::new(adb_bin).args(["connect", &promoted]).output();
            if Command::new(adb_bin)
                .args(["-s", &promoted, "get-state"])
                .output()
                .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "device")
                .unwrap_or(false)
            {
                return Some(promoted);
            }
        }
        let _ = Command::new(adb_bin).args(["reconnect", "offline"]).output();
        let _ = crate::adb_stability::try_recover_stuck_macos_usb_adb(adb_bin);
    }

    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(500));
        }
        let Ok(out) = Command::new(adb_bin).args(["devices", "-l"]).output() else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let parsed = parse_adb_devices_output(&String::from_utf8_lossy(&out.stdout));
        if parsed
            .iter()
            .any(|(s, st, _)| s == serial && st == "device")
        {
            return Some(serial.to_string());
        }
        // USB 线短暂断连时，检查同一部物理机是否已开启 Wi-Fi TCP ADB（通过 ro.serialno 严格比对防串机）
        if !serial.contains(':') {
            for (cand, st, _) in &parsed {
                if st == "device" && cand.contains(':') {
                    if let Ok(prop) = Command::new(adb_bin)
                        .args(["-s", cand, "shell", "getprop", "ro.serialno"])
                        .output()
                    {
                        if prop.status.success()
                            && String::from_utf8_lossy(&prop.stdout).trim() == serial
                        {
                            warn!(
                                old_usb_serial = %serial,
                                wifi_serial = %cand,
                                "USB ADB dropped; seamlessly failing over to Wi-Fi ADB of the same physical device"
                            );
                            return Some(cand.clone());
                        }
                    }
                }
            }
        }
    }
    None
}

fn scrcpy_control_send_key(
    adb_bin: &PathBuf,
    serial: &str,
    jar_path: &PathBuf,
    server_ver: &str,
    keycode: u32,
    metastate: u32,
) -> Result<(), String> {
    let mut pool = scrcpy_control_sessions()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for attempt in 0..2 {
        let need_new = match pool.get_mut(serial) {
            Some(sess) => !sess.is_alive(),
            None => true,
        };
        if need_new {
            pool.remove(serial);
            let fresh = ScrcpyControlSession::connect(adb_bin, serial, jar_path, server_ver)?;
            pool.insert(serial.to_string(), fresh);
        }
        let sess = pool.get_mut(serial).expect("session just inserted");
        match sess.send_key(keycode, metastate).and_then(|_| {
            sess.stream
                .flush()
                .map_err(|e| format!("刷新 scrcpy 按键控制通道失败: {e}"))
        }) {
            Ok(()) => return Ok(()),
            Err(err) => {
                pool.remove(serial);
                if attempt == 1 {
                    return Err(err);
                }
            }
        }
    }
    Err("scrcpy 控制键发送失败".to_string())
}

fn scrcpy_control_input_text(
    adb_bin: &PathBuf,
    serial: &str,
    jar_path: &PathBuf,
    server_ver: &str,
    text: &str,
    clear_first: bool,
    submit: bool,
) -> Result<(), String> {
    let mut pool = scrcpy_control_sessions()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for attempt in 0..2 {
        let need_new = match pool.get_mut(serial) {
            Some(sess) => !sess.is_alive(),
            None => true,
        };
        if need_new {
            pool.remove(serial);
            let fresh = ScrcpyControlSession::connect(adb_bin, serial, jar_path, server_ver)?;
            pool.insert(serial.to_string(), fresh);
        }
        let sess = pool.get_mut(serial).expect("session just inserted");
        let run_res = (|| -> Result<(), String> {
            if clear_first {
                sess.clear_focused_field()?;
            }
            if !text.is_empty() {
                sess.paste_text_and_wipe_clipboard(text)?;
            }
            if submit {
                std::thread::sleep(Duration::from_millis(100));
                sess.send_key(66, 0)?; // KEYCODE_ENTER
                let _ = sess.stream.flush();
            }
            Ok(())
        })();
        match run_res {
            Ok(()) => return Ok(()),
            Err(err) => {
                pool.remove(serial);
                if attempt == 1 {
                    return Err(err);
                }
            }
        }
    }
    Err("scrcpy 控制通道重试后仍失败".to_string())
}

/// 编码 scrcpy `SC_CONTROL_MSG_TYPE_INJECT_KEYCODE` (type=0) 控制帧。
pub fn encode_scrcpy_inject_keycode(
    action: u8,
    keycode: u32,
    repeat: u32,
    metastate: u32,
) -> [u8; 14] {
    let mut buf = [0u8; 14];
    buf[0] = 0u8; // SC_CONTROL_MSG_TYPE_INJECT_KEYCODE
    buf[1] = action;
    buf[2..6].copy_from_slice(&keycode.to_be_bytes());
    buf[6..10].copy_from_slice(&repeat.to_be_bytes());
    buf[10..14].copy_from_slice(&metastate.to_be_bytes());
    buf
}

/// 编码 scrcpy v2.1+ / v3+ / v5+ `SC_CONTROL_MSG_TYPE_SET_CLIPBOARD` (type=9) 控制帧。
pub fn encode_scrcpy_set_clipboard(sequence: u64, paste: bool, text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut buf = Vec::with_capacity(14 + bytes.len());
    buf.push(9u8); // SC_CONTROL_MSG_TYPE_SET_CLIPBOARD
    buf.extend_from_slice(&sequence.to_be_bytes());
    buf.push(if paste { 1u8 } else { 0u8 });
    buf.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    buf.extend_from_slice(bytes);
    buf
}

/// 解析 `dumpsys input_method` + `dumpsys SurfaceFlinger --list`（或 `dumpsys window`）输出，
/// 判断是否展开了常规软键盘或国产厂商安全密码键盘（如 OPPO `OppoSecurityInputMethod` / MIUI / Vivo / 华为安全键盘）。
/// 注意：SurfaceFlinger 中带十六进制 WindowState 前缀的行（如 `216e193 OppoSecurityInputMethod#0`）
/// 在键盘收起后仍会常驻，只有无十六进制前缀的活跃 BufferLayer（如 `OppoSecurityInputMethod#0`）才表示键盘真实展开。
pub fn parse_m_input_shown(raw: &str) -> bool {
    if raw.contains("mInputShown=true") {
        return true;
    }
    const OEM_SECURITY_KB_PATTERNS: &[&str] = &[
        "SecurityInputMethod",
        "SecurityKeyboard",
        "SafeKeyboard",
        "SecureKeyboard",
        "SecInputMethod",
        "ColorSecurityPopup",
    ];
    raw.lines().any(|line| {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return false;
        }
        let has_leading_hex_container = trimmed.split_once(' ').is_some_and(|(first, _)| {
            (6..=10).contains(&first.len()) && first.chars().all(|c| c.is_ascii_hexdigit())
        });
        let is_active_sf_layer =
            trimmed.contains('#') && !has_leading_hex_container && !trimmed.contains('=');
        let is_surface_line = trimmed.contains("mSurface=Surface(") || is_active_sf_layer;
        is_surface_line && OEM_SECURITY_KB_PATTERNS.iter().any(|kw| trimmed.contains(kw))
    })
}

/// 仅当 Android 常规软键盘（`mInputShown=true`）或厂商安全键盘（如 `OppoSecurityInputMethod` 活跃 Surface）
/// 确实处于展开状态时发送 `KEYCODE_BACK` 收起键盘，既可消除 `FLAG_SECURE` 与横屏 `ADJUST_PAN` 遮挡，又绝不误触发页面返回。
/// 使用轻量 `dumpsys SurfaceFlinger --list`（~1.5KB）替代数百 KB 的 `dumpsys window windows`，避免 macOS ADB 37.x USB 过载。
fn dismiss_adb_soft_keyboard_if_shown(adb_bin: &PathBuf, serial: &str) -> bool {
    let shown = Command::new(adb_bin)
        .args([
            "-s",
            serial,
            "shell",
            "dumpsys input_method | grep mInputShown; dumpsys SurfaceFlinger --list | grep -iE '(SecurityInputMethod|SecurityKeyboard|SafeKeyboard|SecureKeyboard|SecInputMethod|ColorSecurityPopup)' || true",
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| parse_m_input_shown(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or(false);
    if !shown {
        return false;
    }
    let _ = Command::new(adb_bin)
        .args(["-s", serial, "shell", "input", "keyevent", "4"])
        .output();
    std::thread::sleep(Duration::from_millis(360));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wm_size_and_battery() {
        let cur = "  init=1600x2560 400dpi cur=2560x1600 app=2560x1600";
        assert_eq!(parse_display_cur_size(cur), Some((2560, 1600)));

        let wm = "Physical size: 2560x1600\nOverride size: 1280x800\n";
        assert_eq!(parse_wm_size(wm), Some((1280, 800)));

        let bat = "Current Battery Service state:\n  level: 87\n  temperature: 342\n";
        assert_eq!(parse_dumpsys_battery(bat), (Some(34.2), Some(87)));

        let hdc_screen = "screen[0]: id=0, render resolution=1216x2688, physical resolution=1216x2688";
        assert_eq!(parse_hdc_render_screen_size(hdc_screen), Some((1216, 2688)));

        let hdc_bat = "capacity: 73 \ntemperature: 320 \n";
        assert_eq!(parse_hdc_battery_info(hdc_bat), (Some(32.0), Some(73)));

        let resolved = "priority=0 preferredOrder=0 match=0x108000 specificIndex=-1 isDefault=false\ncom.yangcong345.zhike/.splash.SplashActivity\n";
        assert_eq!(
            parse_adb_resolved_component(resolved, "com.yangcong345.zhike").as_deref(),
            Some("com.yangcong345.zhike/.splash.SplashActivity")
        );

        let wm_land = "Physical size: 1080x2340\n      SurfaceOrientation: 1\n";
        assert_eq!(parse_wm_size_with_orientation(wm_land), Some((2340, 1080)));
        let wm_port = "Physical size: 1080x2340\n      SurfaceOrientation: 0\n";
        assert_eq!(parse_wm_size_with_orientation(wm_port), Some((1080, 2340)));

        let kc = encode_scrcpy_inject_keycode(0, 67, 0, 0);
        assert_eq!(kc.len(), 14);
        assert_eq!(kc[0], 0);
        assert_eq!(kc[1], 0);
        assert_eq!(u32::from_be_bytes([kc[2], kc[3], kc[4], kc[5]]), 67);

        let clip = encode_scrcpy_set_clipboard(42, true, "MixCase987测试");
        assert_eq!(clip[0], 9);
        assert_eq!(u64::from_be_bytes(clip[1..9].try_into().unwrap()), 42);
        assert_eq!(clip[9], 1);
        assert_eq!(
            u32::from_be_bytes(clip[10..14].try_into().unwrap()) as usize,
            "MixCase987测试".len()
        );
        assert_eq!(&clip[14..], "MixCase987测试".as_bytes());

        assert!(parse_m_input_shown("  mShowRequested=true mInputShown=true\n"));
        assert!(parse_m_input_shown(
            "  mInputShown=false\n  mSurface=Surface(name=OppoSecurityInputMethod)/@0x37dbf5\n"
        ));
        assert!(parse_m_input_shown(
            "  mInputShown=false\nOppoSecurityInputMethod#0\n"
        ));
        assert!(!parse_m_input_shown(
            "  mInputShown=false\n216e193 OppoSecurityInputMethod#0\n82cf4a0 ColorSecurityPopupWindow#0\n"
        ));
        assert!(!parse_m_input_shown(
            "  mInputShown=false\n  mCurMethodId=com.coloros.SecurityInputMethod/.Service\n"
        ));
        assert!(!parse_m_input_shown("  mShowRequested=false mInputShown=false\n"));

        assert!(is_adb_disconnect_error("adb: device '2c34fa2' not found"));
        assert!(is_adb_disconnect_error("error: device offline"));
        assert!(is_adb_disconnect_error("protocol fault (couldn't read status)"));
        assert!(!is_adb_disconnect_error("click succeeded"));
    }
}
