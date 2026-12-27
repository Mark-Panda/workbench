use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::header::{ETAG, IF_MATCH};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use shared_protocol::{ApiSuccess, CodingCliCandidate};

use crate::error::AppError;
use crate::modules::edge::devices::{
    DeviceDiscoveryDto, DeviceListResponseDto, InventoryAckDto, InventoryDeltaRequest,
    InventorySnapshotRequest, PatchDeviceRequest, RegisterDeviceRequest, RegisteredDeviceDto,
    TransferDeviceRequest,
};
use crate::modules::edge::leases::{
    AcquireLeaseRequest, DeviceLeaseDto, HygieneAckRequest, IssueViewportTicketRequest,
    LeaseWithTicketDto, PresignRefreshRequest, PresignRefreshResponseDto, ReleaseLeaseQuery,
    RenewLeaseRequest, TestPoolDeviceDto, ViewportTicketDto,
};
use crate::modules::edge::service::{
    EdgeAgentSummaryDto, IssueEdgeTokenDto, IssueEdgeTokenRequest,
};
use crate::modules::identity::domain::ActorContext;
use crate::modules::identity::http::request_id_from_headers;
use crate::AppState;

#[derive(Debug, Serialize)]
struct AckBool {
    ok: bool,
}

#[derive(Debug, Serialize)]
struct HygieneAckResult {
    state: String,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/edge/agents", get(list_agents))
        .route("/edge/tokens", post(issue_token))
        .route(
            "/edge/coding-cli-inventory",
            put(replace_coding_cli_inventory).layer(DefaultBodyLimit::max(4096)),
        )
        .route("/edge/agents/{agent_id}", delete(revoke_agent))
        .route("/edge/inventory/snapshot", post(ingest_snapshot))
        .route("/edge/inventory/delta", post(ingest_delta))
        .route("/edge/hygiene-ack", post(hygiene_ack))
        .route("/edge/presign-refresh", post(presign_refresh))
        .route("/edge/device-discoveries", get(list_discoveries))
        .route(
            "/edge/device-discoveries/{id}/dismiss",
            post(dismiss_discovery),
        )
        .route("/edge/devices", get(list_devices).post(register_device))
        .route("/edge/devices/scan", post(scan_active_devices))
        .route(
            "/edge/devices/{id}",
            patch(patch_device).delete(deregister_device),
        )
        .route("/edge/devices/{id}/transfer", post(transfer_device))
        .route("/test/devices", get(list_test_devices))
        .route(
            "/test/devices/{id}/lease",
            post(acquire_lease).delete(release_lease),
        )
        .route("/test/devices/{id}/lease/renew", post(renew_lease))
        .route(
            "/test/devices/{id}/viewport-ticket",
            post(issue_viewport_ticket),
        )
}

async fn replace_coding_cli_inventory(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(candidates): Json<Vec<CodingCliCandidate>>,
) -> Result<StatusCode, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant = require_tenant_header(&headers)?;
    let token = headers
        .get("x-edge-token")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .ok_or(AppError::AuthRequired)?;
    state
        .edge_agents
        .replace_coding_cli_inventory(&actor, &tenant, token, candidates)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn authenticate_actor(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<ActorContext, AppError> {
    let authorization = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let api_key = headers.get("x-api-key").and_then(|v| v.to_str().ok());
    state
        .identity
        .authenticate_headers(authorization, api_key)
        .await
}

fn require_tenant_header(headers: &HeaderMap) -> Result<String, AppError> {
    headers
        .get("x-tenant-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::BadRequest("X-Tenant-Id header is required".to_string()))
}

fn require_project_header(headers: &HeaderMap) -> Result<String, AppError> {
    headers
        .get("x-project-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::BadRequest("X-Project-Id header is required".to_string()))
}

fn require_if_match(headers: &HeaderMap) -> Result<String, AppError> {
    headers
        .get(IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::PreconditionRequired("If-Match header is required".to_string()))
}

fn etag_headers(etag: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    if let Ok(val) = HeaderValue::from_str(etag) {
        h.insert(ETAG, val);
    }
    h
}

#[derive(Debug, Deserialize, Default)]
struct ScanDevicesRequest {
    #[serde(default)]
    edge_agent_id: Option<String>,
}

#[derive(Debug, Serialize)]
struct ScanDevicesResponse {
    scanned_agents: usize,
    online_agents: usize,
    total_devices_observed: usize,
    online_registered_devices: usize,
    pending_discoveries: usize,
    message: String,
}

async fn scan_active_devices(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Option<Json<ScanDevicesRequest>>,
) -> Result<Json<ApiSuccess<ScanDevicesResponse>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let project_id = require_project_header(&headers)?;
    let requested_agent = payload.and_then(|Json(r)| r.edge_agent_id);

    let agents = state.edge_agents.list_agents(&actor, &tenant_id).await?;
    let online_agent_ids: Vec<String> = agents
        .iter()
        .filter(|a| {
            a.status == "online"
                && requested_agent
                    .as_deref()
                    .map(|id| id == a.id)
                    .unwrap_or(true)
        })
        .map(|a| a.id.clone())
        .collect();
    let online_agents = online_agent_ids.len();

    let mut scanned_agents = 0usize;
    let mut total_devices_observed = 0usize;

    if !online_agent_ids.is_empty() {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let url = format!(
            "{}/internal/v1/edge/scan",
            state.config.tunnel_internal_url.trim_end_matches('/')
        );
        if let Ok(resp) = client
            .post(&url)
            .header(
                "x-internal-gateway-secret",
                state.config.internal_gateway_secret(),
            )
            .json(&json!({
                "tenant_id": tenant_id,
                "edge_agent_ids": online_agent_ids,
            }))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<serde_json::Value>().await {
                    scanned_agents = val
                        .pointer("/data/scanned_agents")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize;
                    total_devices_observed = val
                        .pointer("/data/total_devices_observed")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize;
                }
            }
        }
    }

    let dev_list = state.devices.list_devices(&actor, &project_id).await?;
    let discoveries = state.devices.list_discoveries(&actor, &tenant_id).await?;
    let online_registered_devices = dev_list.items.iter().filter(|d| d.effective_online).count();
    let pending_discoveries = discoveries.len();

    let message = if online_agents == 0 {
        "当前无在线边缘节点，请先启动本地桌面端或机架守护进程后再次检测。".to_string()
    } else {
        format!(
            "已对 {scanned_agents}/{online_agents} 个在线边缘节点完成实时硬件扫描：发现 {total_devices_observed} 台物理/宿主机设备（当前生效可用 {online_registered_devices} 台，待确认纳管 {pending_discoveries} 台）。"
        )
    };

    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        ScanDevicesResponse {
            scanned_agents,
            online_agents,
            total_devices_observed,
            online_registered_devices,
            pending_discoveries,
            message,
        },
    )))
}

async fn list_agents(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<Vec<EdgeAgentSummaryDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let items = state.edge_agents.list_agents(&actor, &tenant_id).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn issue_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<IssueEdgeTokenRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<IssueEdgeTokenDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state
        .edge_agents
        .issue_token(&actor, &tenant_id, req)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn revoke_agent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(agent_id): Path<String>,
) -> Result<Json<ApiSuccess<AckBool>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    state
        .edge_agents
        .revoke_agent(&actor, &tenant_id, &agent_id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        AckBool { ok: true },
    )))
}

async fn ingest_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<InventorySnapshotRequest>,
) -> Result<Json<ApiSuccess<InventoryAckDto>>, AppError> {
    let edge_token = headers
        .get("x-edge-token")
        .and_then(|v| v.to_str().ok())
        .ok_or(AppError::AuthRequired)?;
    let dto = state.devices.ingest_snapshot(edge_token, req).await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn ingest_delta(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<InventoryDeltaRequest>,
) -> Result<Json<ApiSuccess<InventoryAckDto>>, AppError> {
    let edge_token = headers
        .get("x-edge-token")
        .and_then(|v| v.to_str().ok())
        .ok_or(AppError::AuthRequired)?;
    let dto = state.devices.ingest_delta(edge_token, req).await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn list_discoveries(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<Vec<DeviceDiscoveryDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let items = state.devices.list_discoveries(&actor, &tenant_id).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn dismiss_discovery(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<ApiSuccess<AckBool>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    state
        .devices
        .dismiss_discovery(&actor, &tenant_id, &id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        AckBool { ok: true },
    )))
}

async fn list_devices(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<DeviceListResponseDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let dto = state.devices.list_devices(&actor, &project_id).await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn register_device(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RegisterDeviceRequest>,
) -> Result<(StatusCode, HeaderMap, Json<ApiSuccess<RegisteredDeviceDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let dto = state
        .devices
        .register_device(&actor, &project_id, req)
        .await?;
    let hdrs = etag_headers(&dto.etag);
    Ok((
        StatusCode::CREATED,
        hdrs,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn patch_device(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<PatchDeviceRequest>,
) -> Result<(HeaderMap, Json<ApiSuccess<RegisteredDeviceDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let if_match = require_if_match(&headers)?;
    let dto = state
        .devices
        .patch_device(&actor, &project_id, &id, &if_match, req)
        .await?;
    let hdrs = etag_headers(&dto.etag);
    Ok((
        hdrs,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn transfer_device(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<TransferDeviceRequest>,
) -> Result<(HeaderMap, Json<ApiSuccess<RegisteredDeviceDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let if_match = require_if_match(&headers)?;
    let dto = state
        .devices
        .transfer_device(&actor, &project_id, &id, &if_match, req)
        .await?;
    let hdrs = etag_headers(&dto.etag);
    Ok((
        hdrs,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn deregister_device(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<ApiSuccess<AckBool>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    state
        .devices
        .deregister_device(&actor, &project_id, &id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        AckBool { ok: true },
    )))
}

async fn hygiene_ack(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<HygieneAckRequest>,
) -> Result<Json<ApiSuccess<HygieneAckResult>>, AppError> {
    let edge_token = headers
        .get("x-edge-token")
        .and_then(|v| v.to_str().ok())
        .ok_or(AppError::AuthRequired)?;
    let next_state = state
        .leases
        .confirm_hygiene_from_token(edge_token, req)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        HygieneAckResult { state: next_state },
    )))
}

async fn presign_refresh(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<PresignRefreshRequest>,
) -> Result<Json<ApiSuccess<PresignRefreshResponseDto>>, AppError> {
    let edge_token = headers
        .get("x-edge-token")
        .and_then(|v| v.to_str().ok())
        .ok_or(AppError::AuthRequired)?;
    let dto = state
        .leases
        .refresh_presigned_uploads(edge_token, req)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn list_test_devices(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<Vec<TestPoolDeviceDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let items = state.leases.list_test_devices(&actor, &project_id).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn acquire_lease(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<AcquireLeaseRequest>>,
) -> Result<(StatusCode, HeaderMap, Json<ApiSuccess<LeaseWithTicketDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let req = body.map(|Json(r)| r).unwrap_or(AcquireLeaseRequest {
        duration_minutes: 30,
    });
    let dto = state
        .leases
        .acquire_lease(&actor, &project_id, &id, req)
        .await?;
    let hdrs = etag_headers(&dto.lease.etag);
    Ok((
        StatusCode::CREATED,
        hdrs,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn renew_lease(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<RenewLeaseRequest>>,
) -> Result<(HeaderMap, Json<ApiSuccess<DeviceLeaseDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let if_match = require_if_match(&headers)?;
    let req = body
        .map(|Json(r)| r)
        .unwrap_or(RenewLeaseRequest { extend_minutes: 30 });
    let dto = state
        .leases
        .renew_lease(&actor, &project_id, &id, &if_match, req)
        .await?;
    let hdrs = etag_headers(&dto.etag);
    Ok((
        hdrs,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn release_lease(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<ReleaseLeaseQuery>,
) -> Result<Json<ApiSuccess<DeviceLeaseDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let dto = state
        .leases
        .release_lease(&actor, &project_id, &id, query.force_clear_quarantine)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn issue_viewport_ticket(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<IssueViewportTicketRequest>>,
) -> Result<Json<ApiSuccess<ViewportTicketDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let req = body.map(|Json(r)| r).unwrap_or(IssueViewportTicketRequest {
        requested_mode: "view_only".to_string(),
    });
    let dto = state
        .leases
        .issue_viewport_ticket(&actor, &project_id, &id, req)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}
