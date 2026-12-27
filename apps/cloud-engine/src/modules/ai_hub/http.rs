use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Serialize;
use shared_protocol::ApiSuccess;

use crate::error::AppError;
use crate::modules::ai_hub::service::{
    AgentDto, DebugRunAgentRequest, DebugRunAgentResponseDto, DiscoverMcpToolsRequest,
    McpProbeResultDto, McpServerDto, SkillDto, UpsertAgentRequest, UpsertMcpServerRequest,
    UpsertSkillRequest,
};
use crate::modules::identity::domain::ActorContext;
use crate::modules::identity::http::request_id_from_headers;
use crate::AppState;

#[derive(Debug, Serialize)]
struct DeleteAck {
    deleted: bool,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/hub/agents", get(list_agents).post(create_agent))
        .route("/hub/agents/{id}", put(update_agent).delete(delete_agent))
        .route("/hub/agents/{id}/clone", post(clone_agent))
        .route("/hub/agents/{id}/debug-run", post(debug_run_agent))
        .route("/hub/skills", get(list_skills).post(create_skill))
        .route("/hub/skills/{id}", put(update_skill).delete(delete_skill))
        .route(
            "/hub/mcp-servers",
            get(list_mcp_servers).post(create_mcp_server),
        )
        .route(
            "/hub/mcp-servers/{id}",
            put(update_mcp_server).delete(delete_mcp_server),
        )
        .route(
            "/hub/mcp-servers/discover-tools",
            post(discover_mcp_tools),
        )
        .route("/hub/mcp-servers/{id}/probe", post(probe_mcp_server))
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

fn require_project_header(headers: &HeaderMap) -> Result<String, AppError> {
    headers
        .get("x-project-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::BadRequest("X-Project-Id header is required".to_string()))
}

async fn list_agents(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<Vec<AgentDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let items = state.ai_hub.list_agents(&actor, &pid).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn create_agent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<UpsertAgentRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<AgentDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let dto = state.ai_hub.create_agent(&actor, &pid, req).await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn update_agent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<UpsertAgentRequest>,
) -> Result<Json<ApiSuccess<AgentDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let dto = state.ai_hub.update_agent(&actor, &pid, &id, req).await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn clone_agent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<ApiSuccess<AgentDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let dto = state.ai_hub.clone_agent(&actor, &pid, &id).await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn delete_agent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<ApiSuccess<DeleteAck>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    state.ai_hub.delete_agent(&actor, &pid, &id).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        DeleteAck { deleted: true },
    )))
}

async fn debug_run_agent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<DebugRunAgentRequest>,
) -> Result<Json<ApiSuccess<DebugRunAgentResponseDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let dto = state.ai_hub.debug_run_agent(&actor, &pid, &id, req).await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn list_skills(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<Vec<SkillDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let items = state.ai_hub.list_skills(&actor, &pid).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn create_skill(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<UpsertSkillRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<SkillDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let dto = state.ai_hub.create_skill(&actor, &pid, req).await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn update_skill(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<UpsertSkillRequest>,
) -> Result<Json<ApiSuccess<SkillDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let dto = state.ai_hub.update_skill(&actor, &pid, &id, req).await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn delete_skill(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<ApiSuccess<DeleteAck>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    state.ai_hub.delete_skill(&actor, &pid, &id).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        DeleteAck { deleted: true },
    )))
}

async fn list_mcp_servers(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<Vec<McpServerDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let items = state.ai_hub.list_mcp_servers(&actor, &pid).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn create_mcp_server(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<UpsertMcpServerRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<McpServerDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let dto = state.ai_hub.create_mcp_server(&actor, &pid, req).await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn update_mcp_server(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<UpsertMcpServerRequest>,
) -> Result<Json<ApiSuccess<McpServerDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let dto = state
        .ai_hub
        .update_mcp_server(&actor, &pid, &id, req)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn delete_mcp_server(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<ApiSuccess<DeleteAck>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    state.ai_hub.delete_mcp_server(&actor, &pid, &id).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        DeleteAck { deleted: true },
    )))
}

async fn discover_mcp_tools(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<DiscoverMcpToolsRequest>,
) -> Result<Json<ApiSuccess<McpProbeResultDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let dto = state.ai_hub.discover_mcp_tools(&actor, &pid, req).await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn probe_mcp_server(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<ApiSuccess<McpProbeResultDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let dto = state.ai_hub.probe_mcp_server(&actor, &pid, &id).await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}
