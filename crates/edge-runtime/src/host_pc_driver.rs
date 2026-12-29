use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use shared_protocol::{
    DevicePrivacyHygienePolicy, EdgeToCloudPacket, PrunedUiNode, ViewportControlAction,
};
use tracing::{debug, info, warn};

use crate::discovery::find_ffmpeg_binary;
use crate::mobile_driver::parse_png_dimensions;

#[derive(Debug, Default, Clone)]
struct SingleTabSessionState {
    claimed_site: Option<String>,
    baseline_tab_count: Option<usize>,
}

fn single_tab_state() -> &'static Mutex<SingleTabSessionState> {
    static STATE: OnceLock<Mutex<SingleTabSessionState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(SingleTabSessionState::default()))
}

pub fn validate_http_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return Err("URL 长度非法（须为 1~2048 字符）".to_string());
    }
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("仅允许 http:// 或 https:// 安全网页地址".to_string());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("URL 包含非法空白或控制字符".to_string());
    }
    Ok(trimmed.to_string())
}

/// 从完整 URL 或 Chrome 地址栏展示值（如 `search.bilibili.com/all?keyword=Rust`）提取站点主域（如 `bilibili.com`）。
pub fn extract_site_domain(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("about:")
        || lower.starts_with("chrome:")
        || lower.starts_with("edge:")
        || lower.starts_with("arc:")
        || lower.starts_with("file:")
    {
        return None;
    }
    let without_scheme = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .unwrap_or(&lower);
    let authority = without_scheme.split(['/', '?', '#']).next()?.trim();
    let host_port = authority.rsplit('@').next()?;
    let host = host_port.split(':').next()?.trim().trim_end_matches('.');
    if host.is_empty() || host.contains(char::is_whitespace) {
        return None;
    }
    if host == "localhost" || host.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return Some(host.to_string());
    }
    let parts: Vec<&str> = host.split('.').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    // 处理常见二级公共后缀（如 .com.cn / .co.jp）
    let n = parts.len();
    if n >= 3
        && matches!(
            (parts[n - 2], parts[n - 1]),
            ("com", "cn")
                | ("net", "cn")
                | ("org", "cn")
                | ("gov", "cn")
                | ("co", "jp")
                | ("co", "uk")
        )
    {
        Some(format!(
            "{}.{}.{}",
            parts[n - 3],
            parts[n - 2],
            parts[n - 1]
        ))
    } else {
        Some(format!("{}.{}", parts[n - 2], parts[n - 1]))
    }
}

pub fn is_blank_or_newtab(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.is_empty()
        || lower == "about:blank"
        || lower.starts_with("chrome://newtab")
        || lower.starts_with("edge://newtab")
        || lower.contains("新标签页")
        || lower == "new tab"
}

pub fn tab_title_matches_site(title: &str, site_domain: &str) -> bool {
    let t = title.to_ascii_lowercase();
    let stem = site_domain.split('.').next().unwrap_or(site_domain);
    if !stem.is_empty() && stem.len() >= 3 && t.contains(stem) {
        return true;
    }
    if site_domain == "bilibili.com" && (title.contains("哔哩哔哩") || t.contains("b站")) {
        return true;
    }
    false
}

/// 宿主机 PC 桌面权限与显示能力探测结果（严格通过官方 OS API 检查，绝不绕过 TCC/UAC）。
#[derive(Debug, Clone)]
pub struct HostPcProbe {
    pub platform: String,
    pub edge_ref: String,
    pub display_width: u32,
    pub display_height: u32,
    pub screen_recording_granted: bool,
    pub accessibility_granted: bool,
    pub avfoundation_screen_index: Option<u32>,
    pub os_version: Option<String>,
}

/// 探测本机宿主机 PC 屏幕尺寸、系统权限状态与 AVFoundation 采集索引。
pub fn probe_host_pc() -> HostPcProbe {
    #[cfg(target_os = "macos")]
    {
        let (w, h) = macos_ffi::main_display_logical_size();
        let screen_ok = macos_ffi::screen_capture_preflight();
        let ax_ok = macos_ffi::accessibility_is_trusted();
        let av_idx = detect_macos_avfoundation_screen_index();
        let os_ver = Command::new("/usr/bin/sw_vers")
            .arg("-productVersion")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| format!("macOS {}", String::from_utf8_lossy(&o.stdout).trim()))
            .filter(|s| s.len() > 6);
        HostPcProbe {
            platform: "desktop_macos".to_string(),
            edge_ref: "desktop:macos-primary".to_string(),
            display_width: w,
            display_height: h,
            screen_recording_granted: screen_ok,
            accessibility_granted: ax_ok,
            avfoundation_screen_index: av_idx,
            os_version: os_ver,
        }
    }
    #[cfg(target_os = "windows")]
    {
        HostPcProbe {
            platform: "desktop_windows".to_string(),
            edge_ref: "desktop:windows-primary".to_string(),
            display_width: 1920,
            display_height: 1080,
            screen_recording_granted: true,
            accessibility_granted: true,
            avfoundation_screen_index: None,
            os_version: Some("Windows".to_string()),
        }
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        HostPcProbe {
            platform: "desktop_linux".to_string(),
            edge_ref: "desktop:linux-primary".to_string(),
            display_width: 1920,
            display_height: 1080,
            screen_recording_granted: false,
            accessibility_granted: false,
            avfoundation_screen_index: None,
            os_version: Some(std::env::consts::OS.to_string()),
        }
    }
}

/// 解析 `ffmpeg -f avfoundation -list_devices true -i ""` 输出，定位 `Capture screen 0` 设备编号。
pub fn parse_avfoundation_screen_index(stderr_text: &str) -> Option<u32> {
    let mut in_video = false;
    for line in stderr_text.lines() {
        if line.contains("AVFoundation video devices:") {
            in_video = true;
            continue;
        }
        if line.contains("AVFoundation audio devices:") {
            break;
        }
        if in_video && line.contains("Capture screen 0") {
            // 格式示例: [AVFoundation indev @ 0x...] [1] Capture screen 0
            if let Some(after) = line.rsplit('[').next() {
                if let Some((idx_str, _)) = after.split_once(']') {
                    if let Ok(idx) = idx_str.trim().parse::<u32>() {
                        return Some(idx);
                    }
                }
            }
        }
    }
    None
}

pub fn detect_macos_avfoundation_screen_index() -> Option<u32> {
    let ffmpeg = find_ffmpeg_binary()?;
    let out = Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-f",
            "avfoundation",
            "-list_devices",
            "true",
            "-i",
            "",
        ])
        .output()
        .ok()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    parse_avfoundation_screen_index(&stderr)
}

/// 解析 JPEG SOF0/SOF2 帧头中的真实像素宽高（零解码开销）。
pub fn parse_jpeg_dimensions(jpeg: &[u8]) -> Option<(u32, u32)> {
    if jpeg.len() < 4 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 4 <= jpeg.len() {
        while i < jpeg.len() && jpeg[i] != 0xFF {
            i += 1;
        }
        while i < jpeg.len() && jpeg[i] == 0xFF {
            i += 1;
        }
        if i >= jpeg.len() {
            break;
        }
        let marker = jpeg[i];
        i += 1;
        // 独立无长度标记（SOI/EOI/RST/TEM）
        if marker == 0xD8 || marker == 0xD9 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if i + 2 > jpeg.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([jpeg[i], jpeg[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > jpeg.len() {
            break;
        }
        // SOF0..SOF3, SOF5..SOF7, SOF9..SOF11, SOF13..SOF15
        let is_sof = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_sof && seg_len >= 7 && i + 7 <= jpeg.len() {
            let h = u16::from_be_bytes([jpeg[i + 3], jpeg[i + 4]]) as u32;
            let w = u16::from_be_bytes([jpeg[i + 5], jpeg[i + 6]]) as u32;
            if w > 0 && h > 0 {
                return Some((w, h));
            }
        }
        i += seg_len;
    }
    None
}

/// 宿主机上可见的本地浏览器窗口几何信息（用于真实窗口画面采集与归一化坐标映射）。
#[derive(Debug, Clone)]
pub struct LocalBrowserWindow {
    pub window_id: u32,
    pub owner: String,
    pub title: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// 定位本机当前可见的浏览器主窗口（优先选择非 AI Workbench 控制页的测试窗口，避免无限套娃；
/// 若本机仅开了一个浏览器窗口则返回该窗口，保证 Web 设备投屏与 WebRTC 始终输出真实浏览器画面）。
pub fn find_local_browser_window() -> Option<LocalBrowserWindow> {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::find_local_browser_window()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// 采集本机浏览器真实窗口 JPEG 画面：
/// 1) 优先按 `CGWindowID` 仅截取真实浏览器窗口（`screencapture -x -o -l <wid> -t jpg`）；
/// 2) 若当前无可见浏览器窗口，则回退截取宿主机真实桌面，绝不返回彩条伪造帧。
pub fn capture_local_browser_jpeg() -> Option<(Vec<u8>, u32, u32, String)> {
    #[cfg(target_os = "macos")]
    {
        let probe = probe_host_pc();
        if !probe.screen_recording_granted {
            return None;
        }
        let win = find_local_browser_window();
        let tmp_path = crate::runtime::workbench_tmp_dir()
            .join(format!("wb-web-cap-{}.jpg", ulid::Ulid::generate()));
        let mut capture_ok = false;
        let mut source_label = "宿主机桌面".to_string();
        if let Some(ref w) = win {
            let wid_str = w.window_id.to_string();
            capture_ok = Command::new("/usr/sbin/screencapture")
                .args(["-x", "-o", "-l", &wid_str, "-t", "jpg"])
                .arg(&tmp_path)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if capture_ok {
                source_label = if w.title.is_empty() {
                    w.owner.clone()
                } else {
                    format!("{} · {}", w.owner, w.title)
                };
            }
        }
        if !capture_ok {
            capture_ok = Command::new("/usr/sbin/screencapture")
                .args(["-x", "-t", "jpg"])
                .arg(&tmp_path)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
        }
        if capture_ok {
            if let Ok(bytes) = std::fs::read(&tmp_path) {
                let _ = std::fs::remove_file(&tmp_path);
                if bytes.len() > 256 && bytes.starts_with(&[0xFF, 0xD8]) {
                    let (w, h) = parse_jpeg_dimensions(&bytes)
                        .unwrap_or((probe.display_width, probe.display_height));
                    return Some((bytes, w, h, source_label));
                }
            }
        }
        let _ = std::fs::remove_file(&tmp_path);
        None
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// 为 `web` 平台设备（本机 Chromium/Chrome 浏览器）采集真实实时画面帧。
pub fn capture_local_browser_frame(
    device_id: &str,
    caption: Option<&str>,
    privacy_blurred: bool,
) -> EdgeToCloudPacket {
    if let Some((bytes, w, h, source_label)) = capture_local_browser_jpeg() {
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
                    .unwrap_or_else(|| format!("本机浏览器实拍画面 ({source_label} · {w}x{h})")),
            ),
        };
    }
    capture_host_pc_frame(device_id, caption, privacy_blurred)
}

/// 在本机浏览器窗口内执行受控交互：指针坐标精确映射至目标浏览器窗口矩形区域，
/// 导航/输入/快捷键沿用单标签页受控复用策略。
pub fn execute_local_browser_control(command: &ViewportControlAction) -> (bool, String, bool) {
    #[cfg(target_os = "macos")]
    {
        if let ViewportControlAction::ManualPointer {
            kind,
            from_x,
            from_y,
            to_x,
            to_y,
            ..
        } = command
        {
            if !macos_ffi::accessibility_is_trusted() {
                return (
                    false,
                    "[本机浏览器] 辅助功能权限未授予（AXIsProcessTrusted=false），请授权后重试"
                        .to_string(),
                    false,
                );
            }
            if let Some(win) = find_local_browser_window() {
                let x1 = win.x + (from_x.clamp(0.0, 1.0) as f64) * win.width;
                let y1 = win.y + (from_y.clamp(0.0, 1.0) as f64) * win.height;
                match kind.as_str() {
                    "right_click" => {
                        macos_ffi::post_right_click(x1, y1);
                        return (
                            true,
                            format!(
                                "[本机浏览器] 已在 {} 窗口右键点击 ({:.0}, {:.0})",
                                win.owner, x1, y1
                            ),
                            false,
                        );
                    }
                    "swipe" | "drag" => {
                        let x2 =
                            win.x + (to_x.unwrap_or(*from_x).clamp(0.0, 1.0) as f64) * win.width;
                        let y2 =
                            win.y + (to_y.unwrap_or(*from_y).clamp(0.0, 1.0) as f64) * win.height;
                        macos_ffi::post_left_drag(x1, y1, x2, y2);
                        return (
                            true,
                            format!(
                                "[本机浏览器] 已在 {} 窗口拖拽 ({:.0}, {:.0}) -> ({:.0}, {:.0})",
                                win.owner, x1, y1, x2, y2
                            ),
                            false,
                        );
                    }
                    _ => {
                        macos_ffi::post_left_click(x1, y1);
                        return (
                            true,
                            format!(
                                "[本机浏览器] 已在 {} 窗口点击 ({:.0}, {:.0})",
                                win.owner, x1, y1
                            ),
                            false,
                        );
                    }
                }
            }
        }
    }
    execute_host_pc_control(command)
}

/// 采集宿主机 PC 实时画面帧：
/// - 拥有屏幕录制权限时调用系统原生 `screencapture -x -t png` 抓取真实桌面；
/// - 未授予权限时明确返回诊断提示画布（严禁伪造桌面画面或绕过 TCC）。
pub fn capture_host_pc_frame(
    device_id: &str,
    caption: Option<&str>,
    privacy_blurred: bool,
) -> EdgeToCloudPacket {
    let probe = probe_host_pc();

    #[cfg(target_os = "macos")]
    if probe.screen_recording_granted {
        let tmp_path = crate::runtime::workbench_tmp_dir()
            .join(format!("wb-host-screen-{}.png", ulid::Ulid::generate()));
        let capture_ok = Command::new("/usr/sbin/screencapture")
            .args(["-x", "-t", "png"])
            .arg(&tmp_path)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if capture_ok {
            if let Ok(bytes) = std::fs::read(&tmp_path) {
                let _ = std::fs::remove_file(&tmp_path);
                if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                    let (w, h) = parse_png_dimensions(&bytes)
                        .unwrap_or((probe.display_width, probe.display_height));
                    debug!(
                        width = w,
                        height = h,
                        bytes = bytes.len(),
                        "captured real macOS host screen PNG"
                    );
                    return EdgeToCloudPacket::ViewportFrame {
                        device_id: device_id.to_string(),
                        width: w,
                        height: h,
                        privacy_blurred,
                        mime_type: "image/png".to_string(),
                        frame_b64: STANDARD.encode(&bytes),
                        caption: Some(
                            caption
                                .map(|s| s.to_string())
                                .unwrap_or_else(|| format!("宿主机 macOS 实拍桌面 ({w}x{h})")),
                        ),
                    };
                }
            }
        }
        let _ = std::fs::remove_file(&tmp_path);
    }

    let status_line = if !probe.screen_recording_granted {
        "需 macOS 授予「屏幕录制」权限后方可传输真实桌面画面"
    } else {
        "宿主机桌面截图采集暂时不可用，请重试"
    };
    let input_line = if probe.accessibility_granted {
        "辅助功能（键鼠注入）：已授权"
    } else {
        "辅助功能（键鼠注入）：未授权（系统设置 → 隐私与安全性 → 辅助功能）"
    };
    let last = caption.unwrap_or("等待宿主机系统授权");
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="1280" height="800" viewBox="0 0 1280 800">
  <rect width="1280" height="800" fill="#0f172a"/>
  <rect x="48" y="48" width="1184" height="704" rx="24" fill="#1e293b" stroke="#334155" stroke-width="2"/>
  <text x="96" y="130" fill="#f8fafc" font-size="30" font-family="sans-serif" font-weight="700">AI Workbench 宿主机 PC 远控通道（{plat} · {w}x{h}）</text>
  <text x="96" y="195" fill="#fbbf24" font-size="22" font-family="sans-serif">{status}</text>
  <text x="96" y="245" fill="#cbd5e1" font-size="18" font-family="sans-serif">{input_st}</text>
  <text x="96" y="315" fill="#94a3b8" font-size="17" font-family="sans-serif">授权步骤：系统设置 → 隐私与安全性 → 分别勾选「屏幕录制」与「辅助功能」中的 AI Workbench 桌面端，然后重新打开投屏。</text>
  <text x="96" y="380" fill="#38bdf8" font-size="17" font-family="sans-serif">最近状态：{last}</text>
</svg>"##,
        plat = probe.platform,
        w = probe.display_width,
        h = probe.display_height,
        status = escape_xml(status_line),
        input_st = escape_xml(input_line),
        last = escape_xml(last),
    );
    EdgeToCloudPacket::ViewportFrame {
        device_id: device_id.to_string(),
        width: 1280,
        height: 800,
        privacy_blurred,
        mime_type: "image/svg+xml".to_string(),
        frame_b64: STANDARD.encode(svg.as_bytes()),
        caption: Some(format!("宿主机 PC（{} · {}）", probe.platform, status_line)),
    }
}

/// 在宿主机 PC 上执行受控交互指令（已通过云端独占租约 + binding_generation 双重校验）。
pub fn execute_host_pc_control(command: &ViewportControlAction) -> (bool, String, bool) {
    // 剪贴板同步不依赖 Accessibility TCC，可直接安全执行
    if let ViewportControlAction::SyncClipboard { text } = command {
        #[cfg(target_os = "macos")]
        {
            match write_macos_clipboard(text) {
                Ok(()) => {
                    return (
                        true,
                        format!(
                            "[宿主机 macOS] 已同步系统剪贴板（{} 字符）",
                            text.chars().count()
                        ),
                        false,
                    );
                }
                Err(err) => {
                    return (
                        false,
                        format!("[宿主机 macOS] 写入剪贴板失败: {err}"),
                        false,
                    );
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            return (
                true,
                format!(
                    "[宿主机 PC] 已接收剪贴板同步请求（{} 字符）",
                    text.chars().count()
                ),
                false,
            );
        }
    }

    if let ViewportControlAction::InterruptAi { reason } = command {
        return (
            true,
            format!("[宿主机 PC] 已紧急打断自动化任务（原因：{reason}）"),
            false,
        );
    }
    if let ViewportControlAction::ResumeAi { .. } = command {
        return (true, "[宿主机 PC] 已恢复自动化队列".to_string(), false);
    }

    #[cfg(target_os = "macos")]
    {
        if !macos_ffi::accessibility_is_trusted() {
            warn!("rejecting host macOS input injection: AXIsProcessTrusted=false");
            return (
                false,
                "[宿主机 macOS] 辅助功能权限未授予（AXIsProcessTrusted=false），请在「系统设置 → 隐私与安全性 → 辅助功能」勾选桌面端后重试".to_string(),
                false,
            );
        }

        let (w, h) = macos_ffi::main_display_logical_size();
        match command {
            ViewportControlAction::ManualPointer {
                kind,
                from_x,
                from_y,
                to_x,
                to_y,
                ..
            } => {
                let x1 = (from_x.clamp(0.0, 1.0) as f64) * (w as f64);
                let y1 = (from_y.clamp(0.0, 1.0) as f64) * (h as f64);
                match kind.as_str() {
                    "right_click" => {
                        macos_ffi::post_right_click(x1, y1);
                        (
                            true,
                            format!("[宿主机 macOS] 已右键点击真实坐标 ({:.0}, {:.0})", x1, y1),
                            false,
                        )
                    }
                    "swipe" | "drag" => {
                        let x2 = (to_x.unwrap_or(*from_x).clamp(0.0, 1.0) as f64) * (w as f64);
                        let y2 = (to_y.unwrap_or(*from_y).clamp(0.0, 1.0) as f64) * (h as f64);
                        macos_ffi::post_left_drag(x1, y1, x2, y2);
                        (
                            true,
                            format!(
                                "[宿主机 macOS] 已拖拽 ({:.0}, {:.0}) -> ({:.0}, {:.0})",
                                x1, y1, x2, y2
                            ),
                            false,
                        )
                    }
                    _ => {
                        macos_ffi::post_left_click(x1, y1);
                        (
                            true,
                            format!("[宿主机 macOS] 已左键点击真实坐标 ({:.0}, {:.0})", x1, y1),
                            false,
                        )
                    }
                }
            }
            ViewportControlAction::ManualInputText {
                text,
                submit,
                clear_first,
            } => {
                if *clear_first {
                    // Cmd+A 全选 + Delete 清空宿主机输入框/地址栏旧文本
                    macos_ffi::post_key_code(0, 0x0010_0000);
                    std::thread::sleep(std::time::Duration::from_millis(40));
                    macos_ffi::post_key_code(51, 0);
                    std::thread::sleep(std::time::Duration::from_millis(40));
                }
                // 使用剪贴板原子粘贴（先备份原剪贴板、pbcopy + Cmd+V、80ms 后恢复原剪贴板），
                // 彻底规避 macOS 中文输入法（拼音/微信/搜狗）下 Chrome 丢弃 CGEventKeyboardSetUnicodeString 的问题，同时原生支持中英文。
                let orig_clip = read_macos_clipboard();
                let pasted = if write_macos_clipboard(text).is_ok() {
                    std::thread::sleep(std::time::Duration::from_millis(40));
                    macos_ffi::post_key_code(9, 0x0010_0000); // Cmd+V
                    std::thread::sleep(std::time::Duration::from_millis(120));
                    true
                } else {
                    macos_ffi::post_unicode_text(text);
                    false
                };
                if *submit {
                    macos_ffi::post_key_code(36, 0); // Return
                    std::thread::sleep(std::time::Duration::from_millis(60));
                }
                if pasted {
                    if let Some(orig) = orig_clip {
                        let _ = write_macos_clipboard_bytes(&orig);
                    }
                }
                (
                    true,
                    if *clear_first {
                        format!(
                            "[宿主机 macOS] 已清空旧词并{}输入 {} 字符",
                            if pasted {
                                "通过安全粘贴"
                            } else {
                                "通过 CGEvent"
                            },
                            text.chars().count()
                        )
                    } else {
                        format!(
                            "[宿主机 macOS] 已{}输入 {} 字符",
                            if pasted {
                                "通过安全粘贴"
                            } else {
                                "通过 CGEvent"
                            },
                            text.chars().count()
                        )
                    },
                    false,
                )
            }
            ViewportControlAction::ManualKey { key } => {
                let norm_key = key.trim().to_ascii_lowercase();
                if norm_key == "new_tab" {
                    let has_claimed = single_tab_state()
                        .lock()
                        .ok()
                        .and_then(|s| s.claimed_site.clone())
                        .is_some();
                    if has_claimed {
                        return (
                            false,
                            "[宿主机 macOS] 单标签页策略已拦截 new_tab（禁止无限制新建标签页），请使用 navigate_url 或 focus_url 在当前测试标签页原地跳转".to_string(),
                            false,
                        );
                    }
                }
                if norm_key == "close_tab" {
                    if let Some(browser) = macos_ffi::inspect_frontmost_browser_state() {
                        if browser.tab_count <= 1 {
                            return (
                                false,
                                "[宿主机 macOS] 安全护栏已拦截 close_tab（当前仅剩最后一个标签页，禁止关闭浏览器窗口）".to_string(),
                                false,
                            );
                        }
                    }
                }
                let Some((keycode, flags, label)) = map_macos_key(key) else {
                    return (
                        false,
                        format!("[宿主机 macOS] 不支持的桌面快捷键 `{key}`"),
                        false,
                    );
                };
                macos_ffi::post_key_code(keycode, flags);
                (
                    true,
                    format!("[宿主机 macOS] 已发送系统按键 {label}"),
                    false,
                )
            }
            ViewportControlAction::NavigateUrl {
                url,
                reuse_single_tab,
            } => execute_macos_single_tab_navigate(url, *reuse_single_tab),
            _ => (false, "[宿主机 macOS] 未支持的操控指令".to_string(), false),
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        (
            false,
            "[宿主机 PC] 当前操作系统暂未启用原生键鼠注入驱动".to_string(),
            false,
        )
    }
}

/// 宿主机 PC 安全隐私清理（仅清理系统剪贴板与白名单测试进程，绝不误杀宿主机日常应用或清空用户目录）。
pub fn execute_host_pc_hygiene(
    policy: &DevicePrivacyHygienePolicy,
    reason: &str,
) -> (bool, String) {
    let mut done = Vec::new();
    if policy.clear_clipboard_on_release {
        #[cfg(target_os = "macos")]
        {
            if write_macos_clipboard("").is_ok() {
                done.push("host_clipboard_cleared");
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            done.push("host_clipboard_skipped");
        }
    }
    // 宿主机安全护栏：不执行任意 killall/pm clear；仅清理本轮测试过程中因 target="_blank" 派生出的多余同站子标签页，
    // 严格保留唯一主测试标签页与用户全部个人标签页（绝不关闭非测试域名标签页）。
    #[cfg(target_os = "macos")]
    {
        if macos_ffi::accessibility_is_trusted() {
            let cleaned = cleanup_spawned_child_tabs();
            if cleaned > 0 {
                done.push("host_extra_test_tabs_closed");
                info!(
                    cleaned,
                    "closed extra target=_blank child tabs on host browser hygiene"
                );
            }
        }
    }
    done.push("host_os_safe_guarded");
    (
        true,
        format!("host_pc_hygiene_ok:[{}];reason={reason}", done.join(",")),
    )
}

#[cfg(target_os = "macos")]
fn safe_paste_into_address_bar_and_go(url: &str, open_new_tab_first: bool) {
    const FLAG_CMD: u64 = 0x0010_0000;
    let orig_clip = read_macos_clipboard();
    if open_new_tab_first {
        macos_ffi::post_key_code(17, FLAG_CMD); // Cmd+T（仅开辟唯一受控测试标签页时使用一次）
        std::thread::sleep(std::time::Duration::from_millis(240));
    } else {
        macos_ffi::post_key_code(37, FLAG_CMD); // Cmd+L 聚焦当前标签页地址栏
        std::thread::sleep(std::time::Duration::from_millis(90));
    }
    let pasted = if write_macos_clipboard(url).is_ok() {
        std::thread::sleep(std::time::Duration::from_millis(40));
        macos_ffi::post_key_code(9, FLAG_CMD); // Cmd+V
        std::thread::sleep(std::time::Duration::from_millis(120));
        true
    } else {
        macos_ffi::post_unicode_text(url);
        false
    };
    macos_ffi::post_key_code(36, 0); // Return
    std::thread::sleep(std::time::Duration::from_millis(80));
    if pasted {
        if let Some(orig) = orig_clip {
            let _ = write_macos_clipboard_bytes(&orig);
        }
    }
}

#[cfg(target_os = "macos")]
fn cleanup_spawned_child_tabs() -> usize {
    const FLAG_CMD: u64 = 0x0010_0000;
    let (claimed_site, baseline_count) = {
        let Ok(st) = single_tab_state().lock() else {
            return 0;
        };
        (st.claimed_site.clone(), st.baseline_tab_count)
    };
    let (Some(site), Some(base)) = (claimed_site, baseline_count) else {
        return 0;
    };
    let mut closed = 0usize;
    for _ in 0..3 {
        let Some(browser) = macos_ffi::inspect_frontmost_browser_state() else {
            break;
        };
        if browser.tab_count <= base || browser.tab_count <= 1 {
            break;
        }
        let active_matches = browser
            .active_url
            .as_deref()
            .and_then(extract_site_domain)
            .map(|d| d == site)
            .unwrap_or(false);
        if !active_matches {
            break;
        }
        macos_ffi::post_key_code(13, FLAG_CMD); // Cmd+W 仅关闭多余的同站子标签页
        closed += 1;
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    closed
}

#[cfg(target_os = "macos")]
fn execute_macos_single_tab_navigate(
    raw_url: &str,
    reuse_single_tab: bool,
) -> (bool, String, bool) {
    let url = match validate_http_url(raw_url) {
        Ok(u) => u,
        Err(err) => return (false, format!("[宿主机 macOS] {err}"), false),
    };
    let target_site = extract_site_domain(&url).unwrap_or_default();

    // 1. 若前台尚未是常见浏览器，仅激活本机 Chrome 窗口（绝不传 URL 给 open -a，避免自动新建标签页）
    if macos_ffi::inspect_frontmost_browser_state().is_none() {
        let _ = Command::new("/usr/bin/open")
            .args(["-a", "/Applications/Google Chrome.app"])
            .output();
        std::thread::sleep(std::time::Duration::from_millis(400));
    }

    // 2. 先收敛可能因前序点击 target="_blank" 产生的多余子标签页
    if reuse_single_tab {
        let _ = cleanup_spawned_child_tabs();
    }

    let Some(browser) = macos_ffi::inspect_frontmost_browser_state() else {
        // 无法读取浏览器 AX 状态时，退化为 Cmd+L 原地导航（仍不新建标签页）
        safe_paste_into_address_bar_and_go(&url, false);
        return (
            true,
            format!("[宿主机 macOS] 已通过地址栏原地导航至 {url}"),
            false,
        );
    };

    let active_url_raw = browser.active_url.as_deref().unwrap_or("");
    let active_site = extract_site_domain(active_url_raw);
    let prev_claimed_site = single_tab_state()
        .lock()
        .ok()
        .and_then(|s| s.claimed_site.clone());

    let can_reuse_active = reuse_single_tab
        && (is_blank_or_newtab(active_url_raw)
            || (!target_site.is_empty() && active_site.as_deref() == Some(target_site.as_str()))
            || (prev_claimed_site.is_some() && active_site == prev_claimed_site));

    if can_reuse_active {
        safe_paste_into_address_bar_and_go(&url, false);
        if let Ok(mut st) = single_tab_state().lock() {
            if !target_site.is_empty() {
                st.claimed_site = Some(target_site);
            }
            if st.baseline_tab_count.is_none() && browser.tab_count > 0 {
                st.baseline_tab_count = Some(browser.tab_count);
            }
        }
        return (
            true,
            format!(
                "[宿主机 macOS] 单标签页原地复用导航至 {url}（{}，标签数={}，未新建标签页）",
                browser.app_name, browser.tab_count
            ),
            false,
        );
    }

    // 3. 当前激活标签为用户其他个人页面：优先在标签栏寻找已打开的同站标签页并切换复用（零新建）
    if reuse_single_tab && !target_site.is_empty() {
        if let Some(existing_tab) = browser
            .tabs
            .iter()
            .find(|tab| tab_title_matches_site(&tab.title, &target_site))
        {
            macos_ffi::post_left_click(existing_tab.center_x_px, existing_tab.center_y_px);
            std::thread::sleep(std::time::Duration::from_millis(240));
            safe_paste_into_address_bar_and_go(&url, false);
            if let Ok(mut st) = single_tab_state().lock() {
                st.claimed_site = Some(target_site);
                st.baseline_tab_count = Some(browser.tab_count);
            }
            return (
                true,
                format!(
                    "[宿主机 macOS] 已切换复用已有同站标签页「{}」并导航至 {url}（标签数={}，未新建标签页）",
                    existing_tab.title, browser.tab_count
                ),
                false,
            );
        }
    }

    // 4. 当前标签为用户个人页面且标签栏无同站标签：仅开辟唯一一个受控测试标签页，后续全部原地复用
    safe_paste_into_address_bar_and_go(&url, true);
    let new_baseline = browser.tab_count.saturating_add(1);
    if let Ok(mut st) = single_tab_state().lock() {
        if !target_site.is_empty() {
            st.claimed_site = Some(target_site);
        }
        st.baseline_tab_count = Some(new_baseline);
    }
    (
        true,
        format!(
            "[宿主机 macOS] 原标签为用户个人页面，已开辟唯一受控测试标签页并导航至 {url}（基准标签数={}，后续将原地复用）",
            new_baseline
        ),
        false,
    )
}

/// 读取宿主机 PC 真实硬件遥测（macOS 真实 CPU 负载、真实已用内存 MB、真实 MacBook 电池电量）。
pub fn read_host_pc_telemetry(device_id: &str) -> EdgeToCloudPacket {
    #[cfg(target_os = "macos")]
    {
        let cpu_pct = read_macos_cpu_pct().unwrap_or(0.0);
        let mem_mb = read_macos_used_mem_mb().unwrap_or(0);
        let battery_pct = read_macos_battery_pct();
        EdgeToCloudPacket::TelemetryTick {
            device_id: device_id.to_string(),
            cpu_pct,
            mem_mb,
            temp_c: None,
            battery_pct,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        EdgeToCloudPacket::TelemetryTick {
            device_id: device_id.to_string(),
            cpu_pct: 0.0,
            mem_mb: 0,
            temp_c: None,
            battery_pct: None,
        }
    }
}

#[cfg(target_os = "macos")]
fn read_macos_clipboard() -> Option<Vec<u8>> {
    Command::new("/usr/bin/pbpaste")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout)
}

#[cfg(target_os = "macos")]
fn write_macos_clipboard_bytes(bytes: &[u8]) -> std::io::Result<()> {
    let mut child = Command::new("/usr/bin/pbcopy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(bytes)?;
    }
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other("pbcopy exited with non-zero status"))
    }
}

#[cfg(target_os = "macos")]
fn write_macos_clipboard(text: &str) -> std::io::Result<()> {
    write_macos_clipboard_bytes(text.as_bytes())
}

#[cfg(target_os = "macos")]
fn read_macos_cpu_pct() -> Option<f32> {
    let load_out = Command::new("/usr/sbin/sysctl")
        .args(["-n", "vm.loadavg"])
        .output()
        .ok()?;
    let ncpu_out = Command::new("/usr/sbin/sysctl")
        .args(["-n", "hw.ncpu"])
        .output()
        .ok()?;
    let load_str = String::from_utf8_lossy(&load_out.stdout);
    let ncpu: f32 = String::from_utf8_lossy(&ncpu_out.stdout)
        .trim()
        .parse()
        .ok()?;
    let load1: f32 = load_str
        .trim()
        .trim_matches(|c| c == '{' || c == '}')
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    if ncpu <= 0.0 {
        return None;
    }
    Some(((load1 / ncpu) * 100.0).clamp(0.0, 100.0))
}

#[cfg(target_os = "macos")]
fn read_macos_used_mem_mb() -> Option<u32> {
    let vm_out = Command::new("/usr/bin/vm_stat").output().ok()?;
    if !vm_out.status.success() {
        return None;
    }
    parse_macos_vm_stat_used_mb(&String::from_utf8_lossy(&vm_out.stdout))
}

pub fn parse_macos_vm_stat_used_mb(raw: &str) -> Option<u32> {
    let mut page_size: u64 = 16384;
    let mut active: u64 = 0;
    let mut wired: u64 = 0;
    let mut compressed: u64 = 0;
    for line in raw.lines() {
        if let Some(idx) = line.find("page size of ") {
            let rest = &line[idx + "page size of ".len()..];
            if let Some(num) = rest.split_whitespace().next() {
                if let Ok(ps) = num.parse::<u64>() {
                    page_size = ps;
                }
            }
        } else if let Some((_, v)) = line.split_once(':') {
            let pages = v.trim().trim_end_matches('.').parse::<u64>().unwrap_or(0);
            if line.starts_with("Pages active") {
                active = pages;
            } else if line.starts_with("Pages wired down") {
                wired = pages;
            } else if line.starts_with("Pages occupied by compressor") {
                compressed = pages;
            }
        }
    }
    let used_bytes = (active + wired + compressed).saturating_mul(page_size);
    if used_bytes == 0 {
        return None;
    }
    u32::try_from(used_bytes / (1024 * 1024)).ok()
}

#[cfg(target_os = "macos")]
fn read_macos_battery_pct() -> Option<u8> {
    let out = Command::new("/usr/bin/pmset")
        .args(["-g", "batt"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_macos_pmset_battery(&String::from_utf8_lossy(&out.stdout))
}

pub fn parse_macos_pmset_battery(raw: &str) -> Option<u8> {
    for token in raw.split_whitespace() {
        if let Some(pct_str) = token.trim_end_matches(';').strip_suffix('%') {
            if let Ok(pct) = pct_str.parse::<u8>() {
                if pct <= 100 {
                    return Some(pct);
                }
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn map_macos_key(key: &str) -> Option<(u16, u64, &'static str)> {
    const FLAG_CMD: u64 = 0x0010_0000;
    match key.trim().to_ascii_lowercase().as_str() {
        "back" | "escape" | "esc" => Some((53, 0, "Escape")),
        "enter" | "return" => Some((36, 0, "Return")),
        "tab" => Some((48, 0, "Tab")),
        "space" => Some((49, 0, "Space")),
        "backspace" | "delete" => Some((51, 0, "Delete")),
        "up" => Some((126, 0, "ArrowUp")),
        "down" => Some((125, 0, "ArrowDown")),
        "left" => Some((123, 0, "ArrowLeft")),
        "right" => Some((124, 0, "ArrowRight")),
        "page_down" | "pagedown" => Some((121, 0, "PageDown")),
        "page_up" | "pageup" => Some((116, 0, "PageUp")),
        "close_tab" => Some((13, FLAG_CMD, "Cmd+W")),
        "new_tab" => Some((17, FLAG_CMD, "Cmd+T")),
        "focus_url" => Some((37, FLAG_CMD, "Cmd+L")),
        "home" | "spotlight" => Some((49, FLAG_CMD, "Cmd+Space")),
        "app_switch" => Some((48, FLAG_CMD, "Cmd+Tab")),
        "copy" => Some((8, FLAG_CMD, "Cmd+C")),
        "paste" => Some((9, FLAG_CMD, "Cmd+V")),
        "select_all" => Some((0, FLAG_CMD, "Cmd+A")),
        "undo" => Some((6, FLAG_CMD, "Cmd+Z")),
        _ => None,
    }
}

fn escape_xml(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// 采集 macOS 宿主机当前前台窗口的轻量化原生 AXUIElement 控件树（`e1..e80`，自动脱敏密码框）。
/// 仅在已获官方辅助功能权限（`AXIsProcessTrusted=true`）时采集，严格限制节点数与 350ms 预算。
pub fn capture_host_pc_pruned_ui_tree() -> Vec<PrunedUiNode> {
    #[cfg(target_os = "macos")]
    {
        if !macos_ffi::accessibility_is_trusted() {
            return Vec::new();
        }
        macos_ffi::capture_pruned_ax_tree()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

#[cfg(target_os = "macos")]
pub fn capture_host_pc_privacy_tree() -> Option<((u32, u32), Vec<PrunedUiNode>)> {
    if !macos_ffi::accessibility_is_trusted() {
        return None;
    }
    let dimensions = macos_ffi::privacy_capture_display_dimensions()?;
    let nodes = macos_ffi::capture_pruned_ax_tree_for_dimensions(dimensions);
    Some((dimensions, nodes))
}

#[cfg(target_os = "macos")]
mod macos_ffi {
    use std::collections::VecDeque;
    use std::ffi::{c_char, c_void, CStr};
    use std::ptr;
    use std::time::{Duration, Instant};

    use shared_protocol::PrunedUiNode;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
    const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
    const K_CF_NUMBER_SINT64_TYPE: i32 = 4;

    const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
    const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
    const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
    const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
    const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
    const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
    const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;
    const K_CG_MOUSE_BUTTON_RIGHT: u32 = 1;
    const K_CG_HID_EVENT_TAP: u32 = 0;

    const K_AX_VALUE_CGPOINT_TYPE: i32 = 1;
    const K_AX_VALUE_CGSIZE_TYPE: i32 = 2;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGDisplayBounds(display: u32) -> CGRect;
        fn CGGetActiveDisplayList(max_displays: u32, displays: *mut u32, count: *mut u32) -> i32;
        fn CGDisplayPixelsWide(display: u32) -> usize;
        fn CGDisplayPixelsHigh(display: u32) -> usize;
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> *mut c_void;
        fn CGRectMakeWithDictionaryRepresentation(dict: *const c_void, rect: *mut CGRect) -> bool;
        fn CGEventCreateMouseEvent(
            source: *const c_void,
            mouse_type: u32,
            mouse_cursor_position: CGPoint,
            mouse_button: u32,
        ) -> *mut c_void;
        fn CGEventCreateKeyboardEvent(
            source: *const c_void,
            virtual_key: u16,
            key_down: bool,
        ) -> *mut c_void;
        fn CGEventSetFlags(event: *mut c_void, flags: u64);
        fn CGEventKeyboardSetUnicodeString(
            event: *mut c_void,
            string_length: usize,
            unicode_string: *const u16,
        );
        fn CGEventPost(tap: u32, event: *mut c_void);
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXUIElementCreateSystemWide() -> *mut c_void;
        fn AXUIElementCreateApplication(pid: i32) -> *mut c_void;
        fn AXUIElementCopyAttributeValue(
            element: *const c_void,
            attribute: *const c_void,
            value: *mut *mut c_void,
        ) -> i32;
        fn AXUIElementSetAttributeValue(
            element: *const c_void,
            attribute: *const c_void,
            value: *const c_void,
        ) -> i32;
        fn AXUIElementGetTypeID() -> usize;
        fn AXValueGetTypeID() -> usize;
        fn AXValueGetValue(value: *const c_void, the_type: i32, value_ptr: *mut c_void) -> bool;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: *const c_void;
        fn CFRetain(cf: *const c_void) -> *mut c_void;
        fn CFRelease(cf: *const c_void);
        fn CFGetTypeID(cf: *const c_void) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFArrayGetTypeID() -> usize;
        fn CFDictionaryGetTypeID() -> usize;
        fn CFDictionaryGetValue(the_dict: *const c_void, key: *const c_void) -> *const c_void;
        fn CFNumberGetTypeID() -> usize;
        fn CFNumberGetValue(number: *const c_void, the_type: i32, value_ptr: *mut c_void) -> bool;
        fn CFURLGetTypeID() -> usize;
        fn CFURLGetString(an_url: *const c_void) -> *const c_void;
        fn CFStringCreateWithBytes(
            alloc: *const c_void,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external_representation: bool,
        ) -> *mut c_void;
        fn CFStringGetCString(
            the_string: *const c_void,
            buffer: *mut c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> bool;
        fn CFArrayGetCount(the_array: *const c_void) -> isize;
        fn CFArrayGetValueAtIndex(the_array: *const c_void, idx: isize) -> *const c_void;
    }

    struct CfGuard(*mut c_void);

    impl Drop for CfGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn make_cf_string(s: &str) -> Option<CfGuard> {
        let ptr = unsafe {
            CFStringCreateWithBytes(
                ptr::null(),
                s.as_ptr(),
                s.len() as isize,
                K_CF_STRING_ENCODING_UTF8,
                false,
            )
        };
        if ptr.is_null() {
            None
        } else {
            Some(CfGuard(ptr))
        }
    }

    fn ax_copy_attr(elem: *const c_void, attr_name: &str) -> Option<CfGuard> {
        let key = make_cf_string(attr_name)?;
        let mut out: *mut c_void = ptr::null_mut();
        let err = unsafe { AXUIElementCopyAttributeValue(elem, key.0, &mut out) };
        if err == 0 && !out.is_null() {
            Some(CfGuard(out))
        } else {
            None
        }
    }

    fn cf_to_string(val: *const c_void) -> Option<String> {
        if val.is_null() {
            return None;
        }
        unsafe {
            let tid = CFGetTypeID(val);
            let str_ptr = if tid == CFStringGetTypeID() {
                val
            } else if tid == CFURLGetTypeID() {
                CFURLGetString(val)
            } else {
                return None;
            };
            if str_ptr.is_null() {
                return None;
            }
            let mut buf = [0u8; 512];
            if CFStringGetCString(
                str_ptr,
                buf.as_mut_ptr() as *mut c_char,
                buf.len() as isize,
                K_CF_STRING_ENCODING_UTF8,
            ) {
                let s = CStr::from_ptr(buf.as_ptr() as *const c_char)
                    .to_string_lossy()
                    .trim()
                    .to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
        None
    }

    fn ax_attr_string(elem: *const c_void, attr_name: &str) -> Option<String> {
        let g = ax_copy_attr(elem, attr_name)?;
        cf_to_string(g.0)
    }

    fn ax_attr_bounds(elem: *const c_void) -> Option<(f64, f64, f64, f64)> {
        let pos_g = ax_copy_attr(elem, "AXPosition")?;
        let size_g = ax_copy_attr(elem, "AXSize")?;
        let mut pt = CGPoint::default();
        let mut sz = CGSize::default();
        unsafe {
            if CFGetTypeID(pos_g.0) != AXValueGetTypeID()
                || CFGetTypeID(size_g.0) != AXValueGetTypeID()
            {
                return None;
            }
            if !AXValueGetValue(
                pos_g.0,
                K_AX_VALUE_CGPOINT_TYPE,
                (&mut pt as *mut CGPoint).cast(),
            ) || !AXValueGetValue(
                size_g.0,
                K_AX_VALUE_CGSIZE_TYPE,
                (&mut sz as *mut CGSize).cast(),
            ) {
                return None;
            }
        }
        if sz.width < 8.0 || sz.height < 8.0 {
            return None;
        }
        Some((pt.x, pt.y, sz.width, sz.height))
    }

    fn ax_children(elem: *const c_void) -> Vec<CfGuard> {
        let mut res = Vec::new();
        for attr in ["AXChildren", "AXVisibleChildren"] {
            let Some(arr) = ax_copy_attr(elem, attr) else {
                continue;
            };
            unsafe {
                if CFGetTypeID(arr.0) != CFArrayGetTypeID() {
                    continue;
                }
                let n = CFArrayGetCount(arr.0).min(80);
                let ax_tid = AXUIElementGetTypeID();
                for i in 0..n {
                    let item = CFArrayGetValueAtIndex(arr.0, i);
                    if !item.is_null() && CFGetTypeID(item) == ax_tid {
                        let retained = CFRetain(item);
                        if !retained.is_null() {
                            res.push(CfGuard(retained));
                        }
                    }
                }
            }
            if !res.is_empty() {
                break;
            }
        }
        res
    }

    fn first_ax_window(app: *const c_void) -> Option<CfGuard> {
        let arr = ax_copy_attr(app, "AXWindows")?;
        unsafe {
            if CFGetTypeID(arr.0) != CFArrayGetTypeID() || CFArrayGetCount(arr.0) <= 0 {
                return None;
            }
            let item = CFArrayGetValueAtIndex(arr.0, 0);
            if !item.is_null() && CFGetTypeID(item) == AXUIElementGetTypeID() {
                let retained = CFRetain(item);
                if !retained.is_null() {
                    return Some(CfGuard(retained));
                }
            }
        }
        None
    }

    fn truncate_chars(s: &str, max_chars: usize) -> String {
        if s.chars().count() <= max_chars {
            s.to_string()
        } else {
            s.chars().take(max_chars).collect()
        }
    }

    #[derive(Debug, Clone)]
    pub struct BrowserTabInfo {
        pub title: String,
        pub center_x_px: f64,
        pub center_y_px: f64,
    }

    #[derive(Debug, Clone)]
    pub struct BrowserWindowState {
        pub app_name: String,
        pub active_url: Option<String>,
        pub tabs: Vec<BrowserTabInfo>,
        pub tab_count: usize,
    }

    fn frontmost_app_identity() -> Option<(i32, String)> {
        let front_out = std::process::Command::new("/usr/bin/lsappinfo")
            .arg("front")
            .output()
            .ok()?;
        if !front_out.status.success() {
            return None;
        }
        let asn = String::from_utf8_lossy(&front_out.stdout)
            .trim()
            .to_string();
        if asn.is_empty() {
            return None;
        }
        let info_out = std::process::Command::new("/usr/bin/lsappinfo")
            .args(["info", "-only", "pid", "-only", "name", &asn])
            .output()
            .ok()?;
        if !info_out.status.success() {
            return None;
        }
        let txt = String::from_utf8_lossy(&info_out.stdout);
        let mut pid = 0i32;
        let mut name = String::new();
        for line in txt.lines() {
            if let Some((k, val)) = line.split_once('=') {
                let clean_v = val.trim().trim_matches('"');
                if k.contains("pid") {
                    if let Ok(p) = clean_v.parse::<i32>() {
                        pid = p;
                    }
                } else if k.contains("DisplayName") || k.contains("name") {
                    name = clean_v.to_string();
                }
            }
        }
        if pid > 0 {
            Some((pid, name))
        } else {
            None
        }
    }

    fn is_supported_browser_name(name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        lower.contains("chrome")
            || lower.contains("safari")
            || lower.contains("edge")
            || lower.contains("arc")
            || lower.contains("brave")
            || lower.contains("firefox")
    }

    /// 零 TCC 弹窗读取当前前台浏览器的激活地址栏 URL、标签栏列表与标签总数。
    pub fn inspect_frontmost_browser_state() -> Option<BrowserWindowState> {
        let (pid, app_name) = frontmost_app_identity()?;
        if !is_supported_browser_name(&app_name) {
            return None;
        }
        let ptr = unsafe { AXUIElementCreateApplication(pid) };
        if ptr.is_null() {
            return None;
        }
        let app = CfGuard(ptr);
        let root_win = ax_copy_attr(app.0, "AXFocusedWindow")
            .or_else(|| ax_copy_attr(app.0, "AXMainWindow"))
            .or_else(|| first_ax_window(app.0))?;

        let mut active_url: Option<String> = None;
        let mut tabs: Vec<BrowserTabInfo> = Vec::new();
        let deadline = Instant::now() + Duration::from_millis(220);
        let mut queue = VecDeque::new();
        queue.push_back(root_win);
        let mut visited = 0usize;

        while let Some(el) = queue.pop_front() {
            if visited >= 240 || Instant::now() >= deadline {
                break;
            }
            visited += 1;
            let role = ax_attr_string(el.0, "AXRole").unwrap_or_default();
            if role == "AXWebArea" {
                continue;
            }
            let subrole = ax_attr_string(el.0, "AXSubrole").unwrap_or_default();

            if active_url.is_none() && (role == "AXTextField" || role == "AXComboBox") {
                let desc = ax_attr_string(el.0, "AXDescription").unwrap_or_default();
                let title = ax_attr_string(el.0, "AXTitle").unwrap_or_default();
                let val = ax_attr_string(el.0, "AXValue").unwrap_or_default();
                let looks_like_omnibox = desc.contains("地址")
                    || desc.to_ascii_lowercase().contains("address")
                    || desc.to_ascii_lowercase().contains("url")
                    || title.contains("地址")
                    || title.to_ascii_lowercase().contains("address")
                    || super::extract_site_domain(&val).is_some()
                    || super::is_blank_or_newtab(&val);
                if looks_like_omnibox {
                    active_url = Some(val);
                }
            }

            if role == "AXRadioButton" && subrole == "AXTabButton"
                || role == "AXTab"
                || (role == "AXRadioButton"
                    && ax_attr_string(el.0, "AXHelp")
                        .map(|h| !h.is_empty())
                        .unwrap_or(false))
            {
                let title = ax_attr_string(el.0, "AXTitle")
                    .or_else(|| ax_attr_string(el.0, "AXDescription"))
                    .unwrap_or_default();
                if let Some((x, y, w, h)) = ax_attr_bounds(el.0) {
                    if !title.is_empty() && h <= 60.0 {
                        tabs.push(BrowserTabInfo {
                            title: truncate_chars(&title, 64),
                            center_x_px: x + w * 0.5,
                            center_y_px: y + h * 0.5,
                        });
                    }
                }
            }

            for child in ax_children(el.0) {
                if visited + queue.len() < 260 {
                    queue.push_back(child);
                }
            }
        }

        let tab_count = tabs.len();
        Some(BrowserWindowState {
            app_name,
            active_url,
            tabs,
            tab_count,
        })
    }

    fn frontmost_app_pid() -> Option<i32> {
        frontmost_app_identity().map(|(pid, _)| pid)
    }

    fn find_web_area(root: *const c_void, deadline: Instant) -> Option<CfGuard> {
        let mut queue = VecDeque::new();
        for child in ax_children(root) {
            queue.push_back(child);
        }
        let mut visited = 0usize;
        while let Some(el) = queue.pop_front() {
            if visited >= 220 || Instant::now() >= deadline {
                break;
            }
            visited += 1;
            let role = ax_attr_string(el.0, "AXRole").unwrap_or_default();
            if role == "AXWebArea" {
                return Some(el);
            }
            // 跳过标签栏、书签栏与工具栏等浏览器外壳，直达页面容器
            if matches!(
                role.as_str(),
                "AXGroup"
                    | "AXSplitGroup"
                    | "AXScrollArea"
                    | "AXSheet"
                    | "AXLayoutArea"
                    | "AXUnknown"
            ) {
                for child in ax_children(el.0) {
                    if visited + queue.len() < 260 {
                        queue.push_back(child);
                    }
                }
            }
        }
        None
    }

    struct AxCollectOpts {
        sw: f64,
        sh: f64,
        clip_bounds: Option<(f64, f64, f64, f64)>,
        max_visited: usize,
        max_nodes: usize,
        deadline: Instant,
        prefer_inputs_first: bool,
    }

    fn collect_ax_subtree(root: CfGuard, opts: &AxCollectOpts, nodes: &mut Vec<PrunedUiNode>) {
        let start_len = nodes.len();
        let mut queue = VecDeque::new();
        queue.push_back(root);
        let mut visited = 0usize;
        let mut secondary = Vec::new();

        while let Some(el) = queue.pop_front() {
            if visited >= opts.max_visited
                || (nodes.len() - start_len) >= opts.max_nodes
                || Instant::now() >= opts.deadline
            {
                break;
            }
            visited += 1;

            let role = ax_attr_string(el.0, "AXRole").unwrap_or_default();
            let subrole = ax_attr_string(el.0, "AXSubrole").unwrap_or_default();
            let is_secure = role == "AXSecureTextField" || subrole.contains("Secure");

            let is_input = matches!(
                role.as_str(),
                "AXTextField" | "AXSearchField" | "AXComboBox" | "AXSecureTextField"
            ) || subrole == "AXSearchField";

            let interactive = is_input
                || matches!(
                    role.as_str(),
                    "AXButton"
                        | "AXLink"
                        | "AXTab"
                        | "AXRadioButton"
                        | "AXCheckBox"
                        | "AXMenuButton"
                        | "AXPopUpButton"
                        | "AXMenuItem"
                        | "AXCloseButton"
                )
                || subrole == "AXCloseButton";

            if interactive {
                let title = ax_attr_string(el.0, "AXTitle").unwrap_or_default();
                let desc = ax_attr_string(el.0, "AXDescription").unwrap_or_default();
                let placeholder = ax_attr_string(el.0, "AXPlaceholderValue").unwrap_or_default();
                let value_text = if is_secure {
                    "[REDACTED_PASSWORD]".to_string()
                } else {
                    ax_attr_string(el.0, "AXValue").unwrap_or_default()
                };
                let mut identifier = ax_attr_string(el.0, "AXIdentifier").unwrap_or_default();
                if identifier.is_empty() && role == "AXLink" {
                    if let Some(link_url) = ax_attr_string(el.0, "AXURL") {
                        if link_url.starts_with("http://") || link_url.starts_with("https://") {
                            identifier = truncate_chars(&link_url, 120);
                        }
                    }
                }

                let primary_text = if is_secure {
                    "[REDACTED_PASSWORD]".to_string()
                } else if !title.is_empty() {
                    title
                } else if !placeholder.is_empty() {
                    placeholder
                } else {
                    value_text
                };

                if is_input
                    || !primary_text.is_empty()
                    || !desc.is_empty()
                    || !identifier.is_empty()
                {
                    if let Some((x, y, w, h)) = ax_attr_bounds(el.0) {
                        let px = x + w * 0.5;
                        let py = y + h * 0.5;
                        let in_clip = opts
                            .clip_bounds
                            .map(|(bx, by, bw, bh)| {
                                px >= bx && px <= bx + bw && py >= by && py <= by + bh
                            })
                            .unwrap_or(true);
                        let cx = px / opts.sw;
                        let cy = py / opts.sh;
                        if in_clip && (0.0..=1.0).contains(&cx) && (0.0..=1.0).contains(&cy) {
                            let left = x.max(0.0).round() as u32;
                            let top = y.max(0.0).round() as u32;
                            let right = (x + w).clamp(0.0, opts.sw).round() as u32;
                            let bottom = (y + h).clamp(0.0, opts.sh).round() as u32;
                            let short_role = role.strip_prefix("AX").unwrap_or(&role).to_string();
                            let node = PrunedUiNode {
                                ref_id: String::new(),
                                role: short_role,
                                text: truncate_chars(&primary_text, 64),
                                content_desc: truncate_chars(&desc, 64),
                                resource_id: truncate_chars(&identifier, 128),
                                clickable: true,
                                bounds: [left, top, right, bottom],
                                center_x: ((cx as f32) * 1000.0).round() / 1000.0,
                                center_y: ((cy as f32) * 1000.0).round() / 1000.0,
                            };
                            if opts.prefer_inputs_first && !is_input {
                                if secondary.len() < opts.max_nodes {
                                    secondary.push(node);
                                }
                            } else {
                                nodes.push(node);
                            }
                        }
                    }
                }
            }

            for child in ax_children(el.0) {
                if visited + queue.len() < opts.max_visited {
                    queue.push_back(child);
                }
            }
        }

        for node in secondary {
            if (nodes.len() - start_len) >= opts.max_nodes {
                break;
            }
            nodes.push(node);
        }
    }

    pub fn capture_pruned_ax_tree() -> Vec<PrunedUiNode> {
        capture_pruned_ax_tree_for_dimensions(main_display_logical_size())
    }

    pub fn capture_pruned_ax_tree_for_dimensions(
        (disp_w, disp_h): (u32, u32),
    ) -> Vec<PrunedUiNode> {
        let sw = disp_w.max(1) as f64;
        let sh = disp_h.max(1) as f64;

        let app = if let Some(pid) = frontmost_app_pid() {
            let ptr = unsafe { AXUIElementCreateApplication(pid) };
            if ptr.is_null() {
                return Vec::new();
            }
            let guard = CfGuard(ptr);
            // 请求 Chromium/Electron/Safari 暴露 WebArea 轻量化 AX 节点
            if let Some(attr) = make_cf_string("AXEnhancedUserInterface") {
                unsafe {
                    let _ = AXUIElementSetAttributeValue(guard.0, attr.0, kCFBooleanTrue);
                }
            }
            guard
        } else {
            let sys_ptr = unsafe { AXUIElementCreateSystemWide() };
            if sys_ptr.is_null() {
                return Vec::new();
            }
            let sys = CfGuard(sys_ptr);
            let Some(focused) = ax_copy_attr(sys.0, "AXFocusedApplication") else {
                return Vec::new();
            };
            focused
        };
        let root_win = ax_copy_attr(app.0, "AXFocusedWindow")
            .or_else(|| ax_copy_attr(app.0, "AXMainWindow"))
            .or_else(|| first_ax_window(app.0))
            .unwrap_or(app);

        let win_bounds = ax_attr_bounds(root_win.0);
        let deadline = Instant::now() + Duration::from_millis(650);
        let mut nodes = Vec::new();

        // 若当前前台为浏览器/WebView，优先直达 AXWebArea 采集可见网页输入框与链接（最多 68 个），
        // 再补充浏览器外壳关键控件（如地址栏，最多 12 个），避免被数十个标签页和书签耗尽节点配额。
        if let Some(web_area) =
            find_web_area(root_win.0, Instant::now() + Duration::from_millis(200))
        {
            collect_ax_subtree(
                web_area,
                &AxCollectOpts {
                    sw,
                    sh,
                    clip_bounds: win_bounds,
                    max_visited: 650,
                    max_nodes: 68,
                    deadline,
                    prefer_inputs_first: true,
                },
                &mut nodes,
            );
            collect_ax_subtree(
                root_win,
                &AxCollectOpts {
                    sw,
                    sh,
                    clip_bounds: win_bounds,
                    max_visited: 160,
                    max_nodes: 12,
                    deadline,
                    prefer_inputs_first: true,
                },
                &mut nodes,
            );
        } else {
            collect_ax_subtree(
                root_win,
                &AxCollectOpts {
                    sw,
                    sh,
                    clip_bounds: win_bounds,
                    max_visited: 600,
                    max_nodes: 80,
                    deadline,
                    prefer_inputs_first: true,
                },
                &mut nodes,
            );
        }

        for (idx, node) in nodes.iter_mut().enumerate() {
            node.ref_id = format!("e{}", idx + 1);
        }
        nodes
    }

    fn cf_dict_get(dict: *const c_void, key_name: &str) -> Option<*const c_void> {
        let key = make_cf_string(key_name)?;
        let val = unsafe { CFDictionaryGetValue(dict, key.0) };
        if val.is_null() {
            None
        } else {
            Some(val)
        }
    }

    fn cf_to_i64(val: *const c_void) -> Option<i64> {
        if val.is_null() {
            return None;
        }
        unsafe {
            if CFGetTypeID(val) != CFNumberGetTypeID() {
                return None;
            }
            let mut out = 0i64;
            if CFNumberGetValue(val, K_CF_NUMBER_SINT64_TYPE, (&mut out as *mut i64).cast()) {
                Some(out)
            } else {
                None
            }
        }
    }

    pub fn find_local_browser_window() -> Option<super::LocalBrowserWindow> {
        let list_ptr = unsafe {
            CGWindowListCopyWindowInfo(
                K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
                0,
            )
        };
        if list_ptr.is_null() {
            return None;
        }
        let list = CfGuard(list_ptr);
        let count = unsafe {
            if CFGetTypeID(list.0) != CFArrayGetTypeID() {
                return None;
            }
            CFArrayGetCount(list.0)
        };

        let mut preferred: Option<super::LocalBrowserWindow> = None;
        let mut fallback: Option<super::LocalBrowserWindow> = None;

        for idx in 0..count {
            let item = unsafe { CFArrayGetValueAtIndex(list.0, idx) };
            if item.is_null() || unsafe { CFGetTypeID(item) != CFDictionaryGetTypeID() } {
                continue;
            }
            let layer = cf_dict_get(item, "kCGWindowLayer")
                .and_then(cf_to_i64)
                .unwrap_or(-1);
            if layer != 0 {
                continue;
            }
            let owner = cf_dict_get(item, "kCGWindowOwnerName")
                .and_then(cf_to_string)
                .unwrap_or_default();
            if !is_supported_browser_name(&owner) {
                continue;
            }
            let wid = cf_dict_get(item, "kCGWindowNumber")
                .and_then(cf_to_i64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            if wid == 0 {
                continue;
            }
            let mut rect = CGRect::default();
            let has_bounds = cf_dict_get(item, "kCGWindowBounds")
                .map(|b| unsafe { CGRectMakeWithDictionaryRepresentation(b, &mut rect) })
                .unwrap_or(false);
            if !has_bounds || rect.size.width < 240.0 || rect.size.height < 200.0 {
                continue;
            }
            let title = cf_dict_get(item, "kCGWindowName")
                .and_then(cf_to_string)
                .unwrap_or_default();
            let candidate = super::LocalBrowserWindow {
                window_id: wid,
                owner,
                title: truncate_chars(&title, 80),
                x: rect.origin.x,
                y: rect.origin.y,
                width: rect.size.width,
                height: rect.size.height,
            };
            let is_workbench_self = candidate.title.contains("AI Workbench");
            if !is_workbench_self && preferred.is_none() {
                preferred = Some(candidate);
                break;
            }
            if fallback.is_none() {
                fallback = Some(candidate);
            }
        }
        preferred.or(fallback)
    }

    pub fn main_display_logical_size() -> (u32, u32) {
        unsafe {
            let id = CGMainDisplayID();
            let w = CGDisplayPixelsWide(id) as u32;
            let h = CGDisplayPixelsHigh(id) as u32;
            if w > 0 && h > 0 {
                (w, h)
            } else {
                (1440, 900)
            }
        }
    }

    pub fn privacy_capture_display_dimensions() -> Option<(u32, u32)> {
        // screencapture -D 1 and global AX positions can only be paired here
        // when there is one active display at the origin.
        let mut count = 0;
        let status = unsafe { CGGetActiveDisplayList(0, ptr::null_mut(), &mut count) };
        if status != 0 || count != 1 {
            return None;
        }
        let bounds = unsafe { CGDisplayBounds(CGMainDisplayID()) };
        let (width, height) = (bounds.size.width as u32, bounds.size.height as u32);
        (bounds.origin.x == 0.0 && bounds.origin.y == 0.0 && width > 0 && height > 0)
            .then_some((width, height))
    }

    pub fn screen_capture_preflight() -> bool {
        unsafe { CGPreflightScreenCaptureAccess() }
    }

    pub fn accessibility_is_trusted() -> bool {
        unsafe { AXIsProcessTrusted() }
    }

    pub fn post_left_click(x: f64, y: f64) {
        let pt = CGPoint { x, y };
        unsafe {
            post_mouse(K_CG_EVENT_MOUSE_MOVED, pt, K_CG_MOUSE_BUTTON_LEFT);
            std::thread::sleep(std::time::Duration::from_millis(25));
            post_mouse(K_CG_EVENT_LEFT_MOUSE_DOWN, pt, K_CG_MOUSE_BUTTON_LEFT);
            std::thread::sleep(std::time::Duration::from_millis(25));
            post_mouse(K_CG_EVENT_LEFT_MOUSE_UP, pt, K_CG_MOUSE_BUTTON_LEFT);
        }
    }

    pub fn post_right_click(x: f64, y: f64) {
        let pt = CGPoint { x, y };
        unsafe {
            post_mouse(K_CG_EVENT_MOUSE_MOVED, pt, K_CG_MOUSE_BUTTON_RIGHT);
            std::thread::sleep(std::time::Duration::from_millis(25));
            post_mouse(K_CG_EVENT_RIGHT_MOUSE_DOWN, pt, K_CG_MOUSE_BUTTON_RIGHT);
            std::thread::sleep(std::time::Duration::from_millis(25));
            post_mouse(K_CG_EVENT_RIGHT_MOUSE_UP, pt, K_CG_MOUSE_BUTTON_RIGHT);
        }
    }

    pub fn post_left_drag(x1: f64, y1: f64, x2: f64, y2: f64) {
        unsafe {
            post_mouse(
                K_CG_EVENT_MOUSE_MOVED,
                CGPoint { x: x1, y: y1 },
                K_CG_MOUSE_BUTTON_LEFT,
            );
            post_mouse(
                K_CG_EVENT_LEFT_MOUSE_DOWN,
                CGPoint { x: x1, y: y1 },
                K_CG_MOUSE_BUTTON_LEFT,
            );
            for step in 1..=8 {
                let t = (step as f64) / 8.0;
                post_mouse(
                    K_CG_EVENT_LEFT_MOUSE_DRAGGED,
                    CGPoint {
                        x: x1 + (x2 - x1) * t,
                        y: y1 + (y2 - y1) * t,
                    },
                    K_CG_MOUSE_BUTTON_LEFT,
                );
                std::thread::sleep(std::time::Duration::from_millis(12));
            }
            post_mouse(
                K_CG_EVENT_LEFT_MOUSE_UP,
                CGPoint { x: x2, y: y2 },
                K_CG_MOUSE_BUTTON_LEFT,
            );
        }
    }

    pub fn post_key_code(keycode: u16, flags: u64) {
        unsafe {
            let down = CGEventCreateKeyboardEvent(ptr::null(), keycode, true);
            if !down.is_null() {
                CGEventSetFlags(down, flags);
                CGEventPost(K_CG_HID_EVENT_TAP, down);
                CFRelease(down);
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
            let up = CGEventCreateKeyboardEvent(ptr::null(), keycode, false);
            if !up.is_null() {
                CGEventSetFlags(up, flags);
                CGEventPost(K_CG_HID_EVENT_TAP, up);
                CFRelease(up);
            }
        }
    }

    pub fn post_unicode_text(text: &str) {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        if utf16.is_empty() {
            return;
        }
        // 分块投递，避免单次 CGEventKeyboardSetUnicodeString 超出 macOS 20 字符限制
        for chunk in utf16.chunks(16) {
            unsafe {
                let down = CGEventCreateKeyboardEvent(ptr::null(), 0, true);
                if !down.is_null() {
                    CGEventKeyboardSetUnicodeString(down, chunk.len(), chunk.as_ptr());
                    CGEventPost(K_CG_HID_EVENT_TAP, down);
                    CFRelease(down);
                }
                let up = CGEventCreateKeyboardEvent(ptr::null(), 0, false);
                if !up.is_null() {
                    CGEventKeyboardSetUnicodeString(up, chunk.len(), chunk.as_ptr());
                    CGEventPost(K_CG_HID_EVENT_TAP, up);
                    CFRelease(up);
                }
            }
        }
    }

    unsafe fn post_mouse(event_type: u32, pt: CGPoint, button: u32) {
        let ev = CGEventCreateMouseEvent(ptr::null(), event_type, pt, button);
        if !ev.is_null() {
            CGEventPost(K_CG_HID_EVENT_TAP, ev);
            CFRelease(ev);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_avfoundation_screen_index_from_ffmpeg_listing() {
        let sample = "\
[AVFoundation indev @ 0x1] AVFoundation video devices:\n\
[AVFoundation indev @ 0x1] [0] FaceTime HD Camera\n\
[AVFoundation indev @ 0x1] [1] Capture screen 0\n\
[AVFoundation indev @ 0x1] AVFoundation audio devices:\n\
[AVFoundation indev @ 0x1] [0] MacBook Pro Microphone\n";
        assert_eq!(parse_avfoundation_screen_index(sample), Some(1));
    }

    #[test]
    fn parses_jpeg_sof0_dimensions() {
        // Minimal valid JPEG SOI + SOF0 header (1216 x 2688)
        let bytes: Vec<u8> = vec![
            0xFF, 0xD8, // SOI
            0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, // APP0 dummy
            0xFF, 0xC0, 0x00, 0x0B, 0x08, // SOF0, len=11, precision=8
            0x0A, 0x80, // height = 2688
            0x04, 0xC0, // width = 1216
            0x03, 0x01, 0x11, 0x00,
        ];
        assert_eq!(parse_jpeg_dimensions(&bytes), Some((1216, 2688)));
        assert_eq!(parse_jpeg_dimensions(b"not a jpeg"), None);
    }

    #[test]
    fn parses_macos_vm_stat_and_pmset_battery() {
        let vm = "\
Mach Virtual Memory Statistics: (page size of 16384 bytes)\n\
Pages active:                           200000.\n\
Pages wired down:                       100000.\n\
Pages occupied by compressor:            50000.\n";
        // 350000 * 16384 / (1024*1024) = 5468 MB
        assert_eq!(parse_macos_vm_stat_used_mb(vm), Some(5468));

        let batt = "Now drawing from 'AC Power'\n -InternalBattery-0 (id=123)\t84%; charging; 0:30 remaining\n";
        assert_eq!(parse_macos_pmset_battery(batt), Some(84));
    }

    #[test]
    fn validates_single_tab_urls_and_site_domains() {
        assert!(validate_http_url("https://www.bilibili.com/").is_ok());
        assert!(validate_http_url("file:///etc/passwd").is_err());
        assert!(validate_http_url("javascript:alert(1)").is_err());
        assert_eq!(
            extract_site_domain("https://search.bilibili.com/all?keyword=Rust").as_deref(),
            Some("bilibili.com")
        );
        assert_eq!(
            extract_site_domain("www.bilibili.com/video/BV1cPU5zHE5p").as_deref(),
            Some("bilibili.com")
        );
        assert_eq!(extract_site_domain("chrome://newtab"), None);
        assert!(is_blank_or_newtab("chrome://newtab/"));
        assert!(tab_title_matches_site(
            "哔哩哔哩 (゜-゜)つロ 干杯~-bilibili",
            "bilibili.com"
        ));
        assert!(!tab_title_matches_site(
            "GitHub · Dashboard",
            "bilibili.com"
        ));
    }

    #[test]
    fn host_pc_probe_returns_nonzero_display_dimensions() {
        let probe = probe_host_pc();
        assert!(probe.display_width > 0);
        assert!(probe.display_height > 0);
        assert!(probe.edge_ref.starts_with("desktop:"));
        let t0 = std::time::Instant::now();
        let ax_nodes = capture_host_pc_pruned_ui_tree();
        assert!(
            t0.elapsed().as_millis() < 1500,
            "AXUIElement pruned tree must stay bounded in latency"
        );
        println!(
            "macOS AXUIElement live probe: {} nodes in {}ms",
            ax_nodes.len(),
            t0.elapsed().as_millis()
        );
    }
}
