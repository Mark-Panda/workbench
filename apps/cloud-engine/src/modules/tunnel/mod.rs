use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use shared_protocol::{
    ApiSuccess, CloudToEdgePacket, DevicePrivacyHygienePolicy, EdgeToCloudPacket, PrunedUiNode,
    ViewportClientCommand, ViewportControlAction, ViewportServerEvent, ViewportViewerInfo,
};
use tokio::sync::{broadcast, mpsc, oneshot, RwLock};
use tracing::{debug, info, warn};

use crate::error::AppError;
use crate::infra::db::{run_in_tenant_tx, TenantScope};
use crate::modules::edge::leases::{verify_viewport_ticket, ViewportTicketClaims};
use crate::modules::identity::domain::sha256_hex;
use crate::AppState;

const REPLAY_MAX_FRAMES: usize = 256;
const REPLAY_WINDOW: Duration = Duration::from_secs(15);

/// 03 专册 §1.1：`SeqReplayBuffer` —— 单调递增 `seq_id` + 15 秒 / 256 帧有界重放环，
/// 支持 Wi-Fi/VPN 闪断重连时按 `resume_from_cloud_seq` 补发未确认在途指令。
#[derive(Debug, Default)]
pub struct SeqReplayBuffer {
    next_seq: u64,
    frames: VecDeque<(u64, Instant, CloudToEdgePacket)>,
}

impl SeqReplayBuffer {
    pub fn new() -> Self {
        Self {
            next_seq: 1,
            frames: VecDeque::new(),
        }
    }

    pub fn next_seq_id(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        seq
    }

    pub fn record(&mut self, seq_id: u64, packet: CloudToEdgePacket) {
        self.prune_expired(Instant::now());
        if self.frames.len() >= REPLAY_MAX_FRAMES {
            self.frames.pop_front();
        }
        self.frames.push_back((seq_id, Instant::now(), packet));
    }

    pub fn ack_up_to(&mut self, acked_seq: u64) {
        while let Some((seq, _, _)) = self.frames.front() {
            if *seq <= acked_seq {
                self.frames.pop_front();
            } else {
                break;
            }
        }
    }

    pub fn unacked_after(&mut self, resume_from_seq: u64) -> Vec<CloudToEdgePacket> {
        self.prune_expired(Instant::now());
        self.frames
            .iter()
            .filter(|(seq, _, _)| *seq > resume_from_seq)
            .map(|(_, _, pkt)| pkt.clone())
            .collect()
    }

    fn prune_expired(&mut self, now: Instant) {
        while let Some((_, ts, _)) = self.frames.front() {
            if now.saturating_duration_since(*ts) > REPLAY_WINDOW {
                self.frames.pop_front();
            } else {
                break;
            }
        }
    }
}

#[derive(Clone)]
struct EdgeSessionHandle {
    tenant_id: String,
    connection_epoch: i64,
    tx: mpsc::UnboundedSender<CloudToEdgePacket>,
    replay: Arc<Mutex<SeqReplayBuffer>>,
}

#[derive(Clone)]
struct ViewportClientHandle {
    session_id: String,
    tenant_id: String,
    user_id: String,
    display_name: String,
    edge_agent_id: String,
    authz_revision: i64,
    can_control: bool,
    lease_id: Option<String>,
    lease_epoch: Option<i64>,
    tx: mpsc::UnboundedSender<ViewportServerEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalEdgeObservationDto {
    pub ok: bool,
    pub width: u32,
    pub height: u32,
    pub mime_type: String,
    pub image_b64: String,
    pub dhash_hex: String,
    pub ui_tree: Vec<PrunedUiNode>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalEdgeControlReceiptDto {
    pub call_uid: String,
    pub ok: bool,
    pub summary: String,
    pub privacy_blurred: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalSkydiveFrameDto {
    pub stream_id: String,
    pub device_id: String,
    pub frame_seq: u64,
    pub captured_at_ms: i64,
    #[serde(default)]
    pub received_at_ms: i64,
    pub width: u32,
    pub height: u32,
    pub mime_type: String,
    pub image_b64: String,
    pub dhash_hex: String,
    pub changed_bits: u32,
    pub skipped_static_count: u64,
    pub source: String,
}

struct ActiveSkydiveStream {
    tenant_id: String,
    edge_agent_id: String,
    device_id: String,
    platform: Option<String>,
    edge_ref: Option<String>,
    latest: RwLock<Option<InternalSkydiveFrameDto>>,
    tx: broadcast::Sender<InternalSkydiveFrameDto>,
}

/// 角色一：`tunnel-gateway` 运行态（仅持有长连接会话池、重放缓冲与媒体/信令转发，不承载权威业务授权状态）。
#[derive(Clone)]
pub struct TunnelGatewayState {
    pub app: AppState,
    edge_sessions: Arc<RwLock<HashMap<String, EdgeSessionHandle>>>,
    /// 按 agent_id 保留重放缓冲，便于同一边缘节点 15s 内闪断重连时续传未确认帧。
    replay_buffers: Arc<RwLock<HashMap<String, Arc<Mutex<SeqReplayBuffer>>>>>,
    viewport_rooms: Arc<RwLock<HashMap<String, Vec<ViewportClientHandle>>>>,
    latest_frames: Arc<RwLock<HashMap<String, ViewportServerEvent>>>,
    pending_observations: Arc<RwLock<HashMap<String, oneshot::Sender<InternalEdgeObservationDto>>>>,
    pending_receipts: Arc<RwLock<HashMap<String, oneshot::Sender<InternalEdgeControlReceiptDto>>>>,
    pending_scans: Arc<RwLock<HashMap<String, oneshot::Sender<usize>>>>,
    skydive_streams: Arc<RwLock<HashMap<String, Arc<ActiveSkydiveStream>>>>,
}

impl TunnelGatewayState {
    pub fn new(app: AppState) -> Self {
        let state = Self {
            app,
            edge_sessions: Arc::new(RwLock::new(HashMap::new())),
            replay_buffers: Arc::new(RwLock::new(HashMap::new())),
            viewport_rooms: Arc::new(RwLock::new(HashMap::new())),
            latest_frames: Arc::new(RwLock::new(HashMap::new())),
            pending_observations: Arc::new(RwLock::new(HashMap::new())),
            pending_receipts: Arc::new(RwLock::new(HashMap::new())),
            pending_scans: Arc::new(RwLock::new(HashMap::new())),
            skydive_streams: Arc::new(RwLock::new(HashMap::new())),
        };
        state.spawn_event_watchers();
        state
    }

    pub async fn connected_agent_count(&self) -> usize {
        self.edge_sessions.read().await.len()
    }

    pub async fn active_viewport_count(&self) -> usize {
        self.viewport_rooms
            .read()
            .await
            .values()
            .map(Vec::len)
            .sum()
    }

    async fn get_or_create_replay_buf(&self, agent_id: &str) -> Arc<Mutex<SeqReplayBuffer>> {
        let mut map = self.replay_buffers.write().await;
        map.entry(agent_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(SeqReplayBuffer::new())))
            .clone()
    }

    /// 后台监听权限撤权与隧道/租约控制事件（跨 `api-orchestrator` 与 `tunnel-gateway` 进程实时生效）。
    fn spawn_event_watchers(&self) {
        let state_rev = self.clone();
        let mut rev_rx = self.app.events.subscribe_revocations();
        tokio::spawn(async move {
            while let Ok(ev) = rev_rx.recv().await {
                state_rev
                    .disconnect_revoked_viewports(
                        &ev.tenant_id,
                        ev.user_id.as_deref(),
                        ev.authz_revision,
                    )
                    .await;
            }
        });

        let state_ctrl = self.clone();
        let mut ctrl_rx = self.app.events.subscribe_tunnel_control();
        tokio::spawn(async move {
            while let Ok(ev) = ctrl_rx.recv().await {
                match ev.kind.as_str() {
                    "agent_revoked" => {
                        if let Some(ref aid) = ev.agent_id {
                            state_ctrl.revoke_edge_connection(aid, &ev.reason).await;
                        }
                    }
                    "lease_released" => {
                        if let (Some(aid), Some(did), Some(lid), Some(bgen)) = (
                            ev.agent_id.as_deref(),
                            ev.device_id.as_deref(),
                            ev.lease_id.as_deref(),
                            ev.binding_generation,
                        ) {
                            let policy = ev.privacy_policy.clone().unwrap_or_default();
                            state_ctrl
                                .dispatch_hygiene_to_edge(
                                    aid,
                                    lid,
                                    did,
                                    bgen,
                                    policy,
                                    &ev.reason,
                                    ev.platform.clone(),
                                    ev.edge_ref.clone(),
                                )
                                .await;
                            state_ctrl.close_control_viewports(did, &ev.reason).await;
                        }
                    }
                    "lease_acquired" => {
                        if let Some(ref did) = ev.device_id {
                            state_ctrl.broadcast_control_state(did).await;
                        }
                    }
                    _ => {}
                }
            }
        });
    }

    async fn disconnect_revoked_viewports(
        &self,
        tenant_id: &str,
        target_user_id: Option<&str>,
        new_authz_revision: i64,
    ) {
        let mut rooms = self.viewport_rooms.write().await;
        for clients in rooms.values_mut() {
            clients.retain(|c| {
                let tenant_match = c.tenant_id == tenant_id;
                let user_match = target_user_id.is_none() || target_user_id == Some(&c.user_id);
                let stale = c.authz_revision < new_authz_revision;
                if tenant_match && user_match && stale {
                    let _ = c.tx.send(ViewportServerEvent::SessionClosed {
                        reason: "authorization_revoked".to_string(),
                    });
                    false
                } else {
                    true
                }
            });
        }
    }

    async fn revoke_edge_connection(&self, agent_id: &str, reason: &str) {
        if let Some(handle) = self.edge_sessions.write().await.remove(agent_id) {
            let _ = handle.tx.send(CloudToEdgePacket::SessionRevoked {
                reason: reason.to_string(),
            });
        }
        // 同步关闭挂载在该边缘节点下的活跃投屏控制会话
        let mut rooms = self.viewport_rooms.write().await;
        for clients in rooms.values_mut() {
            clients.retain(|c| {
                if c.edge_agent_id == agent_id {
                    let _ = c.tx.send(ViewportServerEvent::SessionClosed {
                        reason: "edge_agent_revoked".to_string(),
                    });
                    false
                } else {
                    true
                }
            });
        }
    }

    async fn close_control_viewports(&self, device_id: &str, reason: &str) {
        let mut rooms = self.viewport_rooms.write().await;
        if let Some(clients) = rooms.get_mut(device_id) {
            clients.retain(|c| {
                if c.can_control {
                    let _ = c.tx.send(ViewportServerEvent::SessionClosed {
                        reason: reason.to_string(),
                    });
                    false
                } else {
                    true
                }
            });
        }
        drop(rooms);
        self.broadcast_control_state(device_id).await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn dispatch_hygiene_to_edge(
        &self,
        agent_id: &str,
        lease_id: &str,
        device_id: &str,
        binding_generation: i64,
        privacy_policy: DevicePrivacyHygienePolicy,
        reason: &str,
        platform: Option<String>,
        edge_ref: Option<String>,
    ) {
        let replay = self.get_or_create_replay_buf(agent_id).await;
        let pkt = {
            let Ok(mut guard) = replay.lock() else {
                return;
            };
            let seq_id = guard.next_seq_id();
            let pkt = CloudToEdgePacket::ReleaseAndHygiene {
                seq_id,
                lease_id: lease_id.to_string(),
                device_id: device_id.to_string(),
                binding_generation,
                privacy_policy,
                reason: reason.to_string(),
                platform,
                edge_ref,
            };
            guard.record(seq_id, pkt.clone());
            pkt
        };
        if let Some(handle) = self.edge_sessions.read().await.get(agent_id).cloned() {
            let _ = handle.tx.send(pkt);
        }
    }

    async fn broadcast_control_state(&self, device_id: &str) {
        let rooms = self.viewport_rooms.read().await;
        let Some(clients) = rooms.get(device_id) else {
            return;
        };
        let viewers: Vec<ViewportViewerInfo> = clients
            .iter()
            .map(|c| ViewportViewerInfo {
                id: c.user_id.clone(),
                name: c.display_name.clone(),
            })
            .collect();
        let controller = clients.iter().find(|c| c.can_control);
        let mode = if controller.is_some() {
            "manual_takeover".to_string()
        } else {
            "idle".to_string()
        };
        let controller_user_id = controller.map(|c| c.user_id.clone());
        let lease_id = controller.and_then(|c| c.lease_id.clone());
        let lease_epoch = controller.and_then(|c| c.lease_epoch);

        for c in clients {
            let _ = c.tx.send(ViewportServerEvent::ControlState {
                mode: mode.clone(),
                can_control: c.can_control,
                controller_user_id: controller_user_id.clone(),
                lease_id: lease_id.clone(),
                lease_epoch,
                viewers: viewers.clone(),
            });
        }
    }

    async fn notify_edge_viewer_count(
        &self,
        edge_agent_id: &str,
        device_id: &str,
        platform: Option<String>,
        edge_ref: Option<String>,
    ) {
        let count = self
            .viewport_rooms
            .read()
            .await
            .get(device_id)
            .map(Vec::len)
            .unwrap_or(0);
        if let Some(handle) = self.edge_sessions.read().await.get(edge_agent_id).cloned() {
            let _ = handle.tx.send(CloudToEdgePacket::ViewportSubscribe {
                device_id: device_id.to_string(),
                active_viewers: count,
                platform,
                edge_ref,
            });
        }
    }
}

#[derive(Debug, Serialize)]
struct TunnelHealthDto {
    status: &'static str,
    role: &'static str,
    connected_edge_agents: usize,
    active_viewports: usize,
}

#[derive(Debug, Deserialize)]
struct EdgeTunnelQuery {
    token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ViewportQuery {
    ticket: String,
}

pub fn build_tunnel_router(state: TunnelGatewayState) -> Router {
    Router::new()
        .route("/healthz", get(tunnel_healthz))
        .route("/readyz", get(tunnel_readyz))
        .route("/ws/edge/tunnel", get(edge_tunnel_ws))
        .route("/ws/devices/{device_id}/viewport", get(device_viewport_ws))
        .route("/internal/v1/edge/observe", post(internal_edge_observe))
        .route("/internal/v1/edge/control", post(internal_edge_control))
        .route("/internal/v1/edge/scan", post(internal_edge_scan))
        .route(
            "/internal/v1/edge/stream/start",
            post(internal_skydive_stream_start),
        )
        .route(
            "/internal/v1/edge/stream/{stream_id}/next",
            get(internal_skydive_stream_next),
        )
        .route(
            "/internal/v1/edge/stream/{stream_id}/stop",
            post(internal_skydive_stream_stop),
        )
        .with_state(state)
}

fn verify_internal_secret(state: &TunnelGatewayState, headers: &HeaderMap) -> Result<(), AppError> {
    let expected = state.app.config.internal_gateway_secret();
    let provided = headers
        .get("x-internal-gateway-secret")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if provided.is_empty() || provided.as_bytes() != expected.as_bytes() {
        return Err(AppError::Forbidden(
            "invalid internal tunnel gateway secret".to_string(),
        ));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
struct InternalScanRequest {
    tenant_id: String,
    #[serde(default)]
    edge_agent_ids: Vec<String>,
}

#[derive(Debug, Serialize)]
struct InternalScanResponse {
    scanned_agents: usize,
    total_devices_observed: usize,
}

async fn internal_edge_scan(
    State(state): State<TunnelGatewayState>,
    headers: HeaderMap,
    Json(req): Json<InternalScanRequest>,
) -> Result<Json<ApiSuccess<InternalScanResponse>>, AppError> {
    verify_internal_secret(&state, &headers)?;
    let targets: Vec<(String, EdgeSessionHandle)> = {
        let map = state.edge_sessions.read().await;
        map.iter()
            .filter(|(aid, h)| {
                h.tenant_id == req.tenant_id
                    && (req.edge_agent_ids.is_empty()
                        || req.edge_agent_ids.iter().any(|x| x == *aid))
            })
            .map(|(aid, h)| (aid.clone(), h.clone()))
            .collect()
    };

    let mut waiters = Vec::new();
    for (_aid, edge) in targets {
        let request_id = format!("scan_{}", ulid::Ulid::generate());
        let (tx, rx) = oneshot::channel();
        state.pending_scans.write().await.insert(request_id.clone(), tx);
        if edge
            .tx
            .send(CloudToEdgePacket::RequestInventoryScan {
                request_id: request_id.clone(),
            })
            .is_ok()
        {
            waiters.push((request_id, rx));
        } else {
            state.pending_scans.write().await.remove(&request_id);
        }
    }

    let mut scanned_agents = 0usize;
    let mut total_devices_observed = 0usize;
    for (req_id, rx) in waiters {
        match tokio::time::timeout(Duration::from_secs(7), rx).await {
            Ok(Ok(count)) => {
                scanned_agents += 1;
                total_devices_observed += count;
            }
            _ => {
                state.pending_scans.write().await.remove(&req_id);
            }
        }
    }

    Ok(Json(ApiSuccess::ok(
        format!("req_{}", ulid::Ulid::generate()),
        InternalScanResponse {
            scanned_agents,
            total_devices_observed,
        },
    )))
}

#[derive(Debug, Deserialize)]
struct InternalObserveRequest {
    tenant_id: String,
    edge_agent_id: String,
    device_id: String,
    mode: String,
    #[serde(default = "default_true_flag")]
    include_ui_tree: bool,
    #[serde(default = "default_max_width")]
    max_width: u32,
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    edge_ref: Option<String>,
}

fn default_true_flag() -> bool {
    true
}

fn default_max_width() -> u32 {
    960
}

async fn internal_edge_observe(
    State(state): State<TunnelGatewayState>,
    headers: HeaderMap,
    Json(req): Json<InternalObserveRequest>,
) -> Result<Json<ApiSuccess<InternalEdgeObservationDto>>, AppError> {
    verify_internal_secret(&state, &headers)?;
    let edge = state
        .edge_sessions
        .read()
        .await
        .get(&req.edge_agent_id)
        .filter(|h| h.tenant_id == req.tenant_id)
        .cloned()
        .ok_or_else(|| AppError::Conflict("edge agent is currently offline".to_string()))?;

    let request_id = format!("obsreq_{}", ulid::Ulid::generate());
    let (tx, rx) = oneshot::channel();
    state
        .pending_observations
        .write()
        .await
        .insert(request_id.clone(), tx);

    let send_res = edge.tx.send(CloudToEdgePacket::CaptureObservation {
        request_id: request_id.clone(),
        device_id: req.device_id,
        mode: req.mode,
        include_ui_tree: req.include_ui_tree,
        max_width: req.max_width,
        platform: req.platform,
        edge_ref: req.edge_ref,
    });
    if send_res.is_err() {
        state.pending_observations.write().await.remove(&request_id);
        return Err(AppError::Conflict(
            "failed sending observation command to edge tunnel".to_string(),
        ));
    }

    match tokio::time::timeout(Duration::from_secs(20), rx).await {
        Ok(Ok(dto)) => Ok(Json(ApiSuccess::ok(
            format!("req_{}", ulid::Ulid::generate()),
            dto,
        ))),
        _ => {
            state.pending_observations.write().await.remove(&request_id);
            Err(AppError::Conflict(
                "timed out waiting for edge observation result".to_string(),
            ))
        }
    }
}

#[derive(Debug, Deserialize)]
struct InternalControlRequest {
    tenant_id: String,
    edge_agent_id: String,
    device_id: String,
    call_uid: String,
    binding_generation: i64,
    lease_id: String,
    lease_epoch: i64,
    command: ViewportControlAction,
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    edge_ref: Option<String>,
}

async fn internal_edge_control(
    State(state): State<TunnelGatewayState>,
    headers: HeaderMap,
    Json(req): Json<InternalControlRequest>,
) -> Result<Json<ApiSuccess<InternalEdgeControlReceiptDto>>, AppError> {
    verify_internal_secret(&state, &headers)?;
    let edge = state
        .edge_sessions
        .read()
        .await
        .get(&req.edge_agent_id)
        .filter(|h| h.tenant_id == req.tenant_id)
        .cloned()
        .ok_or_else(|| AppError::Conflict("edge agent is currently offline".to_string()))?;

    let (tx, rx) = oneshot::channel();
    state
        .pending_receipts
        .write()
        .await
        .insert(req.call_uid.clone(), tx);

    let pkt = {
        let Ok(mut guard) = edge.replay.lock() else {
            state.pending_receipts.write().await.remove(&req.call_uid);
            return Err(AppError::Internal(anyhow::anyhow!(
                "replay buffer lock poisoned"
            )));
        };
        let seq_id = guard.next_seq_id();
        let pkt = CloudToEdgePacket::ControlCommand {
            seq_id,
            call_uid: req.call_uid.clone(),
            device_id: req.device_id,
            binding_generation: req.binding_generation,
            lease_id: req.lease_id,
            lease_epoch: req.lease_epoch,
            command: req.command,
            platform: req.platform,
            edge_ref: req.edge_ref,
        };
        guard.record(seq_id, pkt.clone());
        pkt
    };

    if edge.tx.send(pkt).is_err() {
        state.pending_receipts.write().await.remove(&req.call_uid);
        return Err(AppError::Conflict(
            "failed sending control command to edge tunnel".to_string(),
        ));
    }

    match tokio::time::timeout(Duration::from_secs(15), rx).await {
        Ok(Ok(receipt)) => Ok(Json(ApiSuccess::ok(
            format!("req_{}", ulid::Ulid::generate()),
            receipt,
        ))),
        _ => {
            state.pending_receipts.write().await.remove(&req.call_uid);
            Err(AppError::Conflict(
                "timed out waiting for edge control command receipt (receipt unknown)".to_string(),
            ))
        }
    }
}

#[derive(Debug, Deserialize)]
struct InternalStreamStartRequest {
    tenant_id: String,
    edge_agent_id: String,
    device_id: String,
    #[serde(default = "default_fps_4")]
    target_fps: u8,
    #[serde(default = "default_dhash_4")]
    dhash_threshold: u8,
    #[serde(default = "default_max_width")]
    max_width: u32,
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    edge_ref: Option<String>,
}

fn default_fps_4() -> u8 {
    4
}

fn default_dhash_4() -> u8 {
    4
}

#[derive(Debug, Serialize)]
struct InternalStreamStartResponse {
    stream_id: String,
}

async fn internal_skydive_stream_start(
    State(state): State<TunnelGatewayState>,
    headers: HeaderMap,
    Json(req): Json<InternalStreamStartRequest>,
) -> Result<Json<ApiSuccess<InternalStreamStartResponse>>, AppError> {
    verify_internal_secret(&state, &headers)?;
    let edge = state
        .edge_sessions
        .read()
        .await
        .get(&req.edge_agent_id)
        .filter(|h| h.tenant_id == req.tenant_id)
        .cloned()
        .ok_or_else(|| AppError::Conflict("edge agent is currently offline".to_string()))?;

    let stream_id = format!("sky_{}", ulid::Ulid::generate());
    let (btx, _) = broadcast::channel(32);
    let active = Arc::new(ActiveSkydiveStream {
        tenant_id: req.tenant_id,
        edge_agent_id: req.edge_agent_id,
        device_id: req.device_id.clone(),
        platform: req.platform.clone(),
        edge_ref: req.edge_ref.clone(),
        latest: RwLock::new(None),
        tx: btx,
    });
    state
        .skydive_streams
        .write()
        .await
        .insert(stream_id.clone(), active);

    if edge
        .tx
        .send(CloudToEdgePacket::StreamObservationControl {
            stream_id: stream_id.clone(),
            device_id: req.device_id,
            active: true,
            target_fps: req.target_fps,
            dhash_threshold: req.dhash_threshold,
            max_width: req.max_width,
            platform: req.platform,
            edge_ref: req.edge_ref,
        })
        .is_err()
    {
        state.skydive_streams.write().await.remove(&stream_id);
        return Err(AppError::Conflict(
            "failed sending Skydive stream start to edge".to_string(),
        ));
    }

    Ok(Json(ApiSuccess::ok(
        format!("req_{}", ulid::Ulid::generate()),
        InternalStreamStartResponse { stream_id },
    )))
}

#[derive(Debug, Deserialize)]
struct InternalStreamNextQuery {
    #[serde(default)]
    after_seq: u64,
    #[serde(default)]
    min_received_at_ms: i64,
    #[serde(default = "default_stream_poll_ms")]
    timeout_ms: u64,
}

fn default_stream_poll_ms() -> u64 {
    6000
}

async fn internal_skydive_stream_next(
    State(state): State<TunnelGatewayState>,
    headers: HeaderMap,
    Path(stream_id): Path<String>,
    Query(q): Query<InternalStreamNextQuery>,
) -> Result<Json<ApiSuccess<Option<InternalSkydiveFrameDto>>>, AppError> {
    verify_internal_secret(&state, &headers)?;
    let stream = state
        .skydive_streams
        .read()
        .await
        .get(&stream_id)
        .cloned()
        .ok_or(AppError::NotFound)?;

    if let Some(cur) = stream.latest.read().await.clone() {
        if cur.frame_seq > q.after_seq && cur.received_at_ms >= q.min_received_at_ms {
            return Ok(Json(ApiSuccess::ok(
                format!("req_{}", ulid::Ulid::generate()),
                Some(cur),
            )));
        }
    }

    let mut rx = stream.tx.subscribe();
    let deadline = Duration::from_millis(q.timeout_ms.clamp(300, 15_000));
    let waited = tokio::time::timeout(deadline, async {
        loop {
            match rx.recv().await {
                Ok(frame)
                    if frame.frame_seq > q.after_seq
                        && frame.received_at_ms >= q.min_received_at_ms =>
                {
                    return Some(frame);
                }
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    if let Some(cur) = stream.latest.read().await.clone() {
                        if cur.frame_seq > q.after_seq && cur.received_at_ms >= q.min_received_at_ms
                        {
                            return Some(cur);
                        }
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    })
    .await
    .ok()
    .flatten();

    Ok(Json(ApiSuccess::ok(
        format!("req_{}", ulid::Ulid::generate()),
        waited,
    )))
}

async fn internal_skydive_stream_stop(
    State(state): State<TunnelGatewayState>,
    headers: HeaderMap,
    Path(stream_id): Path<String>,
) -> Result<Json<ApiSuccess<serde_json::Value>>, AppError> {
    verify_internal_secret(&state, &headers)?;
    if let Some(stream) = state.skydive_streams.write().await.remove(&stream_id) {
        if let Some(edge) = state
            .edge_sessions
            .read()
            .await
            .get(&stream.edge_agent_id)
            .filter(|h| h.tenant_id == stream.tenant_id)
            .cloned()
        {
            let _ = edge.tx.send(CloudToEdgePacket::StreamObservationControl {
                stream_id: stream_id.clone(),
                device_id: stream.device_id.clone(),
                active: false,
                target_fps: 0,
                dhash_threshold: 0,
                max_width: 960,
                platform: stream.platform.clone(),
                edge_ref: stream.edge_ref.clone(),
            });
        }
    }
    Ok(Json(ApiSuccess::ok(
        format!("req_{}", ulid::Ulid::generate()),
        serde_json::json!({ "stopped": true }),
    )))
}

async fn tunnel_healthz(
    State(state): State<TunnelGatewayState>,
) -> Json<ApiSuccess<TunnelHealthDto>> {
    Json(ApiSuccess::ok(
        format!("req_{}", ulid::Ulid::generate()),
        TunnelHealthDto {
            status: "ok",
            role: "tunnel-gateway",
            connected_edge_agents: state.connected_agent_count().await,
            active_viewports: state.active_viewport_count().await,
        },
    ))
}

async fn tunnel_readyz(
    State(state): State<TunnelGatewayState>,
) -> (StatusCode, Json<ApiSuccess<TunnelHealthDto>>) {
    let pg_ok = sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&state.app.pool)
        .await
        .is_ok();
    let status = if pg_ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(ApiSuccess::ok(
            format!("req_{}", ulid::Ulid::generate()),
            TunnelHealthDto {
                status: if pg_ok { "ready" } else { "degraded" },
                role: "tunnel-gateway",
                connected_edge_agents: state.connected_agent_count().await,
                active_viewports: state.active_viewport_count().await,
            },
        )),
    )
}

/// 边缘节点出站 WSS 反向隧道入口：`GET /ws/edge/tunnel`（Header `X-Edge-Token`）。
async fn edge_tunnel_ws(
    State(state): State<TunnelGatewayState>,
    headers: HeaderMap,
    Query(query): Query<EdgeTunnelQuery>,
    ws: WebSocketUpgrade,
) -> Result<impl IntoResponse, AppError> {
    let raw_token = headers
        .get("x-edge-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            query
                .token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .ok_or(AppError::AuthRequired)?;

    let token_hash = sha256_hex(raw_token);
    let resolved: Option<(String, String, Option<String>, i64, String)> = sqlx::query_as(
        "SELECT agent_id, tenant_id, project_id, connection_epoch, hostname
         FROM public.edge_allocate_connection_epoch($1)",
    )
    .bind(&token_hash)
    .fetch_optional(&state.app.pool)
    .await?;

    let Some((agent_id, tenant_id, _project_id, connection_epoch, hostname)) = resolved else {
        return Err(AppError::AuthTokenExpired);
    };

    info!(
        agent_id = %agent_id,
        tenant_id = %tenant_id,
        connection_epoch,
        hostname = %hostname,
        "edge agent websocket authenticated"
    );

    Ok(ws.on_upgrade(move |socket| {
        handle_edge_socket(state, socket, tenant_id, agent_id, connection_epoch)
    }))
}

async fn handle_edge_socket(
    state: TunnelGatewayState,
    socket: WebSocket,
    tenant_id: String,
    agent_id: String,
    connection_epoch: i64,
) {
    let (mut ws_sink, mut ws_stream) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<CloudToEdgePacket>();
    let replay = state.get_or_create_replay_buf(&agent_id).await;

    let handle = EdgeSessionHandle {
        tenant_id: tenant_id.clone(),
        connection_epoch,
        tx: tx.clone(),
        replay: replay.clone(),
    };

    // 替换同节点旧连接（旧连接代立即可失效）
    if let Some(old) = state
        .edge_sessions
        .write()
        .await
        .insert(agent_id.clone(), handle)
    {
        if old.connection_epoch < connection_epoch {
            let _ = old.tx.send(CloudToEdgePacket::SessionRevoked {
                reason: "replaced_by_newer_connection".to_string(),
            });
        }
    }

    let endpoint_label = format!("ws://{}", state.app.config.tunnel_bind_addr);
    state
        .app
        .events
        .mark_edge_agent_online(&tenant_id, &agent_id, &endpoint_label)
        .await;

    // 写协程：向边缘推送所有控制帧 + 每 10 秒刷新 Redis 在线路由 TTL（30s）
    let mut ttl_interval = tokio::time::interval(Duration::from_secs(10));
    let events_for_writer = state.app.events.clone();
    let tid_w = tenant_id.clone();
    let aid_w = agent_id.clone();
    let ep_w = endpoint_label.clone();

    let writer_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = ttl_interval.tick() => {
                    events_for_writer.mark_edge_agent_online(&tid_w, &aid_w, &ep_w).await;
                }
                maybe_pkt = rx.recv() => {
                    let Some(pkt) = maybe_pkt else {
                        break;
                    };
                    let should_close = matches!(pkt, CloudToEdgePacket::SessionRevoked { .. });
                    if let Ok(text) = serde_json::to_string(&pkt) {
                        if ws_sink.send(Message::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                    if should_close {
                        let _ = ws_sink.send(Message::Close(None)).await;
                        break;
                    }
                }
            }
        }
    });

    // 读循环：消费边缘报文
    while let Some(Ok(msg)) = ws_stream.next().await {
        match msg {
            Message::Text(text) => {
                let Ok(packet) = serde_json::from_str::<EdgeToCloudPacket>(&text) else {
                    debug!(agent_id = %agent_id, "ignored malformed edge tunnel frame");
                    continue;
                };
                match packet {
                    EdgeToCloudPacket::Hello {
                        resume_from_cloud_seq,
                        ..
                    } => {
                        let pending = if let Some(seq) = resume_from_cloud_seq {
                            replay
                                .lock()
                                .map(|mut r| r.unacked_after(seq))
                                .unwrap_or_default()
                        } else {
                            Vec::new()
                        };
                        let resumed_count = pending.len();
                        let _ = tx.send(CloudToEdgePacket::Welcome {
                            agent_id: agent_id.clone(),
                            connection_epoch,
                            resumed_count,
                        });
                        for pkt in pending {
                            let _ = tx.send(pkt);
                        }
                    }
                    EdgeToCloudPacket::Heartbeat { sent_at_ms } => {
                        state
                            .app
                            .events
                            .mark_edge_agent_online(&tenant_id, &agent_id, &endpoint_label)
                            .await;
                        let _ = tx.send(CloudToEdgePacket::Ping { sent_at_ms });
                    }
                    EdgeToCloudPacket::Ack { seq_id } => {
                        if let Ok(mut guard) = replay.lock() {
                            guard.ack_up_to(seq_id);
                        }
                    }
                    EdgeToCloudPacket::HygieneReceipt {
                        lease_id,
                        device_id,
                        binding_generation,
                        ok,
                        detail,
                    } => {
                        if let Err(err) = state
                            .app
                            .leases
                            .confirm_hygiene_by_agent(
                                &tenant_id,
                                &agent_id,
                                &lease_id,
                                &device_id,
                                binding_generation,
                                ok,
                                &detail,
                            )
                            .await
                        {
                            warn!(
                                agent_id = %agent_id,
                                lease_id = %lease_id,
                                error = %err,
                                "failed to apply edge hygiene receipt"
                            );
                        } else {
                            state.broadcast_control_state(&device_id).await;
                        }
                    }
                    EdgeToCloudPacket::CommandReceipt {
                        call_uid,
                        device_id,
                        ok,
                        summary,
                        privacy_blurred,
                    } => {
                        if let Some(waiter) = state.pending_receipts.write().await.remove(&call_uid)
                        {
                            let _ = waiter.send(InternalEdgeControlReceiptDto {
                                call_uid: call_uid.clone(),
                                ok,
                                summary: summary.clone(),
                                privacy_blurred,
                            });
                        }
                        let ev = ViewportServerEvent::CommandAck {
                            call_uid,
                            ok,
                            summary,
                            privacy_blurred,
                        };
                        let rooms = state.viewport_rooms.read().await;
                        if let Some(clients) = rooms.get(&device_id) {
                            for c in clients {
                                if c.tenant_id == tenant_id {
                                    let _ = c.tx.send(ev.clone());
                                }
                            }
                        }
                    }
                    EdgeToCloudPacket::ObservationResult {
                        request_id,
                        ok,
                        width,
                        height,
                        mime_type,
                        image_b64,
                        dhash_hex,
                        ui_tree,
                        error,
                        ..
                    } => {
                        if let Some(waiter) =
                            state.pending_observations.write().await.remove(&request_id)
                        {
                            let _ = waiter.send(InternalEdgeObservationDto {
                                ok,
                                width,
                                height,
                                mime_type,
                                image_b64,
                                dhash_hex,
                                ui_tree,
                                error,
                            });
                        }
                    }
                    EdgeToCloudPacket::StreamFrameObservation {
                        stream_id,
                        device_id,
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
                    } => {
                        if let Some(stream) =
                            state.skydive_streams.read().await.get(&stream_id).cloned()
                        {
                            if stream.tenant_id == tenant_id {
                                let dto = InternalSkydiveFrameDto {
                                    stream_id,
                                    device_id,
                                    frame_seq,
                                    captured_at_ms,
                                    received_at_ms: chrono::Utc::now().timestamp_millis(),
                                    width,
                                    height,
                                    mime_type,
                                    image_b64,
                                    dhash_hex,
                                    changed_bits,
                                    skipped_static_count,
                                    source,
                                };
                                *stream.latest.write().await = Some(dto.clone());
                                let _ = stream.tx.send(dto);
                            }
                        }
                    }
                    EdgeToCloudPacket::ViewportFrame {
                        device_id,
                        width,
                        height,
                        privacy_blurred,
                        mime_type,
                        frame_b64,
                        caption,
                    } => {
                        let ev = ViewportServerEvent::FrameUpdate {
                            width,
                            height,
                            privacy_blurred,
                            mime_type,
                            frame_b64,
                            caption,
                        };
                        state
                            .latest_frames
                            .write()
                            .await
                            .insert(device_id.clone(), ev.clone());
                        let rooms = state.viewport_rooms.read().await;
                        if let Some(clients) = rooms.get(&device_id) {
                            for c in clients {
                                if c.tenant_id == tenant_id {
                                    let _ = c.tx.send(ev.clone());
                                }
                            }
                        }
                    }
                    EdgeToCloudPacket::WebRtcSignal {
                        device_id,
                        session_id,
                        signal,
                    } => {
                        let rooms = state.viewport_rooms.read().await;
                        if let Some(clients) = rooms.get(&device_id) {
                            for c in clients {
                                if c.tenant_id == tenant_id && c.session_id == session_id {
                                    let _ = c.tx.send(ViewportServerEvent::WebRtcSignal {
                                        from_edge_id: agent_id.clone(),
                                        signal: signal.clone(),
                                    });
                                }
                            }
                        }
                    }
                    EdgeToCloudPacket::InventoryScanAck {
                        request_id,
                        device_count,
                    } => {
                        if let Some(waiter) = state.pending_scans.write().await.remove(&request_id)
                        {
                            let _ = waiter.send(device_count);
                        }
                    }
                    EdgeToCloudPacket::TelemetryTick {
                        device_id,
                        cpu_pct,
                        mem_mb,
                        temp_c,
                        battery_pct,
                    } => {
                        let ev = ViewportServerEvent::TelemetryTick {
                            cpu_pct,
                            mem_mb,
                            temp_c,
                            battery_pct,
                        };
                        let rooms = state.viewport_rooms.read().await;
                        if let Some(clients) = rooms.get(&device_id) {
                            for c in clients {
                                if c.tenant_id == tenant_id {
                                    let _ = c.tx.send(ev.clone());
                                }
                            }
                        }
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    writer_task.abort();

    // 仅当当前连接代仍是注册表里的活跃代时才移除并标离线，避免竞态覆盖重连的新连接
    let removed_current = {
        let mut sessions = state.edge_sessions.write().await;
        match sessions.get(&agent_id) {
            Some(cur) if cur.connection_epoch == connection_epoch => {
                sessions.remove(&agent_id);
                true
            }
            _ => false,
        }
    };
    if removed_current {
        state
            .app
            .events
            .clear_edge_agent_online(&tenant_id, &agent_id)
            .await;
        let _ = sqlx::query("SELECT public.edge_mark_agent_offline($1, $2, $3)")
            .bind(&tenant_id)
            .bind(&agent_id)
            .bind(connection_epoch)
            .execute(&state.app.pool)
            .await;
        // 同步将该断连边缘节点下挂载的设备与发现记录即时标为离线，避免前端残留失效设备
        let scope = TenantScope::tenant_only(tenant_id.clone());
        let tid_off = tenant_id.clone();
        let aid_off = agent_id.clone();
        let _ = run_in_tenant_tx(&state.app.pool, &scope, move |tx| {
            Box::pin(async move {
                let _ = sqlx::query(
                    "UPDATE devices
                     SET status = 'offline'
                     WHERE tenant_id = $1 AND edge_agent_id = $2
                       AND registry_state <> 'deregistered'",
                )
                .bind(&tid_off)
                .bind(&aid_off)
                .execute(&mut **tx)
                .await;
                let _ = sqlx::query(
                    "UPDATE edge_device_observations
                     SET present = FALSE
                     WHERE tenant_id = $1 AND edge_agent_id = $2",
                )
                .bind(&tid_off)
                .bind(&aid_off)
                .execute(&mut **tx)
                .await;
                Ok(())
            })
        })
        .await;
    }
}

/// 浏览器/桌面端实时投屏与 WebRTC 信令入口：`GET /ws/devices/{device_id}/viewport?ticket=...`。
async fn device_viewport_ws(
    State(state): State<TunnelGatewayState>,
    Path(device_id): Path<String>,
    Query(query): Query<ViewportQuery>,
    ws: WebSocketUpgrade,
) -> Result<impl IntoResponse, AppError> {
    let now_unix = state.app.clock.now().timestamp();
    let claims = verify_viewport_ticket(&query.ticket, &state.app.config.jwt_secret, now_unix)?;
    if claims.device_id != device_id {
        return Err(AppError::Forbidden(
            "viewport ticket does not match requested device".to_string(),
        ));
    }

    let access_ok = state
        .app
        .leases
        .verify_live_viewport_access(&claims)
        .await?;
    if !access_ok {
        return Err(AppError::AuthTokenExpired);
    }

    // 若票据申请控制模式，握手前先向 PG 复核一次实时租约与绑定代
    if claims.can_control {
        let ctrl_check = state
            .app
            .leases
            .verify_live_viewport_control(&claims)
            .await?;
        if !ctrl_check.allowed {
            return Err(AppError::Forbidden(
                ctrl_check
                    .reason
                    .unwrap_or_else(|| "control lease is not active".to_string()),
            ));
        }
    }

    Ok(ws.on_upgrade(move |socket| handle_viewport_socket(state, socket, claims)))
}

async fn handle_viewport_socket(
    state: TunnelGatewayState,
    socket: WebSocket,
    claims: ViewportTicketClaims,
) {
    let session_id = format!("vps_{}", ulid::Ulid::generate());
    let (mut ws_sink, mut ws_stream) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<ViewportServerEvent>();

    let handle = ViewportClientHandle {
        session_id: session_id.clone(),
        tenant_id: claims.tenant_id.clone(),
        user_id: claims.user_id.clone(),
        display_name: claims.display_name.clone(),
        edge_agent_id: claims.edge_agent_id.clone(),
        authz_revision: claims.authz_revision,
        can_control: claims.can_control,
        lease_id: claims.lease_id.clone(),
        lease_epoch: claims.lease_epoch,
        tx: tx.clone(),
    };

    state
        .viewport_rooms
        .write()
        .await
        .entry(claims.device_id.clone())
        .or_default()
        .push(handle);

    let edge_online = state
        .edge_sessions
        .read()
        .await
        .contains_key(&claims.edge_agent_id);

    let _ = tx.send(ViewportServerEvent::StreamMeta {
        width: 390,
        height: 844,
        transport: if edge_online {
            "cloud_relay".to_string()
        } else {
            "standby_offline".to_string()
        },
        privacy_blurred: false,
        edge_online,
    });

    if let Some(frame) = state
        .latest_frames
        .read()
        .await
        .get(&claims.device_id)
        .cloned()
    {
        let _ = tx.send(frame);
    }

    state.broadcast_control_state(&claims.device_id).await;
    state
        .notify_edge_viewer_count(
            &claims.edge_agent_id,
            &claims.device_id,
            claims.platform.clone(),
            claims.edge_ref.clone(),
        )
        .await;

    let writer_task = tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            let should_close = matches!(ev, ViewportServerEvent::SessionClosed { .. });
            if let Ok(text) = serde_json::to_string(&ev) {
                if ws_sink.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
            if should_close {
                let _ = ws_sink.send(Message::Close(None)).await;
                break;
            }
        }
    });

    while let Some(Ok(msg)) = ws_stream.next().await {
        match msg {
            Message::Text(text) => {
                let Ok(cmd) = serde_json::from_str::<ViewportClientCommand>(&text) else {
                    continue;
                };
                match cmd {
                    ViewportClientCommand::WebRtcSignal { signal } => {
                        if let Some(edge) = state
                            .edge_sessions
                            .read()
                            .await
                            .get(&claims.edge_agent_id)
                            .filter(|h| h.tenant_id == claims.tenant_id)
                            .cloned()
                        {
                            let _ = edge.tx.send(CloudToEdgePacket::WebRtcSignal {
                                device_id: claims.device_id.clone(),
                                session_id: session_id.clone(),
                                signal,
                                platform: claims.platform.clone(),
                                edge_ref: claims.edge_ref.clone(),
                            });
                        }
                    }
                    ViewportClientCommand::RequestSnapshot => {
                        state
                            .notify_edge_viewer_count(
                                &claims.edge_agent_id,
                                &claims.device_id,
                                claims.platform.clone(),
                                claims.edge_ref.clone(),
                            )
                            .await;
                    }
                    other => {
                        // 强安全边界（02/08/12 专册）：媒体观看绝不赋予控制权；每条写操控指令前向 PG 复核当前独占租约、绑定代与授权版本！
                        let check = state.app.leases.verify_live_viewport_control(&claims).await;
                        match check {
                            Ok(v) if v.allowed => {
                                let Some(action) = to_control_action(other) else {
                                    continue;
                                };
                                let edge_opt = state
                                    .edge_sessions
                                    .read()
                                    .await
                                    .get(&claims.edge_agent_id)
                                    .filter(|h| h.tenant_id == claims.tenant_id)
                                    .cloned();
                                let Some(edge) = edge_opt else {
                                    let _ = tx.send(ViewportServerEvent::ControlRejected {
                                        code: "EDGE_OFFLINE".to_string(),
                                        message: "边缘节点当前离线，无法转发操控指令".to_string(),
                                    });
                                    continue;
                                };
                                let call_uid = format!("ctl_{}", ulid::Ulid::generate());
                                let pkt = {
                                    let Ok(mut guard) = edge.replay.lock() else {
                                        continue;
                                    };
                                    let seq_id = guard.next_seq_id();
                                    let pkt = CloudToEdgePacket::ControlCommand {
                                        seq_id,
                                        call_uid,
                                        device_id: claims.device_id.clone(),
                                        binding_generation: v.binding_generation,
                                        lease_id: claims.lease_id.clone().unwrap_or_default(),
                                        lease_epoch: v.lease_epoch.unwrap_or(0),
                                        command: action,
                                        platform: claims.platform.clone(),
                                        edge_ref: claims.edge_ref.clone(),
                                    };
                                    guard.record(seq_id, pkt.clone());
                                    pkt
                                };
                                let _ = edge.tx.send(pkt);
                            }
                            Ok(v) => {
                                let _ = tx.send(ViewportServerEvent::ControlRejected {
                                    code: "CONTROL_DENIED".to_string(),
                                    message: v
                                        .reason
                                        .unwrap_or_else(|| "当前会话无有效设备控制权".to_string()),
                                });
                            }
                            Err(_) => {
                                let _ = tx.send(ViewportServerEvent::ControlRejected {
                                    code: "SERVICE_UNAVAILABLE".to_string(),
                                    message: "无法验证当前控制租约，已拒绝转发指令".to_string(),
                                });
                            }
                        }
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    writer_task.abort();

    {
        let mut rooms = state.viewport_rooms.write().await;
        if let Some(clients) = rooms.get_mut(&claims.device_id) {
            clients.retain(|c| c.session_id != session_id);
        }
    }
    state.broadcast_control_state(&claims.device_id).await;
    state
        .notify_edge_viewer_count(
            &claims.edge_agent_id,
            &claims.device_id,
            claims.platform.clone(),
            claims.edge_ref.clone(),
        )
        .await;
}

fn to_control_action(cmd: ViewportClientCommand) -> Option<ViewportControlAction> {
    match cmd {
        ViewportClientCommand::ManualPointer {
            kind,
            from,
            to,
            duration_ms,
        } => Some(ViewportControlAction::ManualPointer {
            kind,
            from_x: from.x.clamp(0.0, 1.0),
            from_y: from.y.clamp(0.0, 1.0),
            to_x: to.map(|p| p.x.clamp(0.0, 1.0)),
            to_y: to.map(|p| p.y.clamp(0.0, 1.0)),
            duration_ms,
        }),
        ViewportClientCommand::ManualInputText {
            text,
            submit,
            clear_first,
        } => Some(ViewportControlAction::ManualInputText {
            text,
            submit,
            clear_first,
        }),
        ViewportClientCommand::ManualKey { key } => Some(ViewportControlAction::ManualKey { key }),
        ViewportClientCommand::SyncClipboard { text } => {
            Some(ViewportControlAction::SyncClipboard { text })
        }
        ViewportClientCommand::InterruptAi { reason } => {
            Some(ViewportControlAction::InterruptAi { reason })
        }
        ViewportClientCommand::ResumeAi { operator_note } => {
            Some(ViewportControlAction::ResumeAi { operator_note })
        }
        ViewportClientCommand::WebRtcSignal { .. } | ViewportClientCommand::RequestSnapshot => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seq_replay_buffer_replays_unacked_and_trims_acked() {
        let mut buf = SeqReplayBuffer::new();
        let s1 = buf.next_seq_id();
        let s2 = buf.next_seq_id();
        let s3 = buf.next_seq_id();
        assert_eq!((s1, s2, s3), (1, 2, 3));

        buf.record(s1, CloudToEdgePacket::Ping { sent_at_ms: 1 });
        buf.record(s2, CloudToEdgePacket::Ping { sent_at_ms: 2 });
        buf.record(s3, CloudToEdgePacket::Ping { sent_at_ms: 3 });

        assert_eq!(buf.unacked_after(1).len(), 2);
        buf.ack_up_to(2);
        assert_eq!(buf.unacked_after(0).len(), 1);
        assert_eq!(buf.unacked_after(3).len(), 0);
    }
}
