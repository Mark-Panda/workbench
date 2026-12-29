use axum::extract::{Path, State};
use axum::http::header::{ETAG, IF_MATCH};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use shared_protocol::ApiSuccess;

use crate::error::AppError;
use crate::modules::authz::domain::{format_revision_etag, parse_revision_etag};
use crate::modules::identity::domain::ActorContext;
use crate::modules::identity::http::request_id_from_headers;
use crate::modules::requirements::case_edit::{
    ApplyCaseProposalRequest, CaseChangeProposalRejectDto, CaseEditSessionDto,
    CaseEditSessionSummaryDto, CreateCaseEditSessionRequest, ProposalApplyResultDto,
    SendCaseEditMessageRequest,
};
use crate::modules::requirements::case_editing::{
    ArchiveTestCaseRequest, ResolveSyncConflictRequest, SyncConflictDetailDto,
    TestCaseEditResultDto, TestCaseRevisionDto, UpdateTestCaseRequest,
};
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
        .route(
            "/prd/{id}/case-edit-sessions",
            get(list_case_edit_sessions).post(create_case_edit_session),
        )
        .route("/case-edit-sessions/{session_id}", get(get_case_edit_session))
        .route(
            "/case-edit-sessions/{session_id}/messages",
            post(send_case_edit_message),
        )
        .route(
            "/case-change-proposals/{proposal_id}/apply",
            post(apply_case_change_proposal),
        )
        .route(
            "/case-change-proposals/{proposal_id}/reject",
            post(reject_case_change_proposal),
        )
        .route("/case-edit-agent/eval", post(eval_case_edit_agent))
        .route("/test-cases/{id}", patch(update_test_case))
        .route("/test-cases/{id}/preflight", post(preflight_test_case))
        .route("/test-cases/{id}/archive", post(archive_test_case))
        .route("/test-cases/{id}/revisions", get(list_test_case_revisions))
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
        .route(
            "/projects/{pid}/sync-operations/{operation_key}/resolve",
            post(resolve_sync_conflict),
        )
        .route(
            "/projects/{pid}/sync-operations/{operation_key}/conflict",
            get(get_sync_conflict),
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

fn resolve_expected_revision(
    headers: &HeaderMap,
    body_expected: Option<i32>,
) -> Result<i32, AppError> {
    let header_rev = match headers.get(IF_MATCH).and_then(|v| v.to_str().ok()) {
        Some(raw) => Some(parse_revision_etag(raw).ok_or(AppError::PreconditionFailed)?),
        None => None,
    };
    match (header_rev, body_expected) {
        (Some(h), Some(b)) if h != i64::from(b) => Err(AppError::PreconditionFailed),
        (Some(h), _) => i32::try_from(h).map_err(|_| AppError::PreconditionFailed),
        (None, Some(b)) => Ok(b),
        (None, None) => Err(AppError::PreconditionRequired(
            "If-Match header or expected_revision is required".to_string(),
        )),
    }
}

fn etag_headers(revision: i32) -> HeaderMap {
    let mut map = HeaderMap::new();
    if let Ok(val) = HeaderValue::from_str(&format_revision_etag(i64::from(revision))) {
        map.insert(ETAG, val);
    }
    map
}

async fn update_test_case(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(case_id): Path<String>,
    Json(mut req): Json<UpdateTestCaseRequest>,
) -> Result<(HeaderMap, Json<ApiSuccess<TestCaseEditResultDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let expected = resolve_expected_revision(&headers, req.expected_revision)?;
    req.expected_revision = Some(expected);
    let result = state
        .requirements
        .update_test_case(&actor, &project_id, &case_id, req)
        .await?;
    Ok((
        etag_headers(result.case.revision),
        Json(ApiSuccess::ok(request_id_from_headers(&headers), result)),
    ))
}

async fn archive_test_case(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(case_id): Path<String>,
    Json(mut req): Json<ArchiveTestCaseRequest>,
) -> Result<(HeaderMap, Json<ApiSuccess<TestCaseEditResultDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let expected = resolve_expected_revision(&headers, req.expected_revision)?;
    req.expected_revision = Some(expected);
    let result = state
        .requirements
        .archive_test_case(&actor, &project_id, &case_id, req)
        .await?;
    Ok((
        etag_headers(result.case.revision),
        Json(ApiSuccess::ok(request_id_from_headers(&headers), result)),
    ))
}

async fn list_test_case_revisions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(case_id): Path<String>,
) -> Result<Json<ApiSuccess<Vec<TestCaseRevisionDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let items = state
        .requirements
        .list_test_case_revisions(&actor, &project_id, &case_id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn resolve_sync_conflict(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((pid, operation_key)): Path<(String, String)>,
    Json(req): Json<ResolveSyncConflictRequest>,
) -> Result<Json<ApiSuccess<TestCaseEditResultDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let result = state
        .requirements
        .resolve_sync_conflict(&actor, &pid, &operation_key, req)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        result,
    )))
}

async fn create_case_edit_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(prd_id): Path<String>,
    Json(req): Json<CreateCaseEditSessionRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<CaseEditSessionDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let dto = state
        .requirements
        .create_case_edit_session(&actor, &project_id, &prd_id, req)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn list_case_edit_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(prd_id): Path<String>,
) -> Result<Json<ApiSuccess<Vec<CaseEditSessionSummaryDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let items = state
        .requirements
        .list_case_edit_sessions(&actor, &project_id, &prd_id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn get_case_edit_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Result<Json<ApiSuccess<CaseEditSessionDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let dto = state
        .requirements
        .get_case_edit_session(&actor, &project_id, &session_id)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn send_case_edit_message(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    Json(req): Json<SendCaseEditMessageRequest>,
) -> Result<Json<ApiSuccess<CaseEditSessionDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let dto = state
        .requirements
        .send_case_edit_message(&actor, &project_id, &session_id, req)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn apply_case_change_proposal(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(proposal_id): Path<String>,
    Json(req): Json<ApplyCaseProposalRequest>,
) -> Result<Json<ApiSuccess<ProposalApplyResultDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let result = state
        .requirements
        .apply_case_change_proposal(&actor, &project_id, &proposal_id, req)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        result,
    )))
}

async fn reject_case_change_proposal(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(proposal_id): Path<String>,
) -> Result<Json<ApiSuccess<CaseChangeProposalRejectDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let result = state
        .requirements
        .reject_case_change_proposal(&actor, &project_id, &proposal_id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        result,
    )))
}

async fn get_sync_conflict(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((pid, operation_key)): Path<(String, String)>,
) -> Result<Json<ApiSuccess<SyncConflictDetailDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let detail = state
        .requirements
        .get_sync_conflict(&actor, &pid, &operation_key)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        detail,
    )))
}

async fn preflight_test_case(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(case_id): Path<String>,
) -> Result<Json<ApiSuccess<crate::modules::test_runs::preflight::CasePreflightResult>>, AppError>
{
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let result = state
        .requirements
        .preflight_test_case(&actor, &project_id, &case_id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        result,
    )))
}

async fn eval_case_edit_agent(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<
    Json<ApiSuccess<crate::modules::requirements::case_edit_eval::CaseEditEvalSummary>>,
    AppError,
> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let summary = state
        .requirements
        .evaluate_case_edit_agent(&actor, &project_id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        summary,
    )))
}
