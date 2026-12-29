use std::collections::HashMap;
use std::sync::Mutex;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use shared_protocol::{DevicePrivacyHygienePolicy, EdgeToCloudPacket, ViewportControlAction};

use crate::mobile_driver::PhysicalTarget;

/// 本地设备操控与画面帧执行器契约。
pub trait EdgeDeviceExecutor: Send + Sync {
    fn execute_control(
        &self,
        device_id: &str,
        command: &ViewportControlAction,
    ) -> (bool, String, bool);

    fn execute_hygiene(
        &self,
        device_id: &str,
        policy: &DevicePrivacyHygienePolicy,
        reason: &str,
    ) -> (bool, String);

    fn render_viewport_frame(
        &self,
        device_id: &str,
        caption: Option<&str>,
        privacy_blurred: bool,
    ) -> EdgeToCloudPacket;

    fn remember_device_route(
        &self,
        _device_id: &str,
        _platform: Option<&str>,
        _edge_ref: Option<&str>,
    ) {
    }

    fn resolve_physical_target(&self, _device_id: &str) -> Option<PhysicalTarget> {
        None
    }

    fn read_telemetry(&self, device_id: &str) -> EdgeToCloudPacket {
        EdgeToCloudPacket::TelemetryTick {
            device_id: device_id.to_string(),
            cpu_pct: 12.4,
            mem_mb: 512,
            temp_c: None,
            battery_pct: None,
        }
    }
}

/// 当未连接真实物理设备时的确定性画布回退执行器。
#[derive(Default)]
pub struct DeterministicEdgeExecutor {
    last_action: Mutex<HashMap<String, String>>,
    privacy_blurred: Mutex<HashMap<String, bool>>,
}

impl EdgeDeviceExecutor for DeterministicEdgeExecutor {
    fn execute_control(
        &self,
        device_id: &str,
        command: &ViewportControlAction,
    ) -> (bool, String, bool) {
        let mut blurred = self
            .privacy_blurred
            .lock()
            .ok()
            .and_then(|m| m.get(device_id).copied())
            .unwrap_or(false);

        let summary = match command {
            ViewportControlAction::ManualKey { key } if key == "return_to_allowed_app" => {
                blurred = false;
                if let Ok(mut m) = self.privacy_blurred.lock() {
                    m.insert(device_id.to_string(), false);
                }
                "已切回白名单被测应用，恢复清晰画面".to_string()
            }
            _ if blurred => {
                return (
                    false,
                    "当前处于隐私模糊保护状态，已阻断输入（请先点击返回白名单应用）".to_string(),
                    true,
                );
            }
            ViewportControlAction::ManualPointer {
                kind,
                from_x,
                from_y,
                ..
            } => format!("已执行指针操作 {kind} ({:.2}, {:.2})", from_x, from_y),
            ViewportControlAction::ManualInputText { text, submit, .. } => {
                let len = text.chars().count();
                if *submit {
                    format!("已输入 {len} 个字符并提交")
                } else {
                    format!("已输入 {len} 个字符")
                }
            }
            ViewportControlAction::ManualKey { key } => {
                if key == "simulate_privacy_escape" {
                    blurred = true;
                    if let Ok(mut m) = self.privacy_blurred.lock() {
                        m.insert(device_id.to_string(), true);
                    }
                    "检测到切出白名单应用：已自动开启隐私模糊并锁定输入".to_string()
                } else {
                    format!("已触发硬件按键 {key}")
                }
            }
            ViewportControlAction::NavigateUrl { url, .. } => {
                format!("单标签页导航至 {url}")
            }
            ViewportControlAction::LaunchApp { bundle_name, .. } => {
                format!("已启动应用 {bundle_name}")
            }
            ViewportControlAction::SyncClipboard { text } => {
                format!("已同步剪贴板（{} 字符）", text.chars().count())
            }
            ViewportControlAction::InterruptAi { reason } => {
                format!("已打断自动化步骤（原因：{reason}）")
            }
            ViewportControlAction::ResumeAi { .. } => "已恢复自动化执行".to_string(),
        };

        if let Ok(mut m) = self.last_action.lock() {
            m.insert(device_id.to_string(), summary.clone());
        }
        (true, summary, blurred)
    }

    fn execute_hygiene(
        &self,
        device_id: &str,
        policy: &DevicePrivacyHygienePolicy,
        reason: &str,
    ) -> (bool, String) {
        if let Ok(mut m) = self.privacy_blurred.lock() {
            m.insert(device_id.to_string(), false);
        }
        let mut steps = Vec::new();
        if policy.clear_clipboard_on_release {
            steps.push("clipboard_cleared");
        }
        if policy.force_stop_app_on_release {
            steps.push("app_force_stopped");
        }
        if policy.clear_app_data_on_release {
            steps.push("app_data_cleared");
        }
        (
            true,
            format!("hygiene({}) done for reason={reason}", steps.join(",")),
        )
    }

    fn render_viewport_frame(
        &self,
        device_id: &str,
        caption: Option<&str>,
        privacy_blurred: bool,
    ) -> EdgeToCloudPacket {
        let last = self
            .last_action
            .lock()
            .ok()
            .and_then(|m| m.get(device_id).cloned())
            .unwrap_or_else(|| "设备就绪".to_string());
        let label = caption.unwrap_or(&last);
        let bg = if privacy_blurred { "#334155" } else { "#0f172a" };
        let badge = if privacy_blurred {
            "PRIVACY BLUR ACTIVE"
        } else {
            "LOCAL DEVICE LIVE"
        };
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="480" height="800" viewBox="0 0 480 800"><rect width="480" height="800" fill="{bg}"/><text x="24" y="48" fill="#38bdf8" font-size="16" font-family="sans-serif">{badge}</text><text x="24" y="84" fill="#e2e8f0" font-size="14" font-family="monospace">{device_id}</text><text x="24" y="130" fill="#cbd5e1" font-size="13" font-family="sans-serif">{label}</text></svg>"##
        );
        EdgeToCloudPacket::ViewportFrame {
            device_id: device_id.to_string(),
            width: 480,
            height: 800,
            privacy_blurred,
            mime_type: "image/svg+xml".to_string(),
            frame_b64: STANDARD.encode(svg.as_bytes()),
            caption: Some(label.to_string()),
        }
    }
}
