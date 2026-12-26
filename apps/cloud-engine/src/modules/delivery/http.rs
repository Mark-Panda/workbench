use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use shared_protocol::ApiSuccess;

use crate::error::AppError;
use crate::modules::delivery::service::{
    CandidateDetailDto, GateEvaluationResultDto, PreDeploymentCheckRequest,
    PreDeploymentCheckResultDto, RegisterCandidateRequest,
};
use crate::modules::identity::domain::ActorContext;
use crate::modules::identity::http::request_id_from_headers;
use crate::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/projects/{pid}/release-candidates",
            get(list_candidates).post(register_candidate),
        )
        .route(
            "/projects/{pid}/release-candidates/{id}",
            get(get_candidate),
        )
        .route(
            "/projects/{pid}/release-candidates/{id}/evaluate",
            post(evaluate_gate),
        )
        .route(
            "/projects/{pid}/release-candidates/{id}/deployment-checks",
            post(verify_deployment_check),
        )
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

async fn list_candidates(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(pid): Path<String>,
) -> Result<Json<ApiSuccess<Vec<CandidateDetailDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let items = state.delivery.list_candidates(&actor, &pid).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn register_candidate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(pid): Path<String>,
    Json(req): Json<RegisterCandidateRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<CandidateDetailDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let dto = state.delivery.register_candidate(&actor, &pid, req).await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn get_candidate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((pid, cid)): Path<(String, String)>,
) -> Result<Json<ApiSuccess<CandidateDetailDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let dto = state.delivery.get_candidate(&actor, &pid, &cid).await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn evaluate_gate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((pid, cid)): Path<(String, String)>,
) -> Result<Json<ApiSuccess<GateEvaluationResultDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let dto = state.delivery.evaluate_gate(&actor, &pid, &cid).await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn verify_deployment_check(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((pid, cid)): Path<(String, String)>,
    Json(req): Json<PreDeploymentCheckRequest>,
) -> Result<Json<ApiSuccess<PreDeploymentCheckResultDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let dto = state
        .delivery
        .verify_pre_deployment_check(&actor, &pid, &cid, req)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}
