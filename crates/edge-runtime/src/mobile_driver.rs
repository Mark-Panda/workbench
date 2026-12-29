use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use shared_protocol::{DevicePrivacyHygienePolicy, EdgeToCloudPacket, ViewportControlAction};
use tracing::{debug, warn};

use crate::discovery::{
    find_adb_binary, find_hdc_binary, parse_adb_devices_output, parse_hdc_targets_verbose_output,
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
        if let Ok(cache) = self.screen_sizes.lock() {
            if let Some(&sz) = cache.get(serial) {
                return sz;
            }
        }
        // 优先读取 dumpsys window displays 中的 cur=WxH（随横竖屏实时变化），其次回退 wm size
        let parsed = Command::new(adb_bin)
            .args(["-s", serial, "shell", "dumpsys", "window", "displays"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| parse_display_cur_size(&String::from_utf8_lossy(&o.stdout)))
            .or_else(|| {
                Command::new(adb_bin)
                    .args(["-s", serial, "shell", "wm", "size"])
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .and_then(|o| parse_wm_size(&String::from_utf8_lossy(&o.stdout)))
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
        let (w, h) = self.query_adb_screen_size(adb_bin, serial);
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
                        _ => (false, "[ADB 真机] 滑动执行失败".to_string(), false),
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
                        _ => (false, "[ADB 真机] 点击指令执行失败".to_string(), false),
                    }
                }
            }
            ViewportControlAction::ManualInputText {
                text,
                submit,
                clear_first,
            } => {
                if *clear_first {
                    // 单次 adb shell 批量执行：移至末尾 + Ctrl+A 全选 + 24 次退格兜底（兼容鸿蒙/国产输入法忽略 Ctrl+A 的场景），
                    // 随后留出 150ms 给输入法清空组合态，避免吞首字母或残留旧词。
                    let _ = Command::new(adb_bin)
                        .args([
                            "-s",
                            serial,
                            "shell",
                            "input keyevent 123; input keycombination 113 29 2>/dev/null; input keyevent 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67 67",
                        ])
                        .output();
                    std::thread::sleep(std::time::Duration::from_millis(150));
                }
                let escaped = escape_adb_input_text(text);
                let res = Command::new(adb_bin)
                    .args(["-s", serial, "shell", "input", "text", &escaped])
                    .output();
                if *submit {
                    std::thread::sleep(std::time::Duration::from_millis(120));
                    let _ = Command::new(adb_bin)
                        .args(["-s", serial, "shell", "input", "keyevent", "66"])
                        .output();
                }
                match res {
                    Ok(o) if o.status.success() => (
                        true,
                        if *clear_first {
                            format!("[ADB 真机] 已清空旧词并输入 {} 字符", text.chars().count())
                        } else {
                            format!("[ADB 真机] 已输入 {} 字符", text.chars().count())
                        },
                        false,
                    ),
                    _ => (false, "[ADB 真机] 文本输入失败".to_string(), false),
                }
            }
            ViewportControlAction::ManualKey { key } => {
                let code = match key.trim().to_ascii_lowercase().as_str() {
                    "back" => Some("4"),
                    "home" => Some("3"),
                    "enter" | "return" => Some("66"),
                    "search" => Some("84"),
                    "escape" | "esc" => Some("111"),
                    "delete" | "backspace" => Some("67"),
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
                let res = if let Some(ab) = ability_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && is_valid_bundle_ident(s))
                {
                    let component = format!("{pkg}/{ab}");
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
                        (true, format!("[ADB 真机] 已启动应用 {pkg}"), false)
                    }
                    _ => (false, format!("[ADB 真机] 启动应用 {pkg} 失败"), false),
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
                    return self.execute_adb_control(&adb_bin, &serial, command);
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
    }
}
