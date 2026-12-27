use axum::extract::{Path, Query, State};
use axum::http::header::{ETAG, IF_MATCH};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use shared_protocol::ApiSuccess;

use crate::error::AppError;
use crate::modules::identity::domain::ActorContext;
use crate::modules::identity::http::request_id_from_headers;
use crate::modules::models::service::{
    CreateModelRequest, CreateProviderRequest, DiscoverProviderModelsDto, HubModelCatalogDto,
    LlmCheckDto, LlmModelDto, LlmProviderDto, LlmRoutingDto, ModelBenchmarkResult,
    PatchModelRequest, PatchProviderRequest, RotateCredentialRequest, UpdateRoutingRequest,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
struct HubModelsQuery {
    profile: Option<String>,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/governance/llm-providers",
            get(list_providers).post(create_provider),
        )
        .route("/governance/llm-providers/{id}", patch(patch_provider))
        .route("/governance/llm-providers/{id}/check", post(check_provider))
        .route(
            "/governance/llm-providers/{id}/discover-models",
            post(discover_provider_models),
        )
        .route(
            "/governance/llm-providers/{id}/rotate-credential",
            post(rotate_credential),
        )
        .route(
            "/governance/llm-providers/{id}/revoke-credential",
            post(revoke_credential),
        )
        .route(
            "/governance/llm-models",
            get(list_models).post(create_model),
        )
        .route("/governance/llm-models/{id}", patch(patch_model))
        .route("/governance/llm-models/{id}/check", post(check_model))
        .route(
            "/governance/llm-models/{id}/benchmark",
            get(latest_model_benchmark).post(run_model_benchmark),
        )
        .route("/governance/llm-checks/{check_id}", get(get_check))
        .route("/governance/llm-routing", get(get_routing).put(put_routing))
        .route("/hub/models", get(list_hub_models))
}

async fn run_model_benchmark(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<ApiSuccess<ModelBenchmarkResult>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant = require_tenant_header(&headers)?;
    let project = require_project_header(&headers)?;
    let result = state
        .models
        .run_model_benchmark(&actor, &tenant, &project, &id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        result,
    )))
}

async fn latest_model_benchmark(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<ApiSuccess<Option<ModelBenchmarkResult>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant = require_tenant_header(&headers)?;
    let project = require_project_header(&headers)?;
    let result = state
        .models
        .latest_model_benchmark(&actor, &tenant, &project, &id)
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

async fn list_providers(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<Vec<LlmProviderDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let items = state.models.list_providers(&actor, &tenant_id).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn create_provider(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateProviderRequest>,
) -> Result<(StatusCode, HeaderMap, Json<ApiSuccess<LlmProviderDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state
        .models
        .create_provider(&actor, &tenant_id, req)
        .await?;
    let hdrs = etag_headers(&dto.etag);
    Ok((
        StatusCode::CREATED,
        hdrs,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn patch_provider(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<PatchProviderRequest>,
) -> Result<(HeaderMap, Json<ApiSuccess<LlmProviderDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let if_match = require_if_match(&headers)?;
    let dto = state
        .models
        .patch_provider(&actor, &tenant_id, &id, &if_match, req)
        .await?;
    let hdrs = etag_headers(&dto.etag);
    Ok((
        hdrs,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn check_provider(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<ApiSuccess<LlmCheckDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state.models.check_provider(&actor, &tenant_id, &id).await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn discover_provider_models(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<ApiSuccess<DiscoverProviderModelsDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state
        .models
        .discover_provider_models(&actor, &tenant_id, &id)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn rotate_credential(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<RotateCredentialRequest>,
) -> Result<(HeaderMap, Json<ApiSuccess<LlmProviderDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let if_match = require_if_match(&headers)?;
    let dto = state
        .models
        .rotate_provider_credential(&actor, &tenant_id, &id, &if_match, req)
        .await?;
    let hdrs = etag_headers(&dto.etag);
    Ok((
        hdrs,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn revoke_credential(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<(HeaderMap, Json<ApiSuccess<LlmProviderDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let if_match = require_if_match(&headers)?;
    let dto = state
        .models
        .revoke_provider_credential(&actor, &tenant_id, &id, &if_match)
        .await?;
    let hdrs = etag_headers(&dto.etag);
    Ok((
        hdrs,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn list_models(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<Vec<LlmModelDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let items = state.models.list_models(&actor, &tenant_id).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn create_model(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateModelRequest>,
) -> Result<(StatusCode, HeaderMap, Json<ApiSuccess<LlmModelDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state.models.create_model(&actor, &tenant_id, req).await?;
    let hdrs = etag_headers(&dto.etag);
    Ok((
        StatusCode::CREATED,
        hdrs,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn patch_model(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<PatchModelRequest>,
) -> Result<(HeaderMap, Json<ApiSuccess<LlmModelDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let if_match = require_if_match(&headers)?;
    let dto = state
        .models
        .patch_model(&actor, &tenant_id, &id, &if_match, req)
        .await?;
    let hdrs = etag_headers(&dto.etag);
    Ok((
        hdrs,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn check_model(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<ApiSuccess<LlmCheckDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state.models.check_model(&actor, &tenant_id, &id).await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn get_check(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(check_id): Path<String>,
) -> Result<Json<ApiSuccess<LlmCheckDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state
        .models
        .get_check(&actor, &tenant_id, &check_id)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn get_routing(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<(HeaderMap, Json<ApiSuccess<LlmRoutingDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state.models.get_routing(&actor, &tenant_id).await?;
    let hdrs = etag_headers(&dto.etag);
    Ok((
        hdrs,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn put_routing(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<UpdateRoutingRequest>,
) -> Result<(HeaderMap, Json<ApiSuccess<LlmRoutingDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let if_match = require_if_match(&headers)?;
    let dto = state
        .models
        .put_routing(&actor, &tenant_id, &if_match, req)
        .await?;
    let hdrs = etag_headers(&dto.etag);
    Ok((
        hdrs,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn list_hub_models(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HubModelsQuery>,
) -> Result<Json<ApiSuccess<HubModelCatalogDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let dto = state
        .models
        .list_hub_models_for_project(&actor, &project_id, query.profile.as_deref())
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}
