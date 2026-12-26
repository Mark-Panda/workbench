use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Serialize;
use shared_protocol::ApiSuccess;

use crate::error::AppError;
use crate::modules::identity::domain::ActorContext;
use crate::modules::identity::http::request_id_from_headers;
use crate::modules::memories::service::{
    CreateMemoryRequest, CreateMemoryResultDto, ExtractFromRunRequest, ExtractFromRunResultDto,
    ListMemoriesQuery, ListMemoriesResponseDto, LongTermMemoryDto, SearchMemoriesQuery,
    SearchMemoriesResponseDto, UpdateMemoryRequest,
};
use crate::AppState;

#[derive(Debug, Serialize)]
struct DeleteAck {
    deleted: bool,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/hub/memories", get(list_memories).post(create_memory))
        .route("/hub/memories/search", get(search_memories))
        .route("/hub/memories/extract-from-run", post(extract_from_run))
        .route(
            "/hub/memories/{mem_id}",
            patch(update_memory).delete(delete_memory),
        )
        .route(
            "/hub/memories/{mem_id}/promote",
            post(promote_memory_to_project),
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

fn opt_header<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    headers
        .get(key)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

async fn list_memories(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ListMemoriesQuery>,
) -> Result<Json<ApiSuccess<ListMemoriesResponseDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let res = state
        .memories
        .list_memories(
            &actor,
            opt_header(&headers, "x-project-id"),
            opt_header(&headers, "x-tenant-id"),
            query,
        )
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        res,
    )))
}

async fn create_memory(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateMemoryRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<CreateMemoryResultDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let res = state
        .memories
        .create_memory(
            &actor,
            opt_header(&headers, "x-project-id"),
            opt_header(&headers, "x-tenant-id"),
            req,
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), res)),
    ))
}

async fn search_memories(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<SearchMemoriesQuery>,
) -> Result<Json<ApiSuccess<SearchMemoriesResponseDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let res = state
        .memories
        .search_memories(
            &actor,
            opt_header(&headers, "x-project-id"),
            opt_header(&headers, "x-tenant-id"),
            query,
        )
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        res,
    )))
}

async fn update_memory(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(mem_id): Path<String>,
    Json(req): Json<UpdateMemoryRequest>,
) -> Result<Json<ApiSuccess<LongTermMemoryDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let dto = state
        .memories
        .update_memory(
            &actor,
            opt_header(&headers, "x-project-id"),
            opt_header(&headers, "x-tenant-id"),
            &mem_id,
            req,
        )
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        dto,
    )))
}

async fn delete_memory(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(mem_id): Path<String>,
) -> Result<Json<ApiSuccess<DeleteAck>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    state
        .memories
        .delete_memory(
            &actor,
            opt_header(&headers, "x-project-id"),
            opt_header(&headers, "x-tenant-id"),
            &mem_id,
        )
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        DeleteAck { deleted: true },
    )))
}

async fn promote_memory_to_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(mem_id): Path<String>,
) -> Result<(StatusCode, Json<ApiSuccess<CreateMemoryResultDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = opt_header(&headers, "x-project-id")
        .ok_or_else(|| AppError::BadRequest("X-Project-Id header is required".to_string()))?;
    let res = state
        .memories
        .promote_memory_to_project(&actor, pid, &mem_id)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), res)),
    ))
}

async fn extract_from_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ExtractFromRunRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<ExtractFromRunResultDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let pid = opt_header(&headers, "x-project-id")
        .ok_or_else(|| AppError::BadRequest("X-Project-Id header is required".to_string()))?;
    let res = state
        .memories
        .extract_from_device_run(&actor, pid, req)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), res)),
    ))
}
