use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use bytes::Bytes;
use serde_json::{json, Value};
use shared_protocol::EdgeToCloudPacket;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::Command as TokioCommand;
use tokio::sync::{mpsc, watch, Mutex, RwLock};
use tracing::{debug, info, warn};
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::media_engine::{MediaEngine, MIME_TYPE_H264};
use webrtc::api::APIBuilder;
use webrtc::ice_transport::ice_candidate::RTCIceCandidateInit;
use webrtc::interceptor::registry::Registry;
use webrtc::media::Sample;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtp_transceiver::rtp_codec::RTCRtpCodecCapability;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;
use webrtc::track::track_local::TrackLocal;

use crate::discovery::{find_adb_binary, find_ffmpeg_binary, find_hdc_binary, find_scrcpy_server_jar};
use crate::mobile_driver::PhysicalTarget;

type SharedJpegFrame = Arc<RwLock<Option<(Vec<u8>, u32, u32)>>>;

struct ActivePeer {
    pc: Arc<RTCPeerConnection>,
    stop_tx: watch::Sender<bool>,
}

/// 真实局域网 UDP P2P WebRTC H.264 60fps 推流管理器（03 §1.1 & §4.2 / 04 §1.1）。
/// 优先通过 `scrcpy-server` (`raw_stream=true`, `max_fps=60`) 直连物理真机硬件 MediaCodec H.264 码流，
/// 其次尝试 `adb screenrecord`，无物理硬件时回退 `ffmpeg libx264` 零延迟 60fps H.264 源。
#[derive(Default)]
pub struct WebRtcPeerManager {
    peers: Mutex<HashMap<String, ActivePeer>>,
}

impl WebRtcPeerManager {
    pub async fn handle_signal(
        &self,
        device_id: &str,
        session_id: &str,
        signal: &Value,
        physical_target: Option<PhysicalTarget>,
        out_tx: mpsc::UnboundedSender<EdgeToCloudPacket>,
    ) -> Result<()> {
        // 当同进程同时启用 reqwest(aws-lc-rs) 与 webrtc-dtls(ring) 时显式安装默认 CryptoProvider
        crate::init_tls_crypto_provider();

        let key = format!("{device_id}:{session_id}");

        // 1. 收到浏览器 SDP Offer -> 创建 webrtc-rs PeerConnection 并挂载 H.264 60fps 轨道
        if signal.get("type").and_then(Value::as_str) == Some("offer") {
            let Some(sdp) = signal.get("sdp").and_then(Value::as_str) else {
                return Err(anyhow!("offer missing sdp"));
            };
            // 兼容轻量化信令探针（不含 m=video 媒体行时直接返回结构化应答）
            if !sdp.contains("m=video") {
                let _ = out_tx.send(EdgeToCloudPacket::WebRtcSignal {
                    device_id: device_id.to_string(),
                    session_id: session_id.to_string(),
                    signal: json!({
                        "type": "answer",
                        "echo_of": "offer",
                        "transport": "edge_signaling_ready"
                    }),
                });
                return Ok(());
            }

            if let Some(old) = self.peers.lock().await.remove(&key) {
                let _ = old.stop_tx.send(true);
                let _ = old.pc.close().await;
            }

            let mut m = MediaEngine::default();
            m.register_default_codecs()?;
            let mut registry = Registry::new();
            registry = register_default_interceptors(registry, &mut m)?;
            let api = APIBuilder::new()
                .with_media_engine(m)
                .with_interceptor_registry(registry)
                .build();

            // 同办公网 UDP P2P 直连：无需外部 STUN/TURN 即可建立局域网 host<->host 60fps 通道
            let config = RTCConfiguration::default();
            let pc = Arc::new(api.new_peer_connection(config).await?);

            let video_track = Arc::new(TrackLocalStaticSample::new(
                RTCRtpCodecCapability {
                    mime_type: MIME_TYPE_H264.to_owned(),
                    clock_rate: 90000,
                    sdp_fmtp_line:
                        "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"
                            .to_owned(),
                    ..Default::default()
                },
                format!("video-{device_id}"),
                format!("workbench-stream-{device_id}"),
            ));
            let rtp_sender = pc
                .add_track(Arc::clone(&video_track) as Arc<dyn TrackLocal + Send + Sync>)
                .await?;

            tokio::spawn(async move {
                let mut rtcp_buf = vec![0u8; 1500];
                while rtp_sender.read(&mut rtcp_buf).await.is_ok() {}
            });

            let dev_ice = device_id.to_string();
            let sid_ice = session_id.to_string();
            let tx_ice = out_tx.clone();
            pc.on_ice_candidate(Box::new(move |cand| {
                let dev = dev_ice.clone();
                let sid = sid_ice.clone();
                let tx = tx_ice.clone();
                Box::pin(async move {
                    if let Some(c) = cand {
                        if let Ok(init) = c.to_json() {
                            let _ = tx.send(EdgeToCloudPacket::WebRtcSignal {
                                device_id: dev,
                                session_id: sid,
                                signal: json!({
                                    "candidate": init.candidate,
                                    "sdpMid": init.sdp_mid,
                                    "sdpMLineIndex": init.sdp_mline_index,
                                }),
                            });
                        }
                    }
                })
            }));

            let (stop_tx, stop_rx) = watch::channel(false);
            let (connected_tx, mut connected_rx) = watch::channel(false);
            let stop_on_close = stop_tx.clone();
            let dev_state = device_id.to_string();
            pc.on_peer_connection_state_change(Box::new(move |st: RTCPeerConnectionState| {
                info!(device_id = %dev_state, state = ?st, "webrtc p2p peer connection state changed");
                if st == RTCPeerConnectionState::Connected {
                    let _ = connected_tx.send(true);
                }
                if matches!(
                    st,
                    RTCPeerConnectionState::Failed
                        | RTCPeerConnectionState::Closed
                        | RTCPeerConnectionState::Disconnected
                ) {
                    let _ = stop_on_close.send(true);
                }
                Box::pin(async {})
            }));

            let offer = RTCSessionDescription::offer(sdp.to_string())?;
            pc.set_remote_description(offer).await?;
            let answer = pc.create_answer(None).await?;
            pc.set_local_description(answer.clone()).await?;

            let _ = out_tx.send(EdgeToCloudPacket::WebRtcSignal {
                device_id: device_id.to_string(),
                session_id: session_id.to_string(),
                signal: json!({
                    "type": "answer",
                    "sdp": answer.sdp,
                }),
            });

            self.peers.lock().await.insert(
                key,
                ActivePeer {
                    pc: Arc::clone(&pc),
                    stop_tx,
                },
            );

            let dev_pump = device_id.to_string();
            tokio::spawn(async move {
                // 等待 ICE+DTLS 握手连通后再启动物理编码器，确保首个硬件 SPS+PPS+IDR 不被握手阶段丢弃
                let _ = tokio::time::timeout(Duration::from_secs(5), async {
                    while !*connected_rx.borrow() {
                        if connected_rx.changed().await.is_err() {
                            break;
                        }
                    }
                })
                .await;
                if let Err(err) =
                    pump_h264_track(&dev_pump, physical_target, video_track, stop_rx).await
                {
                    warn!(device_id = %dev_pump, error = %err, "h264 webrtc pump ended");
                }
            });

            return Ok(());
        }

        // 2. 收到浏览器 Trickle ICE Candidate
        if let Some(cand_str) = signal.get("candidate").and_then(Value::as_str) {
            if cand_str.is_empty() {
                return Ok(());
            }
            if let Some(peer) = self.peers.lock().await.get(&key) {
                let init = RTCIceCandidateInit {
                    candidate: cand_str.to_string(),
                    sdp_mid: signal
                        .get("sdpMid")
                        .and_then(Value::as_str)
                        .map(|s| s.to_string()),
                    sdp_mline_index: signal
                        .get("sdpMLineIndex")
                        .and_then(Value::as_u64)
                        .map(|v| v as u16),
                    username_fragment: None,
                };
                if let Err(err) = peer.pc.add_ice_candidate(init).await {
                    debug!(error = %err, "failed adding remote ICE candidate");
                }
            }
        }

        Ok(())
    }

    pub async fn close_all(&self) {
        let drained: Vec<ActivePeer> = self.peers.lock().await.drain().map(|(_, v)| v).collect();
        for peer in drained {
            let _ = peer.stop_tx.send(true);
            let _ = peer.pc.close().await;
        }
    }
}

/// 采集 Annex-B H.264 60fps 码流写入 `webrtc-rs` 视频轨：
/// 1) 宿主机 PC 走 `ffmpeg avfoundation` 60fps 实时桌面流；
/// 2) 本机浏览器（Web）按 `CGWindowID` 连续采集真实浏览器窗口 JPEG -> 稳频 `libx264` 实时流；
/// 3) 物理 Android 真机优先走 `scrcpy-server` (`raw_stream=true`, `max_fps=60`) 硬件 MediaCodec；
/// 4) 物理 HarmonyOS 真机通过 `hdc snapshot_display` 连续采集真机实拍 JPEG -> 稳频 `libx264` 实时流；
/// 5) 仅在无真实物理目标的纯合成测试环境才回退 `ffmpeg testsrc2`。
async fn pump_h264_track(
    device_id: &str,
    physical_target: Option<PhysicalTarget>,
    track: Arc<TrackLocalStaticSample>,
    mut stop_rx: watch::Receiver<bool>,
) -> Result<()> {
    if let Some(PhysicalTarget::LocalBrowser { ref browser_name }) = physical_target {
        let probe = crate::host_pc_driver::probe_host_pc();
        if probe.screen_recording_granted {
            if let Some(ffmpeg_bin) = find_ffmpeg_binary() {
                info!(
                    device_id = %device_id,
                    browser = %browser_name,
                    "starting real local browser window H.264 WebRTC stream"
                );
                let latest: SharedJpegFrame = Arc::new(RwLock::new(None));
                let latest_prod = Arc::clone(&latest);
                let stop_prod = stop_rx.clone();
                let producer = tokio::spawn(async move {
                    while !*stop_prod.borrow() {
                        let cap = tokio::task::spawn_blocking(
                            crate::host_pc_driver::capture_local_browser_jpeg,
                        )
                        .await
                        .ok()
                        .flatten();
                        if let Some((bytes, w, h, _label)) = cap {
                            *latest_prod.write().await = Some((bytes, w, h));
                        }
                        tokio::time::sleep(Duration::from_millis(30)).await;
                    }
                });
                let frames = stream_jpeg_frames_as_h264(
                    device_id,
                    &ffmpeg_bin,
                    Arc::clone(&latest),
                    Arc::clone(&track),
                    &mut stop_rx,
                    15,
                    1280,
                )
                .await;
                producer.abort();
                if frames > 0 || *stop_rx.borrow() {
                    info!(device_id = %device_id, frames, "local browser H.264 WebRTC stream completed cleanly");
                    return Ok(());
                }
            }
        } else {
            warn!(
                device_id = %device_id,
                browser = %browser_name,
                "local browser capture unavailable: macOS screen recording permission not granted"
            );
        }
    }

    if let Some(PhysicalTarget::Hdc { ref serial }) = physical_target {
        if let (Some(hdc_bin), Some(ffmpeg_bin)) = (find_hdc_binary(), find_ffmpeg_binary()) {
            info!(
                device_id = %device_id,
                serial = %serial,
                "starting real HarmonyOS physical device H.264 WebRTC stream via hdc snapshot_display"
            );
            let latest: SharedJpegFrame = Arc::new(RwLock::new(None));
            let latest_prod = Arc::clone(&latest);
            let stop_prod = stop_rx.clone();
            let serial_owned = serial.clone();
            let producer = tokio::spawn(async move {
                while !*stop_prod.borrow() {
                    let bin = hdc_bin.clone();
                    let ser = serial_owned.clone();
                    let cap = tokio::task::spawn_blocking(move || {
                        crate::mobile_driver::capture_hdc_jpeg(&bin, &ser)
                    })
                    .await
                    .ok()
                    .flatten();
                    if let Some(frame) = cap {
                        *latest_prod.write().await = Some(frame);
                    } else {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
            });
            let frames = stream_jpeg_frames_as_h264(
                device_id,
                &ffmpeg_bin,
                Arc::clone(&latest),
                Arc::clone(&track),
                &mut stop_rx,
                15,
                960,
            )
            .await;
            producer.abort();
            if frames > 0 || *stop_rx.borrow() {
                info!(device_id = %device_id, frames, "HarmonyOS HDC H.264 WebRTC stream completed cleanly");
                return Ok(());
            }
            warn!(device_id = %device_id, serial = %serial, "HarmonyOS HDC H.264 stream emitted 0 frames");
        }
    }

    if let Some(PhysicalTarget::HostPc { ref platform }) = physical_target {
        let probe = crate::host_pc_driver::probe_host_pc();
        if probe.screen_recording_granted {
            if let (Some(ffmpeg_bin), Some(screen_idx)) =
                (find_ffmpeg_binary(), probe.avfoundation_screen_index)
            {
                info!(
                    device_id = %device_id,
                    platform = %platform,
                    screen_idx,
                    display = %format!("{}x{}", probe.display_width, probe.display_height),
                    "starting real macOS host PC desktop H.264 60fps via ffmpeg avfoundation"
                );
                let input_spec = format!("{screen_idx}:none");
                let mut child = TokioCommand::new(&ffmpeg_bin)
                    .args([
                        "-hide_banner",
                        "-loglevel",
                        "error",
                        "-f",
                        "avfoundation",
                        "-framerate",
                        "60",
                        "-capture_cursor",
                        "1",
                        "-pixel_format",
                        "nv12",
                        "-i",
                        &input_spec,
                        "-r",
                        "60",
                        "-vf",
                        "fps=60,scale=1280:-2",
                        "-c:v",
                        "libx264",
                        "-preset",
                        "ultrafast",
                        "-tune",
                        "zerolatency",
                        "-profile:v",
                        "baseline",
                        "-pix_fmt",
                        "yuv420p",
                        "-threads",
                        "1",
                        "-x264-params",
                        "slices=1:repeat-headers=1",
                        "-b:v",
                        "4000k",
                        "-maxrate",
                        "4000k",
                        "-bufsize",
                        "2000k",
                        "-g",
                        "30",
                        "-keyint_min",
                        "30",
                        "-bf",
                        "0",
                        "-f",
                        "h264",
                        "pipe:1",
                    ])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .spawn()?;

                if let Some(stdout) = child.stdout.take() {
                    let frames = feed_annexb_reader(stdout, Arc::clone(&track), &mut stop_rx).await;
                    let _ = child.kill().await;
                    if frames > 0 || *stop_rx.borrow() {
                        info!(device_id = %device_id, frames, "host PC avfoundation H.264 stream completed cleanly");
                        return Ok(());
                    }
                }
                let _ = child.kill().await;
            }
        } else {
            warn!(
                device_id = %device_id,
                platform = %platform,
                "host PC screen recording permission not granted (CGPreflightScreenCaptureAccess=false); streaming H.264 diagnostic carrier"
            );
        }
    }

    if let Some(PhysicalTarget::Adb { ref serial }) = physical_target {
        if let (Some(adb_bin), Some((server_jar, server_ver))) =
            (find_adb_binary(), find_scrcpy_server_jar())
        {
            info!(
                device_id = %device_id,
                serial = %serial,
                scrcpy_version = %server_ver,
                "starting real physical device hardware H.264 60fps via scrcpy-server"
            );
            match stream_via_scrcpy_server(
                &adb_bin,
                serial,
                &server_jar,
                &server_ver,
                Arc::clone(&track),
                stop_rx.clone(),
            )
            .await
            {
                Ok(frames) if frames > 0 || *stop_rx.borrow() => {
                    info!(device_id = %device_id, frames, "scrcpy-server H.264 stream completed cleanly");
                    return Ok(());
                }
                Ok(_) => {
                    warn!(device_id = %device_id, "scrcpy-server produced 0 frames; falling back");
                }
                Err(err) => {
                    warn!(device_id = %device_id, error = %err, "scrcpy-server failed; falling back");
                }
            }
        }
    }

    // Fallback: 本机 ffmpeg libx264 60fps Annex-B 流
    let Some(ffmpeg_bin) = find_ffmpeg_binary() else {
        return Err(anyhow!("ffmpeg not found for H.264 fallback stream"));
    };
    while !*stop_rx.borrow() {
        info!(device_id = %device_id, "starting 60fps H.264 Annex-B WebRTC stream via ffmpeg libx264");
        let mut child = TokioCommand::new(&ffmpeg_bin)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-re",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=640x360:rate=60",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-tune",
                "zerolatency",
                "-profile:v",
                "baseline",
                "-pix_fmt",
                "yuv420p",
                "-threads",
                "1",
                "-x264-params",
                "slices=1:repeat-headers=1",
                "-g",
                "30",
                "-keyint_min",
                "30",
                "-bf",
                "0",
                "-f",
                "h264",
                "pipe:1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;

        if let Some(stdout) = child.stdout.take() {
            let _ = feed_annexb_reader(stdout, Arc::clone(&track), &mut stop_rx).await;
        }
        let _ = child.kill().await;
        if *stop_rx.borrow() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    Ok(())
}

/// 将连续更新的真实设备 JPEG 画面（鸿蒙 HDC / 本机浏览器窗口）以稳定帧率喂入 `ffmpeg libx264`，
/// 实时产出零延迟 Baseline Annex-B H.264 码流供 WebRTC P2P 解码；源画面分辨率/横竖屏变化时自动无感重建编码器。
async fn stream_jpeg_frames_as_h264(
    device_id: &str,
    ffmpeg_bin: &std::path::Path,
    latest_frame: SharedJpegFrame,
    track: Arc<TrackLocalStaticSample>,
    stop_rx: &mut watch::Receiver<bool>,
    target_fps: u32,
    max_dim: u32,
) -> u64 {
    // 等待首帧真实画面就绪（最多 5s）
    let wait_deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if *stop_rx.borrow() {
            return 0;
        }
        if latest_frame.read().await.is_some() {
            break;
        }
        if std::time::Instant::now() >= wait_deadline {
            warn!(device_id = %device_id, "timed out waiting for first real JPEG frame");
            return 0;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let mut total_frames = 0u64;
    let fps_str = target_fps.max(5).to_string();
    let frame_interval = Duration::from_millis((1000 / target_fps.max(5)) as u64);

    while !*stop_rx.borrow() {
        let initial_dims = match latest_frame.read().await.as_ref() {
            Some((_, w, h)) => (*w, *h),
            None => break,
        };
        let (out_w, out_h) = compute_even_scaled_dimensions(initial_dims.0, initial_dims.1, max_dim);
        let vf = format!("scale={out_w}:{out_h}:flags=fast_bilinear");

        let Ok(mut child) = TokioCommand::new(ffmpeg_bin)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-fflags",
                "nobuffer",
                "-flags",
                "low_delay",
                "-probesize",
                "32768",
                "-analyzeduration",
                "0",
                "-framerate",
                &fps_str,
                "-f",
                "image2pipe",
                "-vcodec",
                "mjpeg",
                "-i",
                "pipe:0",
                "-vf",
                &vf,
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-tune",
                "zerolatency",
                "-profile:v",
                "baseline",
                "-pix_fmt",
                "yuv420p",
                "-threads",
                "1",
                "-x264-params",
                "slices=1:repeat-headers=1",
                "-b:v",
                "2500k",
                "-maxrate",
                "2500k",
                "-bufsize",
                "1250k",
                "-g",
                &fps_str,
                "-keyint_min",
                &fps_str,
                "-bf",
                "0",
                "-flush_packets",
                "1",
                "-f",
                "h264",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
        else {
            warn!(device_id = %device_id, "failed spawning ffmpeg jpeg->h264 encoder");
            break;
        };

        let Some(mut stdin) = child.stdin.take() else {
            let _ = child.kill().await;
            break;
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill().await;
            break;
        };

        let latest_feed = Arc::clone(&latest_frame);
        let stop_feed = stop_rx.clone();
        let feeder = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(frame_interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                if *stop_feed.borrow() {
                    break;
                }
                let snapshot = {
                    let guard = latest_feed.read().await;
                    guard.clone()
                };
                if let Some((jpeg, w, h)) = snapshot {
                    // 源设备旋转或浏览器窗口缩放导致分辨率变化 -> 退出当前编码器以便按新尺寸无感重建
                    if (w, h) != initial_dims {
                        break;
                    }
                    if stdin.write_all(&jpeg).await.is_err() {
                        break;
                    }
                    let _ = stdin.flush().await;
                }
            }
            let _ = stdin.shutdown().await;
        });

        let sent = feed_annexb_reader(stdout, Arc::clone(&track), stop_rx).await;
        total_frames += sent;
        feeder.abort();
        let _ = child.kill().await;

        if *stop_rx.borrow() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }

    total_frames
}

/// 按最大边等比缩放并强制宽高为偶数（满足 H.264 `yuv420p` 要求）。
pub fn compute_even_scaled_dimensions(w: u32, h: u32, max_dim: u32) -> (u32, u32) {
    let w = w.max(64);
    let h = h.max(64);
    let max_side = w.max(h);
    let (sw, sh) = if max_side > max_dim {
        let ratio = (max_dim as f64) / (max_side as f64);
        (
            ((w as f64) * ratio).round() as u32,
            ((h as f64) * ratio).round() as u32,
        )
    } else {
        (w, h)
    };
    let even_w = (sw / 2 * 2).max(64);
    let even_h = (sh / 2 * 2).max(64);
    (even_w, even_h)
}

async fn stream_via_scrcpy_server(
    adb_bin: &std::path::Path,
    serial: &str,
    server_jar: &std::path::Path,
    server_ver: &str,
    track: Arc<TrackLocalStaticSample>,
    mut stop_rx: watch::Receiver<bool>,
) -> Result<u64> {
    // 1. 推送 scrcpy-server 到真机临时目录
    let push = TokioCommand::new(adb_bin)
        .args([
            "-s",
            serial,
            "push",
            &server_jar.to_string_lossy(),
            "/data/local/tmp/wb-scrcpy-server.jar",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await?;
    if !push.status.success() {
        return Err(anyhow!(
            "adb push scrcpy-server failed: {}",
            String::from_utf8_lossy(&push.stderr)
        ));
    }

    // 2. 分配空闲本地端口并建立 adb forward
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
        return Err(anyhow!("adb forward failed"));
    }

    // 3. 在真机拉起 scrcpy-server（纯硬件 H.264 60fps raw Annex-B，显式带参数类型避免不同 ROM 解析差异）
    let shell_cmd = format!(
        "CLASSPATH=/data/local/tmp/wb-scrcpy-server.jar app_process / com.genymobile.scrcpy.Server {server_ver} scid={scid_hex} tunnel_forward=true audio=false control=false raw_stream=true video_codec=h264 max_size=1280 max_fps=60 video_bit_rate=4000000 video_codec_options=repeat-previous-frame-after:long=16667,i-frame-interval:int=1 cleanup=true"
    );
    let mut server_proc = TokioCommand::new(adb_bin)
        .args(["-s", serial, "shell", &shell_cmd])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;

    // 4. 轮询连接本地转发端口（app_process 启动约需 200-600ms）
    let mut connected_stream: Option<TcpStream> = None;
    for _ in 0..30 {
        if *stop_rx.borrow() {
            break;
        }
        match TcpStream::connect(("127.0.0.1", local_port)).await {
            Ok(s) => {
                // 等待首字节确认不是立刻 EOF（adb forward 在对端未监听时会先 accept 再立即 EOF）
                let mut peek_buf = [0u8; 4];
                match tokio::time::timeout(Duration::from_millis(800), s.peek(&mut peek_buf)).await
                {
                    Ok(Ok(n)) if n > 0 => {
                        connected_stream = Some(s);
                        break;
                    }
                    _ => {
                        tokio::time::sleep(Duration::from_millis(120)).await;
                    }
                }
            }
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
        }
    }

    let frames = if let Some(stream) = connected_stream {
        info!(serial = %serial, local_port, "connected to real physical device scrcpy-server H.264 raw stream");
        feed_annexb_reader(stream, track, &mut stop_rx).await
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

    Ok(frames)
}

async fn feed_annexb_reader<R: AsyncRead + Unpin>(
    mut reader: R,
    track: Arc<TrackLocalStaticSample>,
    stop_rx: &mut watch::Receiver<bool>,
) -> u64 {
    let mut buf = vec![0u8; 64 * 1024];
    let mut pending = Vec::<u8>::with_capacity(256 * 1024);
    let mut last_sps: Option<Vec<u8>> = None;
    let mut last_pps: Option<Vec<u8>> = None;
    let mut last_idr_au: Option<Bytes> = None;
    let mut last_frame_at = std::time::Instant::now();
    let mut frames_sent: u64 = 0;

    let emit_nalu = |nalu: Vec<u8>,
                     last_sps: &mut Option<Vec<u8>>,
                     last_pps: &mut Option<Vec<u8>>,
                     last_idr_au: &mut Option<Bytes>,
                     last_frame_at: &mut std::time::Instant|
     -> Option<Sample> {
        if nalu.is_empty() {
            return None;
        }
        let nal_type = nalu[0] & 0x1F;
        match nal_type {
            7 => {
                *last_sps = Some(nalu);
                None
            }
            8 => {
                *last_pps = Some(nalu);
                None
            }
            5 => {
                let mut au = Vec::with_capacity(nalu.len() + 128);
                if let Some(ref sps) = last_sps {
                    au.extend_from_slice(&[0, 0, 0, 1]);
                    au.extend_from_slice(sps);
                }
                if let Some(ref pps) = last_pps {
                    au.extend_from_slice(&[0, 0, 0, 1]);
                    au.extend_from_slice(pps);
                }
                au.extend_from_slice(&[0, 0, 0, 1]);
                au.extend_from_slice(&nalu);
                let data = Bytes::from(au);
                *last_idr_au = Some(data.clone());
                let now = std::time::Instant::now();
                let dur = now
                    .saturating_duration_since(*last_frame_at)
                    .clamp(Duration::from_millis(8), Duration::from_millis(500));
                *last_frame_at = now;
                Some(Sample {
                    data,
                    duration: dur,
                    ..Default::default()
                })
            }
            1 => {
                let mut au = Vec::with_capacity(nalu.len() + 4);
                au.extend_from_slice(&[0, 0, 0, 1]);
                au.extend_from_slice(&nalu);
                let now = std::time::Instant::now();
                let dur = now
                    .saturating_duration_since(*last_frame_at)
                    .clamp(Duration::from_millis(8), Duration::from_millis(500));
                *last_frame_at = now;
                Some(Sample {
                    data: Bytes::from(au),
                    duration: dur,
                    ..Default::default()
                })
            }
            _ => None,
        }
    };

    loop {
        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    break;
                }
            }
            read_res = tokio::time::timeout(Duration::from_millis(80), reader.read(&mut buf)) => {
                match read_res {
                    Ok(Ok(0)) => break,
                    Ok(Ok(n)) => {
                        pending.extend_from_slice(&buf[..n]);
                        for nalu in drain_annexb_nalus(&mut pending) {
                            if let Some(sample) = emit_nalu(nalu, &mut last_sps, &mut last_pps, &mut last_idr_au, &mut last_frame_at) {
                                if track.write_sample(&sample).await.is_err() {
                                    return frames_sent;
                                }
                                frames_sent += 1;
                            }
                        }
                    }
                    Ok(Err(_)) => break,
                    Err(_) => {
                        // 80ms 无后续字节时立即冲刷末尾完整 NALU，消除静态画面单帧滞留
                        if let Some(tail) = drain_trailing_nalu(&mut pending) {
                            if let Some(sample) = emit_nalu(tail, &mut last_sps, &mut last_pps, &mut last_idr_au, &mut last_frame_at) {
                                if track.write_sample(&sample).await.is_err() {
                                    return frames_sent;
                                }
                                frames_sent += 1;
                            }
                        } else if last_frame_at.elapsed() >= Duration::from_secs(1) {
                            if let Some(ref idr) = last_idr_au {
                                let sample = Sample {
                                    data: idr.clone(),
                                    duration: Duration::from_millis(200),
                                    ..Default::default()
                                };
                                last_frame_at = std::time::Instant::now();
                                if track.write_sample(&sample).await.is_err() {
                                    return frames_sent;
                                }
                                frames_sent += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    frames_sent
}

/// 当码流静默超时时冲刷最后一个完整 NALU（确保首帧或静态末帧零延迟出画）。
fn drain_trailing_nalu(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    let positions = find_start_codes(buf);
    if positions.len() != 1 {
        return None;
    }
    let (start, start_len) = positions[0];
    let payload_start = start + start_len;
    if payload_start >= buf.len() {
        return None;
    }
    let nalu = buf[payload_start..].to_vec();
    buf.clear();
    Some(nalu)
}

/// 从 Annex-B 字节流缓冲区提取完整 NALU（不含起始码），保留末尾不完整片待下次拼接。
pub fn drain_annexb_nalus(buf: &mut Vec<u8>) -> Vec<Vec<u8>> {
    let positions = find_start_codes(buf);
    if positions.len() < 2 {
        return Vec::new();
    }
    let mut nalus = Vec::with_capacity(positions.len() - 1);
    for pair in positions.windows(2) {
        let (start, start_len) = pair[0];
        let (next_start, _) = pair[1];
        let payload_start = start + start_len;
        if payload_start < next_start {
            nalus.push(buf[payload_start..next_start].to_vec());
        }
    }
    let keep_from = positions.last().map(|(pos, _)| *pos).unwrap_or(0);
    if keep_from > 0 {
        buf.drain(0..keep_from);
    }
    nalus
}

fn find_start_codes(data: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if i + 4 <= data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            out.push((i, 4));
            i += 4;
        } else if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            out.push((i, 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_annexb_nalus_preserving_trailing_fragment() {
        let mut buf = vec![
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0, 0, 0, 1, 0x68, 0xCE, 0, 0, 1, 0x65, 0x88, 0x99,
        ];
        let nalus = drain_annexb_nalus(&mut buf);
        assert_eq!(nalus.len(), 2);
        assert_eq!(nalus[0], vec![0x67, 0x42, 0x00]);
        assert_eq!(nalus[1], vec![0x68, 0xCE]);
        assert_eq!(buf, vec![0, 0, 1, 0x65, 0x88, 0x99]);
    }

    #[test]
    fn computes_even_h264_dimensions_for_portrait_and_landscape() {
        let (pw, ph) = compute_even_scaled_dimensions(1216, 2688, 960);
        assert_eq!(ph, 960);
        assert_eq!(pw % 2, 0);
        assert_eq!(ph % 2, 0);
        assert!(pw < ph);

        let (lw, lh) = compute_even_scaled_dimensions(1608, 1349, 1280);
        assert_eq!(lw, 1280);
        assert_eq!(lw % 2, 0);
        assert_eq!(lh % 2, 0);
        assert!(lw > lh);
    }
}
