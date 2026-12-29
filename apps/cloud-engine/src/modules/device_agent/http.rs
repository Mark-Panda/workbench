use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use shared_protocol::ApiSuccess;

use crate::error::AppError;
use crate::modules::agent_ops::multi_agent::ParallelFailureDiagnosisDto;
use crate::modules::agent_ops::wasm_assertions::{
    run_authorized_assertion, WasmAssertionRequest, WasmAssertionResult,
};
use crate::modules::device_agent::domain::{
    BatchRunDispatchDto, CreateDeviceTestCaseRequest, CreateTestCredentialRequest,
    DeviceAgentRunDto, DeviceSchedulePlanDto, DeviceTestCaseDto, StartBatchDeviceAgentRunRequest,
    StartDeviceAgentRunRequest, TestCredentialDto,
};
use crate::modules::device_agent::scheduler::SchedulePreviewRequest;
use crate::modules::identity::domain::ActorContext;
use crate::modules::identity::http::request_id_from_headers;
use crate::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/device-agent/cases",
            get(list_test_cases).post(create_test_case),
        )
        .route(
            "/device-agent/credentials",
            get(list_credentials).post(create_credential),
        )
        .route("/device-agent/credentials/{id}", delete(delete_credential))
        .route("/device-agent/runs", get(list_runs).post(start_run))
        .route("/device-agent/runs/batch", post(start_batch_runs))
        .route("/device-agent/schedule/plan", post(preview_schedule))
        .route(
            "/device-agent/wasm-assertions",
            post(run_wasm_assertion).layer(DefaultBodyLimit::max(512 * 1024)),
        )
        .route("/device-agent/runs/{run_id}", get(get_run))
        .route("/device-agent/runs/{run_id}/cancel", post(cancel_run))
        .route(
            "/device-agent/runs/{run_id}/diagnosis",
            post(diagnose_failed_run),
        )
        .route(
            "/device-agent/runs/{run_id}/artifacts/{artifact_id}",
            get(download_artifact),
        )
        .route(
            "/device-agent/runs/{run_id}/evidence-export",
            get(export_evidence_dossier),
        )
}

async fn run_wasm_assertion(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<WasmAssertionRequest>,
) -> Result<Json<ApiSuccess<WasmAssertionResult>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project = require_project_header(&headers)?;
    let result = run_authorized_assertion(&state.authz, &actor, &project, request).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        result,
    )))
}

fn require_project_header(headers: &HeaderMap) -> Result<String, AppError> {
    headers
        .get("x-project-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::BadRequest("X-Project-Id header is required".to_string()))
}

async fn diagnose_failed_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
) -> Result<Json<ApiSuccess<ParallelFailureDiagnosisDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let result = state
        .device_agent
        .diagnose_failed_run(&actor, &project_id, &run_id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        result,
    )))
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

async fn list_test_cases(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<Vec<DeviceTestCaseDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let items = state
        .device_agent
        .list_test_cases(&actor, &project_id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn create_test_case(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateDeviceTestCaseRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<DeviceTestCaseDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let dto = state
        .device_agent
        .create_test_case(&actor, &project_id, req)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn start_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<StartDeviceAgentRunRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<DeviceAgentRunDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let dto = state
        .device_agent
        .start_run(&actor, &project_id, req)
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn start_batch_runs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<StartBatchDeviceAgentRunRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<BatchRunDispatchDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let dto = state
        .device_agent
        .start_batch_runs(&actor, &project_id, req)
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn list_credentials(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<Vec<TestCredentialDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let items = state
        .device_agent
        .list_credentials(&actor, &project_id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn create_credential(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateTestCredentialRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<TestCredentialDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let dto = state
        .device_agent
        .create_credential(&actor, &project_id, req)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn delete_credential(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<ApiSuccess<serde_json::Value>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    state
        .device_agent
        .delete_credential(&actor, &project_id, &id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        serde_json::json!({ "deleted": true }),
    )))
}

async fn list_runs(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<Vec<DeviceAgentRunDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let items = state.device_agent.list_runs(&actor, &project_id).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn get_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
) -> Result<Json<ApiSuccess<DeviceAgentRunDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let dto = state
        .device_agent
        .get_run(&actor, &project_id, &run_id)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn cancel_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
) -> Result<Json<ApiSuccess<serde_json::Value>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let dto = state
        .device_agent
        .cancel_run(&actor, &project_id, &run_id)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

#[derive(Debug, Deserialize)]
struct EvidenceExportQuery {
    #[serde(default)]
    format: Option<String>,
}

async fn download_artifact(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((run_id, artifact_id)): Path<(String, String)>,
) -> Result<Response, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let (bytes, content_type, file_name) = state
        .device_agent
        .download_artifact(&actor, &project_id, &run_id, &artifact_id)
        .await?;
    let mut resp = Response::new(Body::from(bytes));
    if let Ok(val) = HeaderValue::from_str(&content_type) {
        resp.headers_mut().insert(CONTENT_TYPE, val);
    }
    if let Some(fname) = file_name.filter(|s| !s.is_empty()) {
        if !content_type.starts_with("image/") {
            if let Ok(val) = HeaderValue::from_str(&format!("attachment; filename=\"{fname}\"")) {
                resp.headers_mut().insert(CONTENT_DISPOSITION, val);
            }
        }
    }
    Ok(resp.into_response())
}

async fn export_evidence_dossier(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
    Query(query): Query<EvidenceExportQuery>,
) -> Result<Response, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let format = query.format.as_deref().unwrap_or("json");
    let (bytes, content_type, file_name) = state
        .device_agent
        .export_evidence_dossier(&actor, &project_id, &run_id, format)
        .await?;
    let mut resp = Response::new(Body::from(bytes));
    if let Ok(val) = HeaderValue::from_str(&content_type) {
        resp.headers_mut().insert(CONTENT_TYPE, val);
    }
    if let Ok(val) = HeaderValue::from_str(&format!("attachment; filename=\"{file_name}\"")) {
        resp.headers_mut().insert(CONTENT_DISPOSITION, val);
    }
    Ok(resp.into_response())
}

async fn preview_schedule(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SchedulePreviewRequest>,
) -> Result<Json<ApiSuccess<DeviceSchedulePlanDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project = require_project_header(&headers)?;
    let plan = state
        .device_agent
        .preview_schedule(&actor, &project, req)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        plan,
    )))
}
