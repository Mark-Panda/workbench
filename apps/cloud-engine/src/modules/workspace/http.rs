use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use shared_protocol::ApiSuccess;

use crate::error::AppError;
use crate::modules::identity::domain::ActorContext;
use crate::modules::identity::http::request_id_from_headers;
use crate::modules::workspace::service::{ProjectOverviewDto, UnifiedInboxDto};
use crate::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/projects/{pid}/overview", get(get_project_overview))
        .route("/inbox", get(get_unified_inbox))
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

async fn get_project_overview(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(pid): Path<String>,
) -> Result<Json<ApiSuccess<ProjectOverviewDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let dto = state.workspace.get_project_overview(&actor, &pid).await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn get_unified_inbox(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<UnifiedInboxDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let project_id = headers
        .get("x-project-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let dto = state
        .workspace
        .get_unified_inbox(&actor, &tenant_id, project_id)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}
