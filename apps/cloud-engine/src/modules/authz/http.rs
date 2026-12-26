use axum::extract::{Path, Query, State};
use axum::http::header::{ETAG, IF_MATCH, IF_NONE_MATCH};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use shared_protocol::ApiSuccess;

use crate::error::AppError;
use crate::modules::authz::domain::{
    format_revision_etag, parse_revision_etag, PermissionOverrideItem, ProjectAssignmentSpec,
    ProjectRole, TenantRole,
};
use crate::modules::authz::repo::{InvitationSummaryDto, ProjectMemberDto, ProjectSummaryDto};
use crate::modules::authz::service::{AuditLogListDto, MyPermissionsDto};
use crate::modules::identity::http::{extract_user_actor, request_id_from_headers};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct CreateProjectRequest {
    pub key_code: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub initial_maintainer_user_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateInvitationRequest {
    pub email: String,
    #[serde(default = "default_member_role")]
    pub tenant_role: TenantRole,
    #[serde(default)]
    pub project_assignments: Vec<ProjectAssignmentSpec>,
}

fn default_member_role() -> TenantRole {
    TenantRole::Member
}

#[derive(Debug, Deserialize)]
pub struct AcceptInvitationRequest {
    pub invitation_code: String,
}

#[derive(Debug, Serialize)]
pub struct AcceptInvitationResponseDto {
    pub tenant_id: String,
    pub project_assignments: Vec<ProjectAssignmentSpec>,
}

#[derive(Debug, Deserialize)]
pub struct UpsertProjectMemberRequest {
    pub project_role: ProjectRole,
}

#[derive(Debug, Deserialize)]
pub struct ReplacePermissionsRequest {
    pub overrides: Vec<PermissionOverrideItem>,
    pub reason: String,
}

#[derive(Debug, Serialize)]
pub struct RevisionAckDto {
    pub authz_revision: i64,
}

#[derive(Debug, Deserialize)]
pub struct AuditLogsQuery {
    #[serde(default = "default_audit_limit")]
    pub limit: i64,
    #[serde(default)]
    pub verify_hash_chain: bool,
}

fn default_audit_limit() -> i64 {
    50
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/tenants/current/projects", get(list_my_projects))
        .route(
            "/tenants/current/invitations",
            get(list_invitations).post(create_invitation),
        )
        .route("/account/invitations/accept", post(accept_invitation))
        .route("/projects", post(create_project))
        .route("/projects/{pid}/my-permissions", get(get_my_permissions))
        .route("/projects/{pid}/members", get(list_project_members))
        .route(
            "/projects/{pid}/members/{uid}",
            put(upsert_project_member).delete(remove_project_member),
        )
        .route(
            "/projects/{pid}/members/{uid}/permissions",
            get(get_member_permissions).put(replace_member_permissions),
        )
        .route("/governance/audit-logs", get(list_audit_logs))
}

fn require_tenant_header(headers: &HeaderMap) -> Result<String, AppError> {
    headers
        .get("x-tenant-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::BadRequest("X-Tenant-Id header is required".to_string()))
}

fn require_if_match_revision(headers: &HeaderMap) -> Result<i64, AppError> {
    let raw = headers
        .get(IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| AppError::PreconditionRequired("If-Match header is required".to_string()))?;
    parse_revision_etag(raw).ok_or(AppError::PreconditionFailed)
}

fn etag_header_map(revision: i64) -> HeaderMap {
    let mut map = HeaderMap::new();
    if let Ok(val) = HeaderValue::from_str(&format_revision_etag(revision)) {
        map.insert(ETAG, val);
    }
    map
}

async fn list_my_projects(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<Vec<ProjectSummaryDto>>>, AppError> {
    let actor = extract_user_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let items = state.authz.list_my_projects(&actor, &tenant_id).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn create_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateProjectRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<ProjectSummaryDto>>), AppError> {
    let actor = extract_user_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let project = state
        .authz
        .create_project(
            &actor,
            &tenant_id,
            &req.key_code,
            &req.name,
            req.description,
            req.initial_maintainer_user_id,
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), project)),
    ))
}

async fn list_invitations(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<Vec<InvitationSummaryDto>>>, AppError> {
    let actor = extract_user_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let items = state.authz.list_invitations(&actor, &tenant_id).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn create_invitation(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateInvitationRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<InvitationSummaryDto>>), AppError> {
    let actor = extract_user_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let inv = state
        .authz
        .create_invitation(
            &actor,
            &tenant_id,
            &req.email,
            req.tenant_role,
            req.project_assignments,
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), inv)),
    ))
}

async fn accept_invitation(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<AcceptInvitationRequest>,
) -> Result<Json<ApiSuccess<AcceptInvitationResponseDto>>, AppError> {
    let actor = extract_user_actor(&state, &headers).await?;
    let (tenant_id, project_assignments) = state
        .authz
        .accept_invitation(&actor, &req.invitation_code)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        AcceptInvitationResponseDto {
            tenant_id,
            project_assignments,
        },
    )))
}

async fn get_my_permissions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(pid): Path<String>,
) -> Result<(HeaderMap, Json<ApiSuccess<MyPermissionsDto>>), AppError> {
    let actor = extract_user_actor(&state, &headers).await?;
    let perms = state.authz.get_my_permissions(&actor, &pid).await?;
    let resp_headers = etag_header_map(perms.authz_revision);
    Ok((
        resp_headers,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), perms)),
    ))
}

async fn list_project_members(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(pid): Path<String>,
) -> Result<(HeaderMap, Json<ApiSuccess<Vec<ProjectMemberDto>>>), AppError> {
    let actor = extract_user_actor(&state, &headers).await?;
    let (rev, members) = state.authz.list_project_members(&actor, &pid).await?;
    Ok((
        etag_header_map(rev),
        Json(ApiSuccess::ok(request_id_from_headers(&headers), members)),
    ))
}

async fn upsert_project_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((pid, uid)): Path<(String, String)>,
    Json(req): Json<UpsertProjectMemberRequest>,
) -> Result<(HeaderMap, Json<ApiSuccess<RevisionAckDto>>), AppError> {
    let actor = extract_user_actor(&state, &headers).await?;
    let if_none_match = headers
        .get(IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim() == "*")
        .unwrap_or(false);
    let expected_revision = if let Some(raw) = headers.get(IF_MATCH).and_then(|v| v.to_str().ok()) {
        Some(parse_revision_etag(raw).ok_or(AppError::PreconditionFailed)?)
    } else {
        None
    };

    let new_rev = state
        .authz
        .upsert_project_member(
            &actor,
            &pid,
            &uid,
            req.project_role,
            expected_revision,
            if_none_match,
        )
        .await?;
    Ok((
        etag_header_map(new_rev),
        Json(ApiSuccess::ok(
            request_id_from_headers(&headers),
            RevisionAckDto {
                authz_revision: new_rev,
            },
        )),
    ))
}

async fn remove_project_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((pid, uid)): Path<(String, String)>,
) -> Result<(HeaderMap, Json<ApiSuccess<RevisionAckDto>>), AppError> {
    let actor = extract_user_actor(&state, &headers).await?;
    let expected_rev = require_if_match_revision(&headers)?;
    let new_rev = state
        .authz
        .remove_project_member(&actor, &pid, &uid, expected_rev)
        .await?;
    Ok((
        etag_header_map(new_rev),
        Json(ApiSuccess::ok(
            request_id_from_headers(&headers),
            RevisionAckDto {
                authz_revision: new_rev,
            },
        )),
    ))
}

async fn get_member_permissions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((pid, uid)): Path<(String, String)>,
) -> Result<(HeaderMap, Json<ApiSuccess<Vec<PermissionOverrideItem>>>), AppError> {
    let actor = extract_user_actor(&state, &headers).await?;
    let (rev, overrides) = state
        .authz
        .get_member_permissions(&actor, &pid, &uid)
        .await?;
    Ok((
        etag_header_map(rev),
        Json(ApiSuccess::ok(request_id_from_headers(&headers), overrides)),
    ))
}

async fn replace_member_permissions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((pid, uid)): Path<(String, String)>,
    Json(req): Json<ReplacePermissionsRequest>,
) -> Result<(HeaderMap, Json<ApiSuccess<RevisionAckDto>>), AppError> {
    let actor = extract_user_actor(&state, &headers).await?;
    let expected_rev = require_if_match_revision(&headers)?;
    let new_rev = state
        .authz
        .replace_member_permissions(&actor, &pid, &uid, req.overrides, &req.reason, expected_rev)
        .await?;
    Ok((
        etag_header_map(new_rev),
        Json(ApiSuccess::ok(
            request_id_from_headers(&headers),
            RevisionAckDto {
                authz_revision: new_rev,
            },
        )),
    ))
}

async fn list_audit_logs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AuditLogsQuery>,
) -> Result<Json<ApiSuccess<AuditLogListDto>>, AppError> {
    let actor = extract_user_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state
        .authz
        .list_audit_logs(&actor, &tenant_id, query.limit, query.verify_hash_chain)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}
