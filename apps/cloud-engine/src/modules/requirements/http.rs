use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use shared_protocol::ApiSuccess;

use crate::error::AppError;
use crate::modules::identity::domain::ActorContext;
use crate::modules::identity::http::request_id_from_headers;
use crate::modules::requirements::import_jobs::ImportJobDto;
use crate::modules::requirements::service::{
    ApproveBaselineRequest, BaseSyncItemStatusDto, BaselineApprovalResultDto, DraftCaseSummaryDto,
    ExternalBaseEditRequest, ImportDocxResultDto, ImportFeishuDocxRequest, PrdDocumentSummaryDto,
    RequirementBaselineSummaryDto, ResplitPrdRequest, SyncOperationDto,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct WithdrawBaselineRequest {
    pub reason: String,
}

#[derive(Debug, Serialize)]
pub struct WithdrawAckDto {
    pub withdrawn: bool,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/prd", get(list_prd_documents))
        .route("/prd/import-feishu", post(import_feishu_docx))
        .route("/prd/import-jobs", get(list_import_jobs).post(queue_import_job))
        .route("/prd/{id}/resplit", post(resplit_prd))
        .route("/feishu/cases/pull-latest", post(pull_external_base_edit))
        .route(
            "/projects/{pid}/requirement-baselines",
            get(list_baselines).post(approve_baseline),
        )
        .route(
            "/projects/{pid}/requirement-baselines/{id}/withdraw",
            post(withdraw_baseline),
        )
        .route("/projects/{pid}/sync-operations", get(list_sync_operations))
        .route(
            "/projects/{pid}/sync-operations/{operation_key}/retry",
            post(retry_sync_operation),
        )
}

fn require_project_header(headers: &HeaderMap) -> Result<String, AppError> {
    headers
        .get("x-project-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::BadRequest("X-Project-Id header is required".to_string()))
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

async fn list_prd_documents(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<Vec<PrdDocumentSummaryDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let items = state
        .requirements
        .list_prd_documents(&actor, &project_id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn list_baselines(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(pid): Path<String>,
) -> Result<Json<ApiSuccess<Vec<RequirementBaselineSummaryDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let items = state.requirements.list_baselines(&actor, &pid).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn import_feishu_docx(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ImportFeishuDocxRequest>,
) -> Result<Json<ApiSuccess<ImportDocxResultDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let dto = state
        .requirements
        .import_docx_and_draft_cases(&actor, &project_id, req)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn queue_import_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ImportFeishuDocxRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<ImportJobDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let job = state.requirements.queue_import_job(&actor, &project_id, req).await?;
    Ok((StatusCode::ACCEPTED, Json(ApiSuccess::ok(request_id_from_headers(&headers), job))))
}

async fn list_import_jobs(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<Vec<ImportJobDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let jobs = state.requirements.list_import_jobs(&actor, &project_id).await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), jobs)))
}

async fn resplit_prd(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(prd_id): Path<String>,
    Json(req): Json<ResplitPrdRequest>,
) -> Result<Json<ApiSuccess<PrdDocumentSummaryDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let dto = state
        .requirements
        .resplit_prd_with_agent(&actor, &project_id, &prd_id, req)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn approve_baseline(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(pid): Path<String>,
    Json(req): Json<ApproveBaselineRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<BaselineApprovalResultDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let dto = state
        .requirements
        .approve_baseline_and_sync_base(&actor, &pid, req)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn withdraw_baseline(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((pid, baseline_id)): Path<(String, String)>,
    Json(req): Json<WithdrawBaselineRequest>,
) -> Result<Json<ApiSuccess<WithdrawAckDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    state
        .requirements
        .withdraw_baseline(&actor, &pid, &baseline_id, &req.reason)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        WithdrawAckDto { withdrawn: true },
    )))
}

async fn pull_external_base_edit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ExternalBaseEditRequest>,
) -> Result<Json<ApiSuccess<DraftCaseSummaryDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let dto = state
        .requirements
        .pull_external_base_edit(&actor, &project_id, req)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn list_sync_operations(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(pid): Path<String>,
) -> Result<Json<ApiSuccess<Vec<SyncOperationDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let ops = state
        .requirements
        .list_sync_operations(&actor, &pid)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), ops)))
}

async fn retry_sync_operation(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((pid, operation_key)): Path<(String, String)>,
) -> Result<Json<ApiSuccess<BaseSyncItemStatusDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let dto = state
        .requirements
        .retry_or_reconcile_base_sync(&actor, &pid, &operation_key)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}
