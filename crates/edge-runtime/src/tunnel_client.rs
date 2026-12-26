use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::discovery::{HardwareDiscovery, RawObservedDevice};
use crate::mobile_driver::PhysicalTarget;
use crate::perception::SkydiveStreamManager;
use crate::webrtc_streamer::WebRtcPeerManager;
use anyhow::{Context, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use shared_protocol::{
    CloudToEdgePacket, DevicePrivacyHygienePolicy, EdgeToCloudPacket, ViewportControlAction,
};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

/// 可插拔边缘指令与画面执行器（默认提供确定性本地画布执行器，真实真机驱动通过同一 Trait 接入）。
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

/// 本地确定性边缘执行器：记录操控状态、执行隐私边界模糊模拟与 SVG 画面帧生成（零本地 AI，纯确定性）。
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
                "已切回白名单被测应用，恢复清晰投屏".to_string()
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
                    "检测到切出白名单应用：边缘端已自动开启隐私模糊并锁定输入".to_string()
                } else {
                    format!("已触发硬件按键 {key}")
                }
            }
            ViewportControlAction::NavigateUrl { url, .. } => {
                format!("单标签页导航至 {url}")
            }
            ViewportControlAction::SyncClipboard { text } => {
                format!("已同步剪贴板（{} 字符）", text.chars().count())
            }
            ViewportControlAction::InterruptAi { reason } => {
                format!("已打断自动化步骤（原因：{reason}）")
            }
            ViewportControlAction::ResumeAi { .. } => "已恢复自动化执行队列".to_string(),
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
        let detail = format!("hygiene_ok:[{}];reason={reason}", steps.join(","));
        if let Ok(mut m) = self.last_action.lock() {
            m.insert(
                device_id.to_string(),
                "已完成租约释放与隐私洗消".to_string(),
            );
        }
        (true, detail)
    }

    fn render_viewport_frame(
        &self,
        device_id: &str,
        caption: Option<&str>,
        privacy_blurred: bool,
    ) -> EdgeToCloudPacket {
        let last = caption
            .map(|s| s.to_string())
            .or_else(|| {
                self.last_action
                    .lock()
                    .ok()
                    .and_then(|m| m.get(device_id).cloned())
            })
            .unwrap_or_else(|| "边缘设备就绪 · 等待指令".to_string());

        let escaped = escape_xml(&last);
        let bg = if privacy_blurred {
            "#1e293b"
        } else {
            "#0f172a"
        };
        let badge = if privacy_blurred {
            "隐私保护模糊中 · 输入已锁定"
        } else {
            "EDGE LIVE STREAM · 实时投屏"
        };
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="390" height="640" viewBox="0 0 390 640">
  <rect width="390" height="640" rx="24" fill="{bg}"/>
  <rect x="20" y="24" width="350" height="44" rx="12" fill="#1e293b" stroke="#334155"/>
  <text x="36" y="51" fill="#38bdf8" font-family="sans-serif" font-size="13" font-weight="600">{badge}</text>
  <rect x="20" y="88" width="350" height="420" rx="16" fill="#0b1220" stroke="#1e293b"/>
  <text x="36" y="132" fill="#94a3b8" font-family="monospace" font-size="12">Device: {dev}</text>
  <text x="36" y="176" fill="#f8fafc" font-family="sans-serif" font-size="15" font-weight="600">AI Workbench 受控投屏画面</text>
  <text x="36" y="216" fill="#cbd5e1" font-family="sans-serif" font-size="13">{escaped}</text>
  <rect x="36" y="260" width="318" height="96" rx="12" fill="#172554" stroke="#2563eb"/>
  <text x="52" y="298" fill="#bfdbfe" font-family="sans-serif" font-size="13">点击画布任意位置可下发归一化坐标点击</text>
  <text x="52" y="326" fill="#93c5fd" font-family="sans-serif" font-size="12">控制权与绑定代由云端实时校验</text>
</svg>"##,
            dev = escape_xml(device_id)
        );
        EdgeToCloudPacket::ViewportFrame {
            device_id: device_id.to_string(),
            width: 390,
            height: 640,
            privacy_blurred,
            mime_type: "image/svg+xml".to_string(),
            frame_b64: STANDARD.encode(svg.as_bytes()),
            caption: Some(last),
        }
    }
}

fn escape_xml(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// 边缘隧道客户端配置。
#[derive(Debug, Clone)]
pub struct EdgeTunnelConfig {
    pub gateway_ws_url: String,
    pub edge_token: String,
    pub hostname: String,
    pub app_version: String,
    pub resume_from_cloud_seq: Option<u64>,
    /// 可选：api-orchestrator 基础地址；配置后在收到 Welcome 时自动上报本地 `InventorySnapshot`。
    pub api_base_url: Option<String>,
}

/// 边缘隧道连接运行摘要（便于测试与桌面状态栏观测）。
#[derive(Debug, Clone, Default)]
pub struct EdgeTunnelRunSummary {
    pub agent_id: Option<String>,
    pub connection_epoch: i64,
    pub resumed_count: usize,
    pub last_acked_seq: u64,
    pub executed_call_uids: Vec<String>,
    pub hygiene_leases_acked: Vec<String>,
    pub revoked_reason: Option<String>,
}

/// 建立一条出站反向 WSS 隧道连接并持续处理控制、洗消与投屏报文，直至收到 `shutdown` 或服务端吊销。
pub async fn run_edge_tunnel_session(
    cfg: EdgeTunnelConfig,
    executor: Arc<dyn EdgeDeviceExecutor>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<EdgeTunnelRunSummary> {
    let url = format!(
        "{}/ws/edge/tunnel",
        cfg.gateway_ws_url.trim_end_matches('/')
    );
    let mut request = url
        .into_client_request()
        .context("build edge tunnel websocket request")?;
    request.headers_mut().insert(
        "x-edge-token",
        HeaderValue::from_str(cfg.edge_token.trim()).context("invalid edge token header")?,
    );

    let (ws_stream, _) = tokio_tungstenite::connect_async(request)
        .await
        .context("connect to tunnel-gateway")?;
    let (mut sink, mut stream) = ws_stream.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<EdgeToCloudPacket>();
    let webrtc_mgr = Arc::new(WebRtcPeerManager::default());
    let skydive_mgr = Arc::new(SkydiveStreamManager::default());
    let inventory_seq = Arc::new(AtomicI64::new(1));

    let hello = EdgeToCloudPacket::Hello {
        resume_from_cloud_seq: cfg.resume_from_cloud_seq,
        app_version: cfg.app_version.clone(),
        hostname: cfg.hostname.clone(),
    };
    sink.send(Message::Text(serde_json::to_string(&hello)?.into()))
        .await
        .context("send Hello packet")?;

    let mut summary = EdgeTunnelRunSummary {
        last_acked_seq: cfg.resume_from_cloud_seq.unwrap_or(0),
        ..Default::default()
    };
    let mut seen_call_uids: HashSet<String> = HashSet::new();
    let mut max_binding_gen: HashMap<String, i64> = HashMap::new();
    let mut hb_interval = tokio::time::interval(Duration::from_secs(10));
    let mut hotplug_interval = tokio::time::interval(Duration::from_secs(6));
    hotplug_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let last_inventory_fingerprint = Arc::new(tokio::sync::Mutex::new(String::new()));

    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    let _ = sink.send(Message::Close(None)).await;
                    break;
                }
            }
            Some(outbound) = out_rx.recv() => {
                if let Ok(raw) = serde_json::to_string(&outbound) {
                    if sink.send(Message::Text(raw.into())).await.is_err() {
                        break;
                    }
                }
            }
            _ = hb_interval.tick() => {
                let hb = EdgeToCloudPacket::Heartbeat {
                    sent_at_ms: chrono::Utc::now().timestamp_millis(),
                };
                if let Ok(txt) = serde_json::to_string(&hb) {
                    if sink.send(Message::Text(txt.into())).await.is_err() {
                        break;
                    }
                }
            }
            _ = hotplug_interval.tick(), if summary.connection_epoch > 0 && cfg.api_base_url.is_some() => {
                let conn_epoch = summary.connection_epoch;
                let api_url = cfg.api_base_url.clone().unwrap_or_default();
                let tok = cfg.edge_token.clone();
                let seq_counter = Arc::clone(&inventory_seq);
                let fp_guard = Arc::clone(&last_inventory_fingerprint);
                tokio::spawn(async move {
                    let raws = tokio::task::spawn_blocking(|| {
                        let mut disc = HardwareDiscovery::default();
                        disc.scan_raw_observations()
                    })
                    .await
                    .unwrap_or_default();
                    let fp = inventory_fingerprint(&raws);
                    let changed = {
                        let mut guard = fp_guard.lock().await;
                        if *guard == fp {
                            false
                        } else {
                            *guard = fp;
                            true
                        }
                    };
                    if changed {
                        let seq = seq_counter.fetch_add(1, Ordering::SeqCst);
                        if let Err(err) = push_inventory_snapshot(&api_url, &tok, conn_epoch, seq, &raws).await {
                            warn!(error = %err, "failed to push hot-plug edge inventory snapshot");
                        }
                    }
                });
            }
            next_msg = stream.next() => {
                let Some(Ok(msg)) = next_msg else {
                    break;
                };
                match msg {
                    Message::Text(txt) => {
                        let Ok(pkt) = serde_json::from_str::<CloudToEdgePacket>(&txt) else {
                            debug!("ignored unknown packet from tunnel-gateway");
                            continue;
                        };
                        match pkt {
                            CloudToEdgePacket::Welcome { agent_id, connection_epoch, resumed_count } => {
                                info!(agent_id = %agent_id, connection_epoch, resumed_count, "edge tunnel welcomed");
                                summary.agent_id = Some(agent_id);
                                summary.connection_epoch = connection_epoch;
                                summary.resumed_count = resumed_count;
                                if let Some(ref api_base) = cfg.api_base_url {
                                    let api_url = api_base.clone();
                                    let tok = cfg.edge_token.clone();
                                    let seq = inventory_seq.fetch_add(1, Ordering::SeqCst);
                                    let fp_guard = Arc::clone(&last_inventory_fingerprint);
                                    tokio::spawn(async move {
                                        let raws = tokio::task::spawn_blocking(|| {
                                            let mut disc = HardwareDiscovery::default();
                                            disc.scan_raw_observations()
                                        })
                                        .await
                                        .unwrap_or_default();
                                        let fp = inventory_fingerprint(&raws);
                                        if let Err(err) = push_inventory_snapshot(&api_url, &tok, connection_epoch, seq, &raws).await {
                                            warn!(error = %err, "failed to push initial edge inventory snapshot");
                                        } else {
                                            *fp_guard.lock().await = fp;
                                        }
                                    });
                                }
                            }
                            CloudToEdgePacket::RequestInventoryScan { request_id } => {
                                let conn_epoch = summary.connection_epoch.max(1);
                                let seq = inventory_seq.fetch_add(1, Ordering::SeqCst);
                                let tx_ack = out_tx.clone();
                                let api_opt = cfg.api_base_url.clone();
                                let tok = cfg.edge_token.clone();
                                let fp_guard = Arc::clone(&last_inventory_fingerprint);
                                tokio::spawn(async move {
                                    let raws = tokio::task::spawn_blocking(|| {
                                        let mut disc = HardwareDiscovery::default();
                                        disc.scan_raw_observations()
                                    })
                                    .await
                                    .unwrap_or_default();
                                    let count = raws.len();
                                    let fp = inventory_fingerprint(&raws);
                                    if let Some(api_url) = api_opt {
                                        if let Err(err) = push_inventory_snapshot(&api_url, &tok, conn_epoch, seq, &raws).await {
                                            warn!(error = %err, "failed pushing active scan inventory snapshot");
                                        } else {
                                            *fp_guard.lock().await = fp;
                                        }
                                    }
                                    let _ = tx_ack.send(EdgeToCloudPacket::InventoryScanAck {
                                        request_id,
                                        device_count: count,
                                    });
                                });
                            }
                            CloudToEdgePacket::Ping { .. } | CloudToEdgePacket::Ack { .. } => {}
                            CloudToEdgePacket::SessionRevoked { reason } => {
                                warn!(reason = %reason, "edge tunnel revoked by cloud");
                                summary.revoked_reason = Some(reason);
                                break;
                            }
                            CloudToEdgePacket::ViewportSubscribe {
                                device_id,
                                active_viewers,
                                platform,
                                edge_ref,
                            } => {
                                executor.remember_device_route(
                                    &device_id,
                                    platform.as_deref(),
                                    edge_ref.as_deref(),
                                );
                                if active_viewers > 0 {
                                    let exec_clone = Arc::clone(&executor);
                                    let dev_clone = device_id.clone();
                                    let (frame, tick) = tokio::task::spawn_blocking(move || {
                                        let frame = exec_clone.render_viewport_frame(&dev_clone, None, false);
                                        let tick = exec_clone.read_telemetry(&dev_clone);
                                        (frame, tick)
                                    })
                                    .await
                                    .unwrap_or_else(|_| {
                                        (
                                            executor.render_viewport_frame(&device_id, None, false),
                                            executor.read_telemetry(&device_id),
                                        )
                                    });
                                    let _ = out_tx.send(frame);
                                    let _ = out_tx.send(tick);
                                }
                            }
                            CloudToEdgePacket::WebRtcSignal {
                                device_id,
                                session_id,
                                signal,
                                platform,
                                edge_ref,
                            } => {
                                executor.remember_device_route(
                                    &device_id,
                                    platform.as_deref(),
                                    edge_ref.as_deref(),
                                );
                                let mgr = Arc::clone(&webrtc_mgr);
                                let tx = out_tx.clone();
                                let phys = executor.resolve_physical_target(&device_id);
                                tokio::spawn(async move {
                                    if let Err(err) = mgr.handle_signal(&device_id, &session_id, &signal, phys, tx).await {
                                        warn!(device_id = %device_id, error = %err, "webrtc signal handling failed");
                                    }
                                });
                            }
                            CloudToEdgePacket::ControlCommand {
                                seq_id,
                                call_uid,
                                device_id,
                                binding_generation,
                                command,
                                platform,
                                edge_ref,
                                ..
                            } => {
                                executor.remember_device_route(
                                    &device_id,
                                    platform.as_deref(),
                                    edge_ref.as_deref(),
                                );
                                if seq_id > summary.last_acked_seq {
                                    summary.last_acked_seq = seq_id;
                                }
                                let _ = out_tx.send(EdgeToCloudPacket::Ack { seq_id });

                                // 本地 binding_generation 栅栏防旧代指令
                                let cur_max = max_binding_gen.get(&device_id).copied().unwrap_or(0);
                                if binding_generation < cur_max {
                                    let _ = out_tx.send(EdgeToCloudPacket::CommandReceipt {
                                        call_uid,
                                        device_id,
                                        ok: false,
                                        summary: "stale binding_generation rejected by edge".to_string(),
                                        privacy_blurred: false,
                                    });
                                    continue;
                                }
                                max_binding_gen.insert(device_id.clone(), binding_generation);

                                // call_uid 本地幂等防重复执行
                                if !seen_call_uids.insert(call_uid.clone()) {
                                    let _ = out_tx.send(EdgeToCloudPacket::CommandReceipt {
                                        call_uid,
                                        device_id,
                                        ok: true,
                                        summary: "idempotent duplicate call_uid skipped".to_string(),
                                        privacy_blurred: false,
                                    });
                                    continue;
                                }

                                summary.executed_call_uids.push(call_uid.clone());
                                let exec_clone = Arc::clone(&executor);
                                let dev_clone = device_id.clone();
                                let cmd_clone = command.clone();
                                let (ok, msg, blurred) = tokio::task::spawn_blocking(move || {
                                    exec_clone.execute_control(&dev_clone, &cmd_clone)
                                })
                                .await
                                .unwrap_or((false, "edge control task panicked".to_string(), false));

                                let _ = out_tx.send(EdgeToCloudPacket::CommandReceipt {
                                    call_uid,
                                    device_id: device_id.clone(),
                                    ok,
                                    summary: msg.clone(),
                                    privacy_blurred: blurred,
                                });
                                let exec_frame = Arc::clone(&executor);
                                let dev_frame = device_id.clone();
                                let msg_frame = msg.clone();
                                let tx_frame = out_tx.clone();
                                tokio::spawn(async move {
                                    if let Ok(frame) = tokio::task::spawn_blocking(move || {
                                        exec_frame.render_viewport_frame(&dev_frame, Some(&msg_frame), blurred)
                                    })
                                    .await
                                    {
                                        let _ = tx_frame.send(frame);
                                    }
                                });
                            }
                            CloudToEdgePacket::CaptureObservation {
                                request_id,
                                device_id,
                                mode,
                                include_ui_tree,
                                max_width,
                                platform,
                                edge_ref,
                            } => {
                                executor.remember_device_route(
                                    &device_id,
                                    platform.as_deref(),
                                    edge_ref.as_deref(),
                                );
                                let target = executor.resolve_physical_target(&device_id);
                                let tx_obs = out_tx.clone();
                                tokio::spawn(async move {
                                    let req_id = request_id.clone();
                                    let dev_id = device_id.clone();
                                    let pkt = tokio::task::spawn_blocking(move || {
                                        crate::perception::capture_observation(
                                            &req_id,
                                            &dev_id,
                                            target,
                                            &mode,
                                            include_ui_tree,
                                            max_width,
                                        )
                                    })
                                    .await
                                    .unwrap_or_else(|_| EdgeToCloudPacket::ObservationResult {
                                        request_id,
                                        device_id,
                                        ok: false,
                                        width: 0,
                                        height: 0,
                                        mime_type: "image/jpeg".to_string(),
                                        image_b64: String::new(),
                                        dhash_hex: String::new(),
                                        ui_tree: Vec::new(),
                                        error: Some("edge observation worker panicked".to_string()),
                                    });
                                    let _ = tx_obs.send(pkt);
                                });
                            }
                            CloudToEdgePacket::StreamObservationControl {
                                stream_id,
                                device_id,
                                active,
                                target_fps,
                                dhash_threshold,
                                max_width,
                                platform,
                                edge_ref,
                            } => {
                                executor.remember_device_route(
                                    &device_id,
                                    platform.as_deref(),
                                    edge_ref.as_deref(),
                                );
                                let target = executor.resolve_physical_target(&device_id);
                                let mgr = Arc::clone(&skydive_mgr);
                                let tx_stream = out_tx.clone();
                                tokio::spawn(async move {
                                    mgr.handle_control(
                                        &stream_id,
                                        &device_id,
                                        active,
                                        target_fps,
                                        dhash_threshold,
                                        max_width,
                                        target,
                                        tx_stream,
                                    )
                                    .await;
                                });
                            }
                            CloudToEdgePacket::ReleaseAndHygiene {
                                seq_id,
                                lease_id,
                                device_id,
                                binding_generation,
                                privacy_policy,
                                reason,
                                platform,
                                edge_ref,
                            } => {
                                executor.remember_device_route(
                                    &device_id,
                                    platform.as_deref(),
                                    edge_ref.as_deref(),
                                );
                                if seq_id > summary.last_acked_seq {
                                    summary.last_acked_seq = seq_id;
                                }
                                let _ = out_tx.send(EdgeToCloudPacket::Ack { seq_id });
                                let exec_clone = Arc::clone(&executor);
                                let dev_clone = device_id.clone();
                                let (ok, detail) = tokio::task::spawn_blocking(move || {
                                    exec_clone.execute_hygiene(&dev_clone, &privacy_policy, &reason)
                                })
                                .await
                                .unwrap_or((false, "hygiene task failed".to_string()));
                                summary.hygiene_leases_acked.push(lease_id.clone());
                                let _ = out_tx.send(EdgeToCloudPacket::HygieneReceipt {
                                    lease_id,
                                    device_id: device_id.clone(),
                                    binding_generation,
                                    ok,
                                    detail,
                                });
                            }
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }

    webrtc_mgr.close_all().await;
    skydive_mgr.stop_all().await;
    Ok(summary)
}

fn inventory_fingerprint(devices: &[RawObservedDevice]) -> String {
    let mut parts: Vec<String> = devices
        .iter()
        .map(|d| {
            format!(
                "{}|{:?}|{}|{}",
                d.edge_ref,
                d.readiness,
                d.display_name,
                d.os_version.as_deref().unwrap_or("")
            )
        })
        .collect();
    parts.sort();
    parts.join(";;")
}

async fn push_inventory_snapshot(
    api_base_url: &str,
    edge_token: &str,
    connection_epoch: i64,
    inventory_seq: i64,
    devices: &[RawObservedDevice],
) -> Result<()> {
    let payload = serde_json::json!({
        "connection_epoch": connection_epoch,
        "inventory_seq": inventory_seq,
        "devices": devices.iter().map(|d| {
            let readiness = match d.readiness {
                shared_protocol::DeviceReadiness::Ready => "ready",
                shared_protocol::DeviceReadiness::NeedsAuthorization => "needs_authorization",
                shared_protocol::DeviceReadiness::Unavailable => "unavailable",
            };
            serde_json::json!({
                "edge_ref": d.edge_ref,
                "attach_session_id": d.attach_session_id,
                "platform": d.platform,
                "identity_kind": d.identity_kind,
                "identity_value": d.identity_value,
                "display_name": d.display_name,
                "os_version": d.os_version,
                "readiness": readiness,
                "capabilities": d.capabilities,
            })
        }).collect::<Vec<_>>()
    });
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    let url = format!(
        "{}/api/v1/edge/inventory/snapshot",
        api_base_url.trim_end_matches('/')
    );
    let resp = client
        .post(&url)
        .header("X-Edge-Token", edge_token)
        .json(&payload)
        .send()
        .await?;
    if !resp.status().is_success() {
        anyhow::bail!("inventory snapshot returned HTTP {}", resp.status());
    }
    info!(
        connection_epoch,
        device_count = devices.len(),
        "pushed local hardware inventory snapshot to cloud"
    );
    Ok(())
}
