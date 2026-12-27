use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use shared_protocol::ApiSuccess;

use crate::error::AppError;
use crate::modules::agent_ops::evaluation::{EvaluateTraceRequest, TraceEvaluationResult};
use crate::modules::agent_ops::graph_time_travel::TimeTravelForkResult;
use crate::modules::agent_ops::service::{
    AgentRunTraceDetailDto, DecideToolApprovalRequest, ListAgentRunsFilter,
    ListAgentRunsResponseDto, ResumeAgentRunRequest, StartAgentRunRequest,
    UpdateRunVisibilityRequest,
};
use crate::modules::identity::domain::ActorContext;
use crate::modules::identity::http::request_id_from_headers;
use crate::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/hub/agents/{id}/runs", post(start_agent_run))
        .route("/ops/traces/runs", get(list_agent_runs))
        .route("/ops/traces/runs/{run_id}", get(get_agent_run_trace))
        .route(
            "/ops/traces/runs/{run_id}/checkpoints/{step}/preview",
            post(preview_checkpoint),
        )
        .route(
            "/ops/traces/runs/{run_id}/evaluations",
            post(evaluate_trace),
        )
        .route(
            "/ops/traces/runs/{run_id}/approvals/{approval_id}/decide",
            post(decide_tool_approval),
        )
        .route(
            "/ops/traces/runs/{run_id}/resume",
            post(resume_run_with_guidance),
        )
        .route("/ops/traces/runs/{run_id}/share", post(set_run_visibility))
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

async fn start_agent_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(agent_id): Path<String>,
    Json(req): Json<StartAgentRunRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<AgentRunTraceDetailDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let detail = state
        .agent_ops
        .start_agent_run(&actor, &pid, &agent_id, req)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), detail)),
    ))
}

async fn list_agent_runs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(filter): Query<ListAgentRunsFilter>,
) -> Result<Json<ApiSuccess<ListAgentRunsResponseDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let resp = state
        .agent_ops
        .list_agent_runs(&actor, &pid, filter)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        resp,
    )))
}

async fn get_agent_run_trace(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
) -> Result<Json<ApiSuccess<AgentRunTraceDetailDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let detail = state
        .agent_ops
        .get_agent_run_trace(&actor, &pid, &run_id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        detail,
    )))
}

async fn decide_tool_approval(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((run_id, approval_id)): Path<(String, String)>,
    Json(req): Json<DecideToolApprovalRequest>,
) -> Result<Json<ApiSuccess<AgentRunTraceDetailDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let detail = state
        .agent_ops
        .decide_tool_approval(&actor, &pid, &run_id, &approval_id, req)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        detail,
    )))
}

async fn preview_checkpoint(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((run_id, step)): Path<(String, i32)>,
) -> Result<Json<ApiSuccess<TimeTravelForkResult>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let preview = state
        .agent_ops
        .preview_historical_checkpoint(&actor, &pid, &run_id, step)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        preview,
    )))
}

async fn evaluate_trace(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
    Json(request): Json<EvaluateTraceRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<TraceEvaluationResult>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let result = state
        .agent_ops
        .evaluate_completed_trace(&actor, &pid, &run_id, request)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), result)),
    ))
}

async fn resume_run_with_guidance(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
    Json(req): Json<ResumeAgentRunRequest>,
) -> Result<Json<ApiSuccess<AgentRunTraceDetailDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let detail = state
        .agent_ops
        .resume_run_with_guidance(&actor, &pid, &run_id, req)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        detail,
    )))
}

async fn set_run_visibility(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
    Json(req): Json<UpdateRunVisibilityRequest>,
) -> Result<Json<ApiSuccess<AgentRunTraceDetailDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = require_project_header(&headers)?;
    let detail = state
        .agent_ops
        .set_run_visibility(&actor, &pid, &run_id, req)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        detail,
    )))
}
