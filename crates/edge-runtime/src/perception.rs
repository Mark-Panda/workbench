use std::collections::HashMap;
use std::io::Cursor;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::GenericImageView;
use shared_protocol::{EdgeToCloudPacket, PrunedUiNode};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::Command as TokioCommand;
use tokio::sync::{mpsc, watch, Mutex};
use tracing::{debug, info, warn};

use crate::discovery::{
    find_adb_binary, find_ffmpeg_binary, find_hdc_binary, find_scrcpy_server_jar,
};
#[cfg(target_os = "macos")]
use crate::host_pc_driver::capture_host_pc_privacy_tree;
use crate::host_pc_driver::{
    capture_host_pc_pruned_ui_tree, capture_local_browser_jpeg, probe_host_pc,
};
use crate::mobile_driver::{
    adb_serial_lock, capture_hdc_jpeg, try_recover_adb_connection, PhysicalTarget,
};
use crate::privacy_gate::{redact_capture_pixels, scrub_ui_tree, visual_privacy_enabled};

const MAX_PRUNED_UI_NODES: usize = 120;

/// 计算 8x8 感知差异哈希（64-bit dHash，04 专册 §3.3：边缘本地毫秒级静止帧过滤）。
pub fn compute_dhash_from_image(img: &image::DynamicImage) -> u64 {
    let gray = img.resize_exact(9, 8, FilterType::Triangle).to_luma8();
    let mut hash: u64 = 0;
    for y in 0..8u32 {
        for x in 0..8u32 {
            let left = gray.get_pixel(x, y)[0];
            let right = gray.get_pixel(x + 1, y)[0];
            if left > right {
                hash |= 1u64 << (y * 8 + x);
            }
        }
    }
    hash
}

pub fn hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// 将任意 PNG/JPEG 帧等比缩放至 `<= max_width` 并压缩为 JPEG，同时计算 64-bit dHash。
pub fn transcode_for_vlm_and_dhash(
    raw_bytes: &[u8],
    max_width: u32,
) -> Option<(Vec<u8>, u32, u32, u64)> {
    let img = image::load_from_memory(raw_bytes).ok()?;
    encode_observation_image(img, max_width)
}

fn encode_observation_image(
    img: image::DynamicImage,
    max_width: u32,
) -> Option<(Vec<u8>, u32, u32, u64)> {
    let dhash = compute_dhash_from_image(&img);
    let (orig_w, orig_h) = img.dimensions();
    let target_max = max_width.clamp(320, 1920);
    let scaled = if orig_w > target_max {
        let new_h = ((orig_h as f64) * (target_max as f64) / (orig_w as f64))
            .round()
            .max(2.0) as u32;
        img.resize(target_max, new_h, FilterType::Triangle)
    } else {
        img
    };
    let (w, h) = scaled.dimensions();
    let rgb = scaled.to_rgb8();
    let mut out = Vec::with_capacity(64 * 1024);
    let mut encoder = JpegEncoder::new_with_quality(&mut out, 80);
    encoder.encode_image(&rgb).ok()?;
    Some((out, w, h, dhash))
}

/// 采集观测数据：
/// - `mode == "ui_tree_only"`：跳过截屏与图片转码，仅极速采集原生剪枝控件树（用于 Skydive 实时流混合锚定，macOS ~80ms）；
/// - 其他模式（默认 `turn_based`）：采集高清图片 + 可选剪枝控件树。
pub fn capture_observation(
    request_id: &str,
    device_id: &str,
    target: Option<PhysicalTarget>,
    mode: &str,
    include_ui_tree: bool,
    max_width: u32,
) -> EdgeToCloudPacket {
    if mode.eq_ignore_ascii_case("ui_tree_only") {
        let mut packet = capture_ui_tree_only_observation(request_id, device_id, target);
        if visual_privacy_enabled() {
            if let EdgeToCloudPacket::ObservationResult { ui_tree, .. } = &mut packet {
                scrub_ui_tree(ui_tree);
            }
        }
        return packet;
    }
    capture_turn_based_observation(request_id, device_id, target, include_ui_tree, max_width)
}

/// 采集一帧回合制观测（图片 + 可选剪枝控件树，`turn_based` 模式）。
pub fn capture_turn_based_observation(
    request_id: &str,
    device_id: &str,
    target: Option<PhysicalTarget>,
    include_ui_tree: bool,
    max_width: u32,
) -> EdgeToCloudPacket {
    match target {
        Some(PhysicalTarget::Adb { serial }) => {
            capture_adb_observation(request_id, device_id, &serial, include_ui_tree, max_width)
        }
        Some(PhysicalTarget::Hdc { serial }) => {
            capture_hdc_observation(request_id, device_id, &serial, include_ui_tree, max_width)
        }
        Some(PhysicalTarget::HostPc { platform }) => capture_host_pc_observation(
            request_id,
            device_id,
            &platform,
            include_ui_tree,
            max_width,
        ),
        Some(PhysicalTarget::LocalBrowser { browser_name }) => capture_local_browser_observation(
            request_id,
            device_id,
            &browser_name,
            include_ui_tree,
            max_width,
        ),
        _ => capture_synthetic_observation(request_id, device_id, max_width),
    }
}

/// 轻量化纯控件树采集（零截屏阻塞，专供 Skydive 混合感知模式按需挂载 `e1..e80` 精确坐标）。
fn capture_ui_tree_only_observation(
    request_id: &str,
    device_id: &str,
    target: Option<PhysicalTarget>,
) -> EdgeToCloudPacket {
    match target {
        Some(PhysicalTarget::HostPc { platform }) => {
            let probe = probe_host_pc();
            let ui_tree = capture_host_pc_pruned_ui_tree();
            debug!(
                platform = %platform,
                ax_nodes = ui_tree.len(),
                "captured lightweight host PC AXUIElement tree (ui_tree_only)"
            );
            EdgeToCloudPacket::ObservationResult {
                request_id: request_id.to_string(),
                device_id: device_id.to_string(),
                ok: true,
                width: probe.display_width,
                height: probe.display_height,
                mime_type: String::new(),
                image_b64: String::new(),
                dhash_hex: String::new(),
                ui_tree,
                error: None,
            }
        }
        Some(PhysicalTarget::LocalBrowser { .. }) => {
            let probe = probe_host_pc();
            let ui_tree = capture_host_pc_pruned_ui_tree();
            EdgeToCloudPacket::ObservationResult {
                request_id: request_id.to_string(),
                device_id: device_id.to_string(),
                ok: true,
                width: probe.display_width,
                height: probe.display_height,
                mime_type: String::new(),
                image_b64: String::new(),
                dhash_hex: String::new(),
                ui_tree,
                error: None,
            }
        }
        Some(PhysicalTarget::Hdc { serial }) => {
            let (w, h, ui_tree) = find_hdc_binary()
                .map(|bin| {
                    let mut cmd = Command::new(&bin);
                    if let Some(parent) = bin.parent() {
                        cmd.env("DYLD_LIBRARY_PATH", parent);
                    }
                    let (rw, rh) = cmd
                        .args(["-t", &serial, "shell", "hidumper -s RenderService -a screen"])
                        .output()
                        .ok()
                        .filter(|o| o.status.success())
                        .and_then(|o| {
                            crate::mobile_driver::parse_hdc_render_screen_size(
                                &String::from_utf8_lossy(&o.stdout),
                            )
                        })
                        .unwrap_or((1216, 2688));
                    let tree = capture_hdc_pruned_ui_tree(&bin, &serial, rw, rh);
                    (rw, rh, tree)
                })
                .unwrap_or((1216, 2688, Vec::new()));
            EdgeToCloudPacket::ObservationResult {
                request_id: request_id.to_string(),
                device_id: device_id.to_string(),
                ok: true,
                width: w,
                height: h,
                mime_type: String::new(),
                image_b64: String::new(),
                dhash_hex: String::new(),
                ui_tree,
                error: None,
            }
        }
        Some(PhysicalTarget::Adb { serial }) => {
            let Some(adb_bin) = find_adb_binary() else {
                return EdgeToCloudPacket::ObservationResult {
                    request_id: request_id.to_string(),
                    device_id: device_id.to_string(),
                    ok: false,
                    width: 0,
                    height: 0,
                    mime_type: String::new(),
                    image_b64: String::new(),
                    dhash_hex: String::new(),
                    ui_tree: Vec::new(),
                    error: Some("adb binary not found on edge host".to_string()),
                };
            };
            let serial_lock = adb_serial_lock(&serial);
            let _adb_guard = serial_lock.lock().unwrap_or_else(|e| e.into_inner());
            let (w, h) = Command::new(&adb_bin)
                .args([
                    "-s",
                    &serial,
                    "shell",
                    "wm size; dumpsys input | grep SurfaceOrientation",
                ])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| {
                    crate::mobile_driver::parse_wm_size_with_orientation(&String::from_utf8_lossy(
                        &o.stdout,
                    ))
                })
                .unwrap_or((1080, 2400));
            let ui_tree = capture_adb_pruned_ui_tree(&adb_bin, &serial, w, h);
            debug!(
                serial = %serial,
                width = w,
                height = h,
                ui_nodes = ui_tree.len(),
                "captured lightweight ADB uiautomator tree (ui_tree_only)"
            );
            EdgeToCloudPacket::ObservationResult {
                request_id: request_id.to_string(),
                device_id: device_id.to_string(),
                ok: true,
                width: w,
                height: h,
                mime_type: String::new(),
                image_b64: String::new(),
                dhash_hex: String::new(),
                ui_tree,
                error: None,
            }
        }
        _ => EdgeToCloudPacket::ObservationResult {
            request_id: request_id.to_string(),
            device_id: device_id.to_string(),
            ok: true,
            width: 640,
            height: 360,
            mime_type: String::new(),
            image_b64: String::new(),
            dhash_hex: String::new(),
            ui_tree: vec![PrunedUiNode {
                ref_id: "e1".to_string(),
                role: "button".to_string(),
                text: "确定性测试按钮".to_string(),
                content_desc: "synthetic_primary_button".to_string(),
                resource_id: "btn_synthetic_ok".to_string(),
                clickable: true,
                bounds: [160, 120, 480, 240],
                center_x: 0.5,
                center_y: 0.5,
            }],
            error: None,
        },
    }
}

fn capture_adb_observation(
    request_id: &str,
    device_id: &str,
    serial: &str,
    include_ui_tree: bool,
    max_width: u32,
) -> EdgeToCloudPacket {
    let Some(adb_bin) = find_adb_binary() else {
        return EdgeToCloudPacket::ObservationResult {
            request_id: request_id.to_string(),
            device_id: device_id.to_string(),
            ok: false,
            width: 0,
            height: 0,
            mime_type: "image/jpeg".to_string(),
            image_b64: String::new(),
            dhash_hex: String::new(),
            ui_tree: Vec::new(),
            error: Some("adb binary not found on edge host".to_string()),
        };
    };

    let serial_lock = adb_serial_lock(serial);
    let _adb_guard = serial_lock.lock().unwrap_or_else(|e| e.into_inner());

    let raw_png = match Command::new(&adb_bin)
        .args(["-s", serial, "exec-out", "screencap", "-p"])
        .output()
    {
        Ok(out) if out.status.success() && out.stdout.starts_with(b"\x89PNG\r\n\x1a\n") => {
            out.stdout
        }
        Ok(out) => {
            // ColorOS / MIUI / 隐私密码页在密码框聚焦时会触发 FLAG_SECURE 导致 screencap 返回 0 字节；
            // 此时 uiautomator 控件树仍完整可用，降级返回真实控件树（已遮罩密码）以确保自动化可继续点击登录按钮。
            if include_ui_tree {
                let (orig_w, orig_h) = Command::new(&adb_bin)
                    .args([
                        "-s",
                        serial,
                        "shell",
                        "wm size; dumpsys input | grep SurfaceOrientation",
                    ])
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .and_then(|o| {
                        crate::mobile_driver::parse_wm_size_with_orientation(
                            &String::from_utf8_lossy(&o.stdout),
                        )
                    })
                    .unwrap_or((1080, 2400));
                let ui_tree = capture_adb_pruned_ui_tree(&adb_bin, serial, orig_w, orig_h);
                if !ui_tree.is_empty() {
                    debug!(
                        serial = %serial,
                        width = orig_w,
                        height = orig_h,
                        ui_nodes = ui_tree.len(),
                        "adb screencap blocked (likely FLAG_SECURE); returning pruned UI tree fallback"
                    );
                    return EdgeToCloudPacket::ObservationResult {
                        request_id: request_id.to_string(),
                        device_id: device_id.to_string(),
                        ok: true,
                        width: orig_w,
                        height: orig_h,
                        mime_type: "image/jpeg".to_string(),
                        image_b64: String::new(),
                        dhash_hex: String::new(),
                        ui_tree,
                        error: Some(
                            "当前界面启用了系统防截屏保护（FLAG_SECURE，常见于密码输入态），已降级返回原生控件树（密码已脱敏）".to_string(),
                        ),
                    };
                }
            }
            return EdgeToCloudPacket::ObservationResult {
                request_id: request_id.to_string(),
                device_id: device_id.to_string(),
                ok: false,
                width: 0,
                height: 0,
                mime_type: "image/jpeg".to_string(),
                image_b64: String::new(),
                dhash_hex: String::new(),
                ui_tree: Vec::new(),
                error: Some(format!(
                    "adb screencap failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                )),
            };
        }
        Err(err) => {
            return EdgeToCloudPacket::ObservationResult {
                request_id: request_id.to_string(),
                device_id: device_id.to_string(),
                ok: false,
                width: 0,
                height: 0,
                mime_type: "image/jpeg".to_string(),
                image_b64: String::new(),
                dhash_hex: String::new(),
                ui_tree: Vec::new(),
                error: Some(format!("adb screencap spawn error: {err}")),
            };
        }
    };

    // 记录原图分辨率以保证控件树归一化坐标精确匹配物理屏幕
    let (orig_w, orig_h) =
        crate::mobile_driver::parse_png_dimensions(&raw_png).unwrap_or((1080, 2400));

    let privacy = visual_privacy_enabled();
    let ui_tree = if include_ui_tree || privacy {
        capture_adb_pruned_ui_tree(&adb_bin, serial, orig_w, orig_h)
    } else {
        Vec::new()
    };
    if privacy {
        return protected_observation(
            request_id,
            device_id,
            &raw_png,
            (orig_w, orig_h),
            ui_tree,
            include_ui_tree,
            max_width,
        );
    }
    let (jpeg_bytes, w, h, dhash) = match transcode_for_vlm_and_dhash(&raw_png, max_width) {
        Some(v) => v,
        None => {
            return EdgeToCloudPacket::ObservationResult {
                request_id: request_id.to_string(),
                device_id: device_id.to_string(),
                ok: false,
                width: 0,
                height: 0,
                mime_type: "image/jpeg".to_string(),
                image_b64: String::new(),
                dhash_hex: String::new(),
                ui_tree: Vec::new(),
                error: Some("adb screencap returned incomplete or unreadable PNG data".to_string()),
            };
        }
    };

    debug!(
        serial = %serial,
        width = w,
        height = h,
        jpeg_kb = jpeg_bytes.len() / 1024,
        ui_nodes = ui_tree.len(),
        dhash = format!("{dhash:016x}"),
        "captured real ADB turn_based observation"
    );

    EdgeToCloudPacket::ObservationResult {
        request_id: request_id.to_string(),
        device_id: device_id.to_string(),
        ok: true,
        width: w,
        height: h,
        mime_type: "image/jpeg".to_string(),
        image_b64: STANDARD.encode(&jpeg_bytes),
        dhash_hex: format!("{dhash:016x}"),
        ui_tree,
        error: None,
    }
}

fn capture_hdc_observation(
    request_id: &str,
    device_id: &str,
    serial: &str,
    include_ui_tree: bool,
    max_width: u32,
) -> EdgeToCloudPacket {
    let Some(hdc_bin) = find_hdc_binary() else {
        return EdgeToCloudPacket::ObservationResult {
            request_id: request_id.to_string(),
            device_id: device_id.to_string(),
            ok: false,
            width: 0,
            height: 0,
            mime_type: "image/jpeg".to_string(),
            image_b64: String::new(),
            dhash_hex: String::new(),
            ui_tree: Vec::new(),
            error: Some("hdc binary not found on edge host".to_string()),
        };
    };
    let Some((raw_jpeg, orig_w, orig_h)) = capture_hdc_jpeg(&hdc_bin, serial) else {
        return EdgeToCloudPacket::ObservationResult {
            request_id: request_id.to_string(),
            device_id: device_id.to_string(),
            ok: false,
            width: 0,
            height: 0,
            mime_type: "image/jpeg".to_string(),
            image_b64: String::new(),
            dhash_hex: String::new(),
            ui_tree: Vec::new(),
            error: Some("hdc snapshot_display capture failed".to_string()),
        };
    };
    let privacy = visual_privacy_enabled();
    let ui_tree = if include_ui_tree || privacy {
        capture_hdc_pruned_ui_tree(&hdc_bin, serial, orig_w, orig_h)
    } else {
        Vec::new()
    };
    if privacy {
        return protected_observation(
            request_id,
            device_id,
            &raw_jpeg,
            (orig_w, orig_h),
            ui_tree,
            include_ui_tree,
            max_width,
        );
    }
    let (jpeg_bytes, w, h, dhash) = match transcode_for_vlm_and_dhash(&raw_jpeg, max_width) {
        Some(v) => v,
        None => {
            return EdgeToCloudPacket::ObservationResult {
                request_id: request_id.to_string(),
                device_id: device_id.to_string(),
                ok: false,
                width: 0,
                height: 0,
                mime_type: "image/jpeg".to_string(),
                image_b64: String::new(),
                dhash_hex: String::new(),
                ui_tree: Vec::new(),
                error: Some("hdc snapshot returned incomplete or unreadable image data".to_string()),
            };
        }
    };
    debug!(
        serial = %serial,
        width = w,
        height = h,
        ui_nodes = ui_tree.len(),
        "captured real HarmonyOS HDC turn_based observation"
    );
    EdgeToCloudPacket::ObservationResult {
        request_id: request_id.to_string(),
        device_id: device_id.to_string(),
        ok: true,
        width: w,
        height: h,
        mime_type: "image/jpeg".to_string(),
        image_b64: STANDARD.encode(&jpeg_bytes),
        dhash_hex: format!("{dhash:016x}"),
        ui_tree,
        error: None,
    }
}

fn capture_hdc_pruned_ui_tree(
    hdc_bin: &std::path::Path,
    serial: &str,
    screen_w: u32,
    screen_h: u32,
) -> Vec<PrunedUiNode> {
    let uid = ulid::Ulid::generate();
    let remote = format!("/data/local/tmp/wb_ui_{uid}.json");
    let local = crate::runtime::workbench_tmp_dir().join(format!("wb_hdc_ui_{uid}.json"));
    let run_hdc = |args: &[&str]| {
        let mut cmd = Command::new(hdc_bin);
        if let Some(parent) = hdc_bin.parent() {
            cmd.env("DYLD_LIBRARY_PATH", parent);
        }
        cmd.arg("-t").arg(serial).args(args).output()
    };
    if !matches!(
        run_hdc(&["shell", "uitest", "dumpLayout", "-p", &remote]),
        Ok(o) if o.status.success()
    ) {
        return Vec::new();
    }
    let local_str = local.to_string_lossy().to_string();
    let ok = matches!(
        run_hdc(&["file", "recv", &remote, &local_str]),
        Ok(o) if o.status.success()
    );
    let _ = run_hdc(&["shell", "rm", "-f", &remote]);
    if !ok {
        let _ = std::fs::remove_file(&local);
        return Vec::new();
    }
    let raw = std::fs::read_to_string(&local).unwrap_or_default();
    let _ = std::fs::remove_file(&local);
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen_signatures = std::collections::HashSet::new();
    let sw = screen_w.max(1) as f32;
    let sh = screen_h.max(1) as f32;
    collect_hdc_layout_nodes(&root, sw, sh, None, &mut seen_signatures, &mut out);
    for (idx, n) in out.iter_mut().enumerate() {
        n.ref_id = format!("e{}", idx + 1);
    }
    out
}

fn collect_first_descendant_text(node: &serde_json::Value, depth: usize) -> Option<String> {
    if depth > 4 {
        return None;
    }
    if let Some(attrs) = node.get("attributes").and_then(|v| v.as_object()) {
        if attrs
            .get("visible")
            .and_then(|v| v.as_str())
            .map(|s| s.eq_ignore_ascii_case("false"))
            .unwrap_or(false)
        {
            return None;
        }
        let t = attrs
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if !t.is_empty() {
            return Some(t.chars().take(48).collect());
        }
        let d = attrs
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if !d.is_empty() {
            return Some(d.chars().take(48).collect());
        }
    }
    if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
        for ch in children {
            if let Some(found) = collect_first_descendant_text(ch, depth + 1) {
                return Some(found);
            }
        }
    }
    None
}

fn is_meaningful_hdc_id(raw: &str) -> bool {
    let t = raw.trim();
    !t.is_empty()
        && !t.eq_ignore_ascii_case("lottie")
        && !t.chars().all(|c| c.is_ascii_digit())
}

fn sanitize_hdc_node_text(role: &str, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // 安全脱敏：鸿蒙 Web 节点或链接文本可能携带 token/session 等 URL 查询参数，严禁进入模型上下文或前端态
    if role.eq_ignore_ascii_case("web")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
    {
        return trimmed
            .split(['?', '#'])
            .next()
            .unwrap_or(trimmed)
            .to_string();
    }
    trimmed.to_string()
}

fn collect_hdc_layout_nodes(
    node: &serde_json::Value,
    sw: f32,
    sh: f32,
    inherited_id: Option<&str>,
    seen: &mut std::collections::HashSet<(u32, u32, u32, u32, String)>,
    out: &mut Vec<PrunedUiNode>,
) {
    if out.len() >= MAX_PRUNED_UI_NODES {
        return;
    }
    let mut next_inherited = inherited_id.map(str::to_string);
    if let Some(attrs) = node.get("attributes").and_then(|v| v.as_object()) {
        // 仅过滤明确不可见的节点（注意：鸿蒙 WebView 内部 DOM 节点普遍上报 opacity=0.000000，切勿按 opacity 剪枝）
        let is_hidden = attrs
            .get("visible")
            .and_then(|v| v.as_str())
            .map(|s| s.eq_ignore_ascii_case("false"))
            .unwrap_or(false);
        if is_hidden {
            return;
        }

        let clickable = attrs
            .get("clickable")
            .and_then(|v| v.as_str())
            .map(|s| s.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let role = attrs
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let is_pass = role.to_ascii_lowercase().contains("password");
        let own_text = if is_pass {
            "[REDACTED_PASSWORD]".to_string()
        } else {
            sanitize_hdc_node_text(
                &role,
                attrs.get("text").and_then(|v| v.as_str()).unwrap_or(""),
            )
        };
        let desc = attrs
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let raw_id = attrs
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                attrs
                    .get("key")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or("")
            .trim()
            .to_string();
        if is_meaningful_hdc_id(&raw_id) {
            next_inherited = Some(raw_id.clone());
        }
        let effective_id = if is_meaningful_hdc_id(&raw_id) {
            raw_id
        } else if clickable {
            next_inherited.clone().unwrap_or(raw_id)
        } else {
            raw_id
        };

        if let Some(b) = attrs
            .get("bounds")
            .and_then(|v| v.as_str())
            .and_then(parse_android_bounds)
        {
            let bw = b[2].saturating_sub(b[0]) as f32;
            let bh = b[3].saturating_sub(b[1]) as f32;
            let area_ratio = (bw * bh) / (sw * sh);
            // 过滤掉无文本且占比超过 45% 的全屏背景容器，避免挤占控件预算
            let is_giant_empty_wrapper =
                own_text.is_empty() && desc.is_empty() && area_ratio > 0.45 && role != "Web";

            let mut text = own_text;
            // 对中小尺寸可点击容器（如 WebView 标签按钮），自动向上冒泡首个子文本
            if clickable && text.is_empty() && desc.is_empty() && area_ratio < 0.30 {
                if let Some(child_txt) = collect_first_descendant_text(node, 0) {
                    text = child_txt;
                }
            }

            let has_semantic = !text.is_empty()
                || !desc.is_empty()
                || (clickable && is_meaningful_hdc_id(&effective_id));
            if !is_giant_empty_wrapper && (has_semantic || (clickable && area_ratio < 0.25)) {
                let sig_label = if !text.is_empty() {
                    text.clone()
                } else if !desc.is_empty() {
                    desc.clone()
                } else {
                    effective_id.clone()
                };
                if seen.insert((b[0], b[1], b[2], b[3], sig_label)) {
                    let cx = (((b[0] + b[2]) as f32) * 0.5 / sw).clamp(0.0, 1.0);
                    let cy = (((b[1] + b[3]) as f32) * 0.5 / sh).clamp(0.0, 1.0);
                    out.push(PrunedUiNode {
                        ref_id: String::new(),
                        role: if role.is_empty() {
                            "Widget".to_string()
                        } else {
                            role
                        },
                        text: text.chars().take(64).collect(),
                        content_desc: desc.chars().take(64).collect(),
                        resource_id: effective_id.chars().take(128).collect(),
                        clickable,
                        bounds: b,
                        center_x: (cx * 1000.0).round() / 1000.0,
                        center_y: (cy * 1000.0).round() / 1000.0,
                    });
                }
            }
        }
    }
    if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
        for ch in children {
            if out.len() >= MAX_PRUNED_UI_NODES {
                break;
            }
            collect_hdc_layout_nodes(ch, sw, sh, next_inherited.as_deref(), seen, out);
        }
    }
}

fn capture_local_browser_observation(
    request_id: &str,
    device_id: &str,
    browser_name: &str,
    include_ui_tree: bool,
    max_width: u32,
) -> EdgeToCloudPacket {
    if visual_privacy_enabled() {
        return privacy_blocked_observation(
            request_id,
            device_id,
            "visual privacy: cropped browser captures do not have matching control coordinates",
        );
    }
    if let Some((raw_jpeg, orig_w, orig_h, _label)) = capture_local_browser_jpeg() {
        let (jpeg_bytes, w, h, dhash) = match transcode_for_vlm_and_dhash(&raw_jpeg, max_width) {
            Some(v) => v,
            None => (raw_jpeg, orig_w, orig_h, 0),
        };
        let ui_tree = if include_ui_tree {
            capture_host_pc_pruned_ui_tree()
        } else {
            Vec::new()
        };
        debug!(
            browser = %browser_name,
            width = w,
            height = h,
            ui_nodes = ui_tree.len(),
            "captured real local browser observation"
        );
        return EdgeToCloudPacket::ObservationResult {
            request_id: request_id.to_string(),
            device_id: device_id.to_string(),
            ok: true,
            width: w,
            height: h,
            mime_type: "image/jpeg".to_string(),
            image_b64: STANDARD.encode(&jpeg_bytes),
            dhash_hex: format!("{dhash:016x}"),
            ui_tree,
            error: None,
        };
    }
    capture_host_pc_observation(
        request_id,
        device_id,
        browser_name,
        include_ui_tree,
        max_width,
    )
}

fn capture_host_pc_observation(
    request_id: &str,
    device_id: &str,
    platform: &str,
    include_ui_tree: bool,
    max_width: u32,
) -> EdgeToCloudPacket {
    let probe = probe_host_pc();
    #[cfg(target_os = "macos")]
    if probe.screen_recording_granted {
        let tmp_path = crate::runtime::workbench_tmp_dir()
            .join(format!("wb-obs-host-{}.png", ulid::Ulid::generate()));
        let ok = Command::new("/usr/sbin/screencapture")
            .args(["-x", "-D", "1", "-t", "png"])
            .arg(&tmp_path)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if ok {
            if let Ok(raw_png) = std::fs::read(&tmp_path) {
                let _ = std::fs::remove_file(&tmp_path);
                if visual_privacy_enabled() {
                    let Some((dimensions, tree)) = capture_host_pc_privacy_tree() else {
                        return privacy_blocked_observation(
                            request_id,
                            device_id,
                            "visual privacy: no single-display AX coordinate space",
                        );
                    };
                    return protected_observation(
                        request_id,
                        device_id,
                        &raw_png,
                        dimensions,
                        tree,
                        include_ui_tree,
                        max_width,
                    );
                }
                if let Some((jpeg_bytes, w, h, dhash)) =
                    transcode_for_vlm_and_dhash(&raw_png, max_width)
                {
                    let ui_tree = if include_ui_tree {
                        capture_host_pc_pruned_ui_tree()
                    } else {
                        Vec::new()
                    };
                    debug!(
                        platform = %platform,
                        width = w,
                        height = h,
                        ax_nodes = ui_tree.len(),
                        dhash = format!("{dhash:016x}"),
                        "captured real macOS host PC observation with AXUIElement tree"
                    );
                    return EdgeToCloudPacket::ObservationResult {
                        request_id: request_id.to_string(),
                        device_id: device_id.to_string(),
                        ok: true,
                        width: w,
                        height: h,
                        mime_type: "image/jpeg".to_string(),
                        image_b64: STANDARD.encode(&jpeg_bytes),
                        dhash_hex: format!("{dhash:016x}"),
                        ui_tree,
                        error: None,
                    };
                }
            }
        }
        let _ = std::fs::remove_file(&tmp_path);
    }

    EdgeToCloudPacket::ObservationResult {
        request_id: request_id.to_string(),
        device_id: device_id.to_string(),
        ok: false,
        width: probe.display_width,
        height: probe.display_height,
        mime_type: "image/jpeg".to_string(),
        image_b64: String::new(),
        dhash_hex: String::new(),
        ui_tree: Vec::new(),
        error: Some(format!(
            "host PC ({platform}) screen capture permission unavailable"
        )),
    }
}

fn privacy_blocked_observation(
    request_id: &str,
    device_id: &str,
    reason: &str,
) -> EdgeToCloudPacket {
    EdgeToCloudPacket::ObservationResult {
        request_id: request_id.to_string(),
        device_id: device_id.to_string(),
        ok: false,
        width: 0,
        height: 0,
        mime_type: "image/jpeg".to_string(),
        image_b64: String::new(),
        dhash_hex: String::new(),
        ui_tree: Vec::new(),
        error: Some(reason.to_string()),
    }
}

fn protected_observation(
    request_id: &str,
    device_id: &str,
    bytes: &[u8],
    tree_dimensions: (u32, u32),
    mut ui_tree: Vec<PrunedUiNode>,
    include_ui_tree: bool,
    max_width: u32,
) -> EdgeToCloudPacket {
    let Ok(img) = image::load_from_memory(bytes) else {
        return privacy_blocked_observation(request_id, device_id, "visual privacy: invalid image");
    };
    let mut rgb = img.into_rgb8();
    if let Err(reason) = redact_capture_pixels(&mut rgb, tree_dimensions, &ui_tree) {
        return privacy_blocked_observation(request_id, device_id, reason);
    }
    let Some((bytes, width, height, dhash)) =
        encode_observation_image(image::DynamicImage::ImageRgb8(rgb), max_width)
    else {
        return privacy_blocked_observation(
            request_id,
            device_id,
            "visual privacy: encoding failed",
        );
    };
    if include_ui_tree {
        scrub_ui_tree(&mut ui_tree);
    } else {
        ui_tree.clear();
    }
    EdgeToCloudPacket::ObservationResult {
        request_id: request_id.to_string(),
        device_id: device_id.to_string(),
        ok: true,
        width,
        height,
        mime_type: "image/jpeg".to_string(),
        image_b64: STANDARD.encode(bytes),
        dhash_hex: format!("{dhash:016x}"),
        ui_tree,
        error: None,
    }
}

fn capture_synthetic_observation(
    request_id: &str,
    device_id: &str,
    max_width: u32,
) -> EdgeToCloudPacket {
    // 确定性合成测试图（仅用于无实体设备时的自动化测试）
    let w = max_width.clamp(320, 640);
    let h = (w * 9) / 16;
    let mut img = image::RgbImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let r = ((x * 255) / w.max(1)) as u8;
        let g = ((y * 255) / h.max(1)) as u8;
        *px = image::Rgb([r, g, 128]);
    }
    let dyn_img = image::DynamicImage::ImageRgb8(img);
    let dhash = compute_dhash_from_image(&dyn_img);
    let mut buf = Cursor::new(Vec::new());
    let _ = dyn_img.write_to(&mut buf, image::ImageFormat::Jpeg);
    let bytes = buf.into_inner();
    EdgeToCloudPacket::ObservationResult {
        request_id: request_id.to_string(),
        device_id: device_id.to_string(),
        ok: true,
        width: w,
        height: h,
        mime_type: "image/jpeg".to_string(),
        image_b64: STANDARD.encode(&bytes),
        dhash_hex: format!("{dhash:016x}"),
        ui_tree: vec![PrunedUiNode {
            ref_id: "e1".to_string(),
            role: "button".to_string(),
            text: "确定性测试按钮".to_string(),
            content_desc: "synthetic_primary_button".to_string(),
            resource_id: "btn_synthetic_ok".to_string(),
            clickable: true,
            bounds: [w / 4, h / 3, (w * 3) / 4, (h * 2) / 3],
            center_x: 0.5,
            center_y: 0.5,
        }],
        error: None,
    }
}

/// 采集并剪枝 Android/HarmonyOS `uiautomator dump` 控件树（`ref_id: e1..e80`，跳过密码输入框文本）。
fn capture_adb_pruned_ui_tree(
    adb_bin: &std::path::Path,
    serial: &str,
    screen_w: u32,
    screen_h: u32,
) -> Vec<PrunedUiNode> {
    let dump_ok = Command::new(adb_bin)
        .args([
            "-s",
            serial,
            "shell",
            "uiautomator",
            "dump",
            "/data/local/tmp/wb-ui.xml",
        ])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !dump_ok {
        return Vec::new();
    }
    let xml = match Command::new(adb_bin)
        .args(["-s", serial, "exec-out", "cat", "/data/local/tmp/wb-ui.xml"])
        .output()
    {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).to_string(),
        _ => return Vec::new(),
    };
    parse_uiautomator_xml(&xml, screen_w, screen_h)
}

/// 解析 Android `uiautomator` XML 并按交互意义剪枝（`e1..e80`），屏蔽 `password="true"` 节点文本。
pub fn parse_uiautomator_xml(xml: &str, screen_w: u32, screen_h: u32) -> Vec<PrunedUiNode> {
    let mut nodes = Vec::new();
    let sw = screen_w.max(1) as f32;
    let sh = screen_h.max(1) as f32;

    let mut pos = 0;
    while let Some(rel) = xml[pos..].find("<node ") {
        let start = pos + rel;
        let Some(end_rel) = xml[start..].find('>') else {
            break;
        };
        let tag = &xml[start..start + end_rel + 1];
        pos = start + end_rel + 1;

        let is_password = extract_xml_attr(tag, "password").as_deref() == Some("true");
        let clickable = extract_xml_attr(tag, "clickable").as_deref() == Some("true");
        let text = if is_password {
            "[REDACTED_PASSWORD]".to_string()
        } else {
            extract_xml_attr(tag, "text").unwrap_or_default()
        };
        let content_desc = extract_xml_attr(tag, "content-desc").unwrap_or_default();
        let resource_id = extract_xml_attr(tag, "resource-id").unwrap_or_default();
        let class_name = extract_xml_attr(tag, "class").unwrap_or_default();

        if !clickable && text.is_empty() && content_desc.is_empty() {
            continue;
        }
        let Some(bounds_str) = extract_xml_attr(tag, "bounds") else {
            continue;
        };
        let Some(bounds) = parse_android_bounds(&bounds_str) else {
            continue;
        };
        if bounds[2] <= bounds[0] || bounds[3] <= bounds[1] {
            continue;
        }

        let cx = (((bounds[0] + bounds[2]) as f32) * 0.5 / sw).clamp(0.0, 1.0);
        let cy = (((bounds[1] + bounds[3]) as f32) * 0.5 / sh).clamp(0.0, 1.0);
        let role = class_name.rsplit('.').next().unwrap_or("View").to_string();

        nodes.push(PrunedUiNode {
            ref_id: format!("e{}", nodes.len() + 1),
            role,
            text: truncate_str(&text, 64),
            content_desc: truncate_str(&content_desc, 64),
            resource_id: truncate_str(resource_id.rsplit('/').next().unwrap_or(&resource_id), 64),
            clickable,
            bounds,
            center_x: (cx * 1000.0).round() / 1000.0,
            center_y: (cy * 1000.0).round() / 1000.0,
        });
        if nodes.len() >= MAX_PRUNED_UI_NODES {
            break;
        }
    }
    nodes
}

fn extract_xml_attr(tag: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let idx = tag.find(&needle)?;
    let rest = &tag[idx + needle.len()..];
    let end = rest.find('"')?;
    Some(
        rest[..end]
            .replace("&quot;", "\"")
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">"),
    )
}

fn parse_android_bounds(raw: &str) -> Option<[u32; 4]> {
    // 格式: [left,top][right,bottom]
    let stripped = raw.trim().strip_prefix('[')?.strip_suffix(']')?;
    let (p1, p2) = stripped.split_once("][")?;
    let (l, t) = p1.split_once(',')?;
    let (r, b) = p2.split_once(',')?;
    Some([
        l.trim().parse().ok()?,
        t.trim().parse().ok()?,
        r.trim().parse().ok()?,
        b.trim().parse().ok()?,
    ])
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect()
    }
}

/// 类 Skydive 边缘实时流感知管理器（04 专册 §3.3）：
/// 持续抽取硬件实时帧流（`scrcpy-server` / macOS `avfoundation` -> `ffmpeg` MJPEG），
/// 本地计算 8x8 dHash 过滤静止帧，仅向云端流式推送画面变化帧与保活关键帧。
#[derive(Default)]
pub struct SkydiveStreamManager {
    streams: Mutex<HashMap<String, watch::Sender<bool>>>,
}

impl SkydiveStreamManager {
    #[allow(clippy::too_many_arguments)]
    pub async fn handle_control(
        &self,
        stream_id: &str,
        device_id: &str,
        active: bool,
        target_fps: u8,
        dhash_threshold: u8,
        max_width: u32,
        target: Option<PhysicalTarget>,
        out_tx: mpsc::UnboundedSender<EdgeToCloudPacket>,
    ) {
        if !active {
            if let Some(stop_tx) = self.streams.lock().await.remove(stream_id) {
                let _ = stop_tx.send(true);
            }
            return;
        }

        if let Some(old) = self.streams.lock().await.remove(stream_id) {
            let _ = old.send(true);
        }

        let (stop_tx, stop_rx) = watch::channel(false);
        self.streams
            .lock()
            .await
            .insert(stream_id.to_string(), stop_tx);

        let sid = stream_id.to_string();
        let did = device_id.to_string();
        let fps = target_fps.clamp(1, 10);
        let threshold = dhash_threshold.clamp(1, 32) as u32;
        let width = max_width.clamp(480, 1280);

        tokio::spawn(async move {
            info!(
                stream_id = %sid,
                device_id = %did,
                fps,
                dhash_threshold = threshold,
                "starting Skydive edge realtime frame observation stream"
            );
            run_skydive_stream_pump(&sid, &did, fps, threshold, width, target, out_tx, stop_rx)
                .await;
            info!(stream_id = %sid, device_id = %did, "Skydive edge frame stream stopped");
        });
    }

    pub async fn stop_all(&self) {
        let drained: Vec<watch::Sender<bool>> = self
            .streams
            .lock()
            .await
            .drain()
            .map(|(_, tx)| tx)
            .collect();
        for tx in drained {
            let _ = tx.send(true);
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_skydive_stream_pump(
    stream_id: &str,
    device_id: &str,
    fps: u8,
    dhash_threshold: u32,
    max_width: u32,
    target: Option<PhysicalTarget>,
    out_tx: mpsc::UnboundedSender<EdgeToCloudPacket>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let Some(ffmpeg_bin) = find_ffmpeg_binary() else {
        warn!("ffmpeg not found; falling back to periodic snapshot Skydive stream");
        run_periodic_snapshot_stream(
            stream_id,
            device_id,
            fps,
            dhash_threshold,
            max_width,
            target,
            out_tx,
            stop_rx,
        )
        .await;
        return;
    };

    // 1. 物理 Android/HarmonyOS 真机：scrcpy-server 硬件 H.264 -> ffmpeg MJPEG 帧流
    let mut effective_target = target.clone();
    if let Some(PhysicalTarget::Adb { ref serial }) = target {
        if let (Some(adb_bin), Some((server_jar, server_ver))) =
            (find_adb_binary(), find_scrcpy_server_jar())
        {
            match run_scrcpy_mjpeg_stream(
                &adb_bin,
                &ffmpeg_bin,
                serial,
                &server_jar,
                &server_ver,
                stream_id,
                device_id,
                fps,
                dhash_threshold,
                max_width,
                out_tx.clone(),
                &mut stop_rx,
            )
            .await
            {
                Ok(_) if *stop_rx.borrow() => return,
                Ok(emitted) => {
                    warn!(
                        serial = %serial,
                        emitted,
                        "scrcpy Skydive stream ended mid-run before stop signal; trying ADB reconnect & snapshot fallback"
                    );
                }
                Err(err) => {
                    warn!(serial = %serial, error = %err, "scrcpy Skydive stream failed; trying ADB reconnect & snapshot fallback");
                }
            }
            if !*stop_rx.borrow() {
                let adb_clone = adb_bin.clone();
                let ser_clone = serial.clone();
                if let Ok(Some(recovered)) = tokio::task::spawn_blocking(move || {
                    try_recover_adb_connection(&adb_clone, &ser_clone)
                })
                .await
                {
                    effective_target = Some(PhysicalTarget::Adb { serial: recovered });
                }
            }
        }
    }

    // 2. 宿主机 macOS PC：ffmpeg avfoundation 硬件采集 MJPEG 帧流
    if let Some(PhysicalTarget::HostPc { .. }) = target {
        let probe = probe_host_pc();
        if probe.screen_recording_granted {
            if let Some(idx) = probe.avfoundation_screen_index {
                let input_spec = format!("{idx}:none");
                let vf = format!("fps={fps},scale={max_width}:-2,format=yuvj420p");
                if let Ok(mut child) = TokioCommand::new(&ffmpeg_bin)
                    .args([
                        "-hide_banner",
                        "-loglevel",
                        "error",
                        "-f",
                        "avfoundation",
                        "-framerate",
                        "30",
                        "-capture_cursor",
                        "1",
                        "-pixel_format",
                        "nv12",
                        "-i",
                        &input_spec,
                        "-vf",
                        &vf,
                        "-strict",
                        "unofficial",
                        "-q:v",
                        "6",
                        "-flush_packets",
                        "1",
                        "-f",
                        "mjpeg",
                        "pipe:1",
                    ])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .spawn()
                {
                    if let Some(stdout) = child.stdout.take() {
                        let emitted = consume_mjpeg_stream_with_dhash(
                            stdout,
                            stream_id,
                            device_id,
                            dhash_threshold,
                            "avfoundation_mjpeg_dhash",
                            out_tx.clone(),
                            &mut stop_rx,
                        )
                        .await;
                        let _ = child.kill().await;
                        if emitted > 0 || *stop_rx.borrow() {
                            return;
                        }
                    }
                    let _ = child.kill().await;
                }
            }
        }
    }

    // 2.5 物理 Android（未装 scrcpy 或建连/中途断流时）/ HarmonyOS 真机 / 本机浏览器：
    // 直接走真实硬件/浏览器窗口定时采集 + dHash 过滤（绝不回退 testsrc2 彩条）
    if matches!(
        effective_target,
        Some(
            PhysicalTarget::Adb { .. }
                | PhysicalTarget::Hdc { .. }
                | PhysicalTarget::LocalBrowser { .. }
        )
    ) {
        run_periodic_snapshot_stream(
            stream_id,
            device_id,
            fps,
            dhash_threshold,
            max_width,
            effective_target,
            out_tx,
            stop_rx,
        )
        .await;
        return;
    }

    // 3. 无真机兜底：ffmpeg 合成动态测试源 MJPEG 帧流（支持纯容器/无设备自动化验证）
    let lavfi = format!("testsrc2=size=640x360:rate={fps}");
    if let Ok(mut child) = TokioCommand::new(&ffmpeg_bin)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-re",
            "-f",
            "lavfi",
            "-i",
            &lavfi,
            "-vf",
            "format=yuvj420p",
            "-strict",
            "unofficial",
            "-q:v",
            "6",
            "-f",
            "mjpeg",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
    {
        if let Some(stdout) = child.stdout.take() {
            let _ = consume_mjpeg_stream_with_dhash(
                stdout,
                stream_id,
                device_id,
                dhash_threshold,
                "ffmpeg_testsrc_dhash",
                out_tx,
                &mut stop_rx,
            )
            .await;
        }
        let _ = child.kill().await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_scrcpy_mjpeg_stream(
    adb_bin: &std::path::Path,
    ffmpeg_bin: &std::path::Path,
    serial: &str,
    server_jar: &std::path::Path,
    server_ver: &str,
    stream_id: &str,
    device_id: &str,
    fps: u8,
    dhash_threshold: u32,
    max_width: u32,
    out_tx: mpsc::UnboundedSender<EdgeToCloudPacket>,
    stop_rx: &mut watch::Receiver<bool>,
) -> anyhow::Result<u64> {
    let remote_jar = "/data/local/tmp/wb-scrcpy-server.jar";
    let jar_exists = TokioCommand::new(adb_bin)
        .args(["-s", serial, "shell", &format!("[ -s {remote_jar} ]")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false);
    if !jar_exists {
        let push = TokioCommand::new(adb_bin)
            .args([
                "-s",
                serial,
                "push",
                &server_jar.to_string_lossy(),
                remote_jar,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .await?;
        if !push.status.success() {
            anyhow::bail!("adb push scrcpy-server failed");
        }
    }

    let local_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        listener.local_addr()?.port()
    };
    let scid_num: u32 = (u128::from(ulid::Ulid::generate()) as u32) & 0x7fff_ffff;
    let scid_hex = format!("{scid_num:08x}");
    let tcp_spec = format!("tcp:{local_port}");
    let abstract_spec = format!("localabstract:scrcpy_{scid_hex}");
    let fwd = TokioCommand::new(adb_bin)
        .args(["-s", serial, "forward", &tcp_spec, &abstract_spec])
        .output()
        .await?;
    if !fwd.status.success() {
        anyhow::bail!("adb forward failed");
    }

    // macOS ADB 37.x USB 通道对高码率并发敏感：USB 直连主动降频降码率（<=3fps / 500kbps），
    // 为并发的 scrcpy 控制输入与 uiautomator 留出充足 USB bulk-in 带宽余量；Wi-Fi TCP 则保持流畅帧率。
    let is_usb_adb = !serial.contains(':');
    let enc_fps = if is_usb_adb {
        fps.clamp(1, 3)
    } else {
        fps.clamp(2, 6)
    };
    let bit_rate = if is_usb_adb { 500_000 } else { 1_000_000 };
    let shell_cmd = format!(
        "CLASSPATH={remote_jar} app_process / com.genymobile.scrcpy.Server {server_ver} scid={scid_hex} tunnel_forward=true audio=false control=false raw_stream=true video_codec=h264 max_size={max_width} max_fps={enc_fps} video_bit_rate={bit_rate} video_codec_options=repeat-previous-frame-after:long=150000,i-frame-interval:int=1 cleanup=false"
    );
    let mut server_proc = TokioCommand::new(adb_bin)
        .args(["-s", serial, "shell", &shell_cmd])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;

    // 给 scrcpy-server 留出启动与绑定 abstract socket 的初始化窗口
    tokio::time::sleep(Duration::from_millis(350)).await;

    let mut tcp_opt: Option<TcpStream> = None;
    for _ in 0..25 {
        if *stop_rx.borrow() {
            break;
        }
        if let Ok(s) = TcpStream::connect(("127.0.0.1", local_port)).await {
            let mut peek = [0u8; 4];
            // 未监听时 adb forward 会瞬间返回 Ok(0)；一旦 scrcpy-server 接受连接，
            // 需给 MediaCodec 编码器充足时间输出首帧 SPS/PPS（3000ms），切勿过早断开一次性连接！
            if matches!(
                tokio::time::timeout(Duration::from_millis(3000), s.peek(&mut peek)).await,
                Ok(Ok(n)) if n > 0
            ) {
                tcp_opt = Some(s);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    let emitted = if let Some(mut tcp) = tcp_opt {
        info!(serial = %serial, local_port, "connected scrcpy-server H.264 stream into Skydive MJPEG decoder");
        // 严禁使用 ffmpeg `fps=...` 滤镜：CFR 滤镜必须等下一帧到达才能吐出上一帧，
        // 会人为造成 1~2 帧（1~2 秒）画面滞后（导致键盘已收起但截屏仍停留在键盘画面）。
        // 严禁在 raw h264 管道上叠加 `-fflags nobuffer`：否则 avformat_find_stream_info 会丢弃
        // 静止画面下的唯一首帧 IDR 关键帧，导致 8s+ 首帧超时并被迫降级直连截屏；
        // 仅保留 `-flags low_delay -probesize 4096 -analyzeduration 50000` 可在 ~1.4s 内吐出首帧。
        let vf = format!("scale={max_width}:-2,format=yuvj420p");
        let mut ff = TokioCommand::new(ffmpeg_bin)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-flags",
                "low_delay",
                "-use_wallclock_as_timestamps",
                "1",
                "-probesize",
                "4096",
                "-analyzeduration",
                "50000",
                "-threads",
                "1",
                "-f",
                "h264",
                "-i",
                "pipe:0",
                "-vf",
                &vf,
                "-fps_mode",
                "passthrough",
                "-strict",
                "unofficial",
                "-q:v",
                "6",
                "-flush_packets",
                "1",
                "-f",
                "mjpeg",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;

        let mut ff_stdin = ff.stdin.take();
        let mut stop_pipe = stop_rx.clone();
        let feeder = tokio::spawn(async move {
            let mut buf = vec![0u8; 64 * 1024];
            if let Some(mut stdin) = ff_stdin.take() {
                loop {
                    tokio::select! {
                        _ = stop_pipe.changed() => {
                            if *stop_pipe.borrow() { break; }
                        }
                        n = tcp.read(&mut buf) => {
                            match n {
                                Ok(0) | Err(_) => break,
                                Ok(k) => {
                                    if stdin.write_all(&buf[..k]).await.is_err()
                                        || stdin.flush().await.is_err()
                                    {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });

        let count = if let Some(stdout) = ff.stdout.take() {
            consume_mjpeg_stream_with_dhash(
                stdout,
                stream_id,
                device_id,
                dhash_threshold,
                "scrcpy_mjpeg_dhash",
                out_tx,
                stop_rx,
            )
            .await
        } else {
            0
        };
        feeder.abort();
        let _ = ff.kill().await;
        count
    } else {
        0
    };

    let _ = server_proc.kill().await;
    let _ = TokioCommand::new(adb_bin)
        .args(["-s", serial, "forward", "--remove", &tcp_spec])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await;
    Ok(emitted)
}

#[allow(clippy::too_many_arguments)]
async fn run_periodic_snapshot_stream(
    stream_id: &str,
    device_id: &str,
    fps: u8,
    dhash_threshold: u32,
    max_width: u32,
    target: Option<PhysicalTarget>,
    out_tx: mpsc::UnboundedSender<EdgeToCloudPacket>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let min_interval_ms = if matches!(target, Some(PhysicalTarget::Adb { .. })) {
        1000
    } else {
        250
    };
    let interval = Duration::from_millis((1000 / u64::from(fps.max(1))).max(min_interval_ms));
    let mut seq = 0u64;
    let mut skipped = 0u64;
    let mut consecutive_failures = 0u32;
    let mut last_hash: Option<u64> = None;
    let mut last_emit = Instant::now() - Duration::from_secs(5);
    loop {
        if *stop_rx.borrow() {
            break;
        }
        let t = target.clone();
        let did = device_id.to_string();
        let obs = tokio::task::spawn_blocking(move || {
            capture_turn_based_observation("skydive_snap", &did, t, false, max_width)
        })
        .await;
        if let Ok(EdgeToCloudPacket::ObservationResult {
            ok: true,
            width,
            height,
            mime_type,
            image_b64,
            dhash_hex,
            ..
        }) = obs
        {
            consecutive_failures = 0;
            let h = u64::from_str_radix(&dhash_hex, 16).unwrap_or(0);
            let diff = last_hash.map(|p| hamming_distance(p, h)).unwrap_or(64);
            if diff >= dhash_threshold || last_emit.elapsed() >= Duration::from_millis(1200) {
                seq += 1;
                last_hash = Some(h);
                last_emit = Instant::now();
                let _ = out_tx.send(EdgeToCloudPacket::StreamFrameObservation {
                    stream_id: stream_id.to_string(),
                    device_id: device_id.to_string(),
                    frame_seq: seq,
                    captured_at_ms: chrono::Utc::now().timestamp_millis(),
                    width,
                    height,
                    mime_type,
                    image_b64,
                    dhash_hex,
                    changed_bits: diff,
                    skipped_static_count: skipped,
                    source: "snapshot_dhash_fallback".to_string(),
                });
            } else {
                skipped += 1;
            }
        } else {
            consecutive_failures += 1;
            if consecutive_failures >= 3 {
                warn!(
                    stream_id = %stream_id,
                    device_id = %device_id,
                    "Skydive snapshot fallback hit 3 consecutive capture failures; closing stream cleanly"
                );
                break;
            }
        }
        tokio::select! {
            _ = stop_rx.changed() => { if *stop_rx.borrow() { break; } }
            _ = tokio::time::sleep(interval) => {}
        }
    }
}

/// 从 MJPEG 字节流提取完整 JPEG 帧并执行 8x8 dHash 去重，将变化帧与保活帧实时发往云端。
async fn consume_mjpeg_stream_with_dhash<R: AsyncRead + Unpin>(
    mut reader: R,
    stream_id: &str,
    device_id: &str,
    dhash_threshold: u32,
    source: &str,
    out_tx: mpsc::UnboundedSender<EdgeToCloudPacket>,
    stop_rx: &mut watch::Receiver<bool>,
) -> u64 {
    let mut read_buf = vec![0u8; 64 * 1024];
    let mut pending = Vec::<u8>::with_capacity(256 * 1024);
    let mut last_hash: Option<u64> = None;
    let mut last_emit = Instant::now() - Duration::from_secs(5);
    let mut emitted: u64 = 0;
    let mut skipped_static: u64 = 0;

    loop {
        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    break;
                }
            }
            n = reader.read(&mut read_buf) => {
                match n {
                    Ok(0) | Err(_) => break,
                    Ok(k) => {
                        pending.extend_from_slice(&read_buf[..k]);
                        for jpeg in drain_mjpeg_frames(&mut pending) {
                            let Ok(img) = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg) else {
                                continue;
                            };
                            let (w, h) = img.dimensions();
                            let dhash = compute_dhash_from_image(&img);
                            let diff = last_hash.map(|prev| hamming_distance(prev, dhash)).unwrap_or(64);
                            let heartbeat_due = last_emit.elapsed() >= Duration::from_millis(1200);
                            if diff >= dhash_threshold || heartbeat_due {
                                emitted += 1;
                                last_hash = Some(dhash);
                                last_emit = Instant::now();
                                if out_tx.send(EdgeToCloudPacket::StreamFrameObservation {
                                    stream_id: stream_id.to_string(),
                                    device_id: device_id.to_string(),
                                    frame_seq: emitted,
                                    captured_at_ms: chrono::Utc::now().timestamp_millis(),
                                    width: w,
                                    height: h,
                                    mime_type: "image/jpeg".to_string(),
                                    image_b64: STANDARD.encode(&jpeg),
                                    dhash_hex: format!("{dhash:016x}"),
                                    changed_bits: diff,
                                    skipped_static_count: skipped_static,
                                    source: source.to_string(),
                                }).is_err() {
                                    return emitted;
                                }
                            } else {
                                skipped_static += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    emitted
}

/// 从连续字节流中切出完整的 JPEG 帧（`0xFF 0xD8 ... 0xFF 0xD9`）。
pub fn drain_mjpeg_frames(buf: &mut Vec<u8>) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    loop {
        let Some(soi) = buf.windows(2).position(|w| w == [0xFF, 0xD8]) else {
            if buf.len() > 2 {
                buf.clear();
            }
            break;
        };
        if soi > 0 {
            buf.drain(0..soi);
        }
        let Some(eoi_rel) = buf[2..].windows(2).position(|w| w == [0xFF, 0xD9]) else {
            break;
        };
        let end = 2 + eoi_rel + 2;
        frames.push(buf[..end].to_vec());
        buf.drain(0..end);
    }
    frames
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pruned_uiautomator_xml_and_redacts_passwords() {
        let xml = r#"<hierarchy rotation="0">
            <node index="0" text="登录" resource-id="com.demo:id/btn_login" class="android.widget.Button" content-desc="立即登录" clickable="true" password="false" bounds="[100,200][500,320]" />
            <node index="1" text="secret123" resource-id="com.demo:id/et_pwd" class="android.widget.EditText" content-desc="" clickable="true" password="true" bounds="[100,400][500,500]" />
        </hierarchy>"#;
        let nodes = parse_uiautomator_xml(xml, 1000, 1000);
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].ref_id, "e1");
        assert_eq!(nodes[0].text, "登录");
        assert_eq!(nodes[0].resource_id, "btn_login");
        assert!((nodes[0].center_x - 0.3).abs() < 0.01);
        assert!((nodes[0].center_y - 0.26).abs() < 0.01);
        assert_eq!(nodes[1].text, "[REDACTED_PASSWORD]");
    }

    #[test]
    fn drains_mjpeg_frames_and_computes_dhash_distance() {
        let mut buf = vec![0x00, 0xFF, 0xD8, 0x01, 0x02, 0xFF, 0xD9, 0xFF, 0xD8, 0x03];
        let frames = drain_mjpeg_frames(&mut buf);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0], vec![0xFF, 0xD8, 0x01, 0x02, 0xFF, 0xD9]);
        assert_eq!(buf, vec![0xFF, 0xD8, 0x03]);
        assert_eq!(hamming_distance(0b1010, 0b1100), 2);
    }
}
