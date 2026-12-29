use std::convert::Infallible;
use std::time::Duration;

use async_stream::stream;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::header::{ACCEPT_RANGES, CONTENT_RANGE, CONTENT_TYPE, ETAG, IF_MATCH, RANGE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use shared_protocol::{AcceptedRunDto, ApiSuccess, LiveMatrixDto, RunListDto, RunReportDto};
use tokio::sync::broadcast::error::RecvError;

use crate::error::AppError;
use crate::modules::identity::domain::ActorContext;
use crate::modules::identity::http::request_id_from_headers;
use crate::modules::test_runs::domain::{
    parse_http_range_header, CreateRunRequest, ReconcileDecision,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct ListRunsQuery {
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: i64,
}

fn default_limit() -> i64 {
    25
}

#[derive(Debug, Deserialize)]
pub struct StreamQuery {
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ReconcileRequest {
    pub call_uid: String,
    #[serde(flatten)]
    pub decision: ReconcileDecision,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/test/cases", get(list_reviewed_cases))
        .route("/test/runs", get(list_test_runs).post(create_test_run))
        .route("/test/runs/{run_id}/live-matrix", get(get_live_matrix))
        .route(
            "/test/runs/{run_id}/progress-stream",
            get(stream_run_progress),
        )
        .route("/test/runs/{run_id}/pause", post(pause_test_run))
        .route("/test/runs/{run_id}/resume", post(resume_test_run))
        .route("/test/runs/{run_id}/cancel", post(cancel_test_run))
        .route("/test/runs/{run_id}/reconcile", post(reconcile_test_run))
        .route("/test/runs/{run_id}/report", get(get_run_report))
        .route("/test/execution-metrics", get(get_execution_metrics))
        .route(
            "/artifacts/{artifact_id}/content",
            get(download_artifact_content),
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

fn require_idempotency_key_header(headers: &HeaderMap) -> Result<String, AppError> {
    headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .ok_or_else(|| AppError::InvalidRunInput("Idempotency-Key header is required".to_string()))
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

fn etag_headers(etag: &str) -> HeaderMap {
    let mut map = HeaderMap::new();
    if let Ok(val) = HeaderValue::from_str(etag) {
        map.insert(ETAG, val);
    }
    map
}

async fn create_test_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateRunRequest>,
) -> Result<(StatusCode, HeaderMap, Json<ApiSuccess<AcceptedRunDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let idem_key = require_idempotency_key_header(&headers)?;
    let (etag, accepted) = state
        .test_runs
        .create_run(&actor, &project_id, &idem_key, req)
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        etag_headers(&etag),
        Json(ApiSuccess::ok(request_id_from_headers(&headers), accepted)),
    ))
}

async fn pause_test_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
) -> Result<(StatusCode, HeaderMap, Json<ApiSuccess<AcceptedRunDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let idem_key = require_idempotency_key_header(&headers)?;
    let if_match = headers.get(IF_MATCH).and_then(|v| v.to_str().ok());
    let (etag, accepted) = state
        .test_runs
        .pause_run(&actor, &project_id, &run_id, &idem_key, if_match)
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        etag_headers(&etag),
        Json(ApiSuccess::ok(request_id_from_headers(&headers), accepted)),
    ))
}

async fn resume_test_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
) -> Result<(StatusCode, HeaderMap, Json<ApiSuccess<AcceptedRunDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let idem_key = require_idempotency_key_header(&headers)?;
    let if_match = headers.get(IF_MATCH).and_then(|v| v.to_str().ok());
    let (etag, accepted) = state
        .test_runs
        .resume_run(&actor, &project_id, &run_id, &idem_key, if_match)
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        etag_headers(&etag),
        Json(ApiSuccess::ok(request_id_from_headers(&headers), accepted)),
    ))
}

async fn cancel_test_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
) -> Result<(StatusCode, HeaderMap, Json<ApiSuccess<AcceptedRunDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let idem_key = require_idempotency_key_header(&headers)?;
    let if_match = headers.get(IF_MATCH).and_then(|v| v.to_str().ok());
    let (etag, accepted) = state
        .test_runs
        .cancel_run(&actor, &project_id, &run_id, &idem_key, if_match)
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        etag_headers(&etag),
        Json(ApiSuccess::ok(request_id_from_headers(&headers), accepted)),
    ))
}

async fn reconcile_test_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
    Json(req): Json<ReconcileRequest>,
) -> Result<Json<ApiSuccess<AcceptedRunDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let dto = state
        .test_runs
        .reconcile_action(&actor, &project_id, &run_id, &req.call_uid, req.decision)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn list_reviewed_cases(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<Vec<crate::modules::test_runs::repo::ReviewedCaseListItemDto>>>, AppError>
{
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let items = state
        .test_runs
        .list_reviewed_cases(&actor, &project_id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn list_test_runs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ListRunsQuery>,
) -> Result<Json<ApiSuccess<RunListDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let data = state
        .test_runs
        .list_runs(&actor, &project_id, query.cursor.as_deref(), query.limit)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        data,
    )))
}

async fn get_live_matrix(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
) -> Result<(HeaderMap, Json<ApiSuccess<LiveMatrixDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let (etag, matrix) = state
        .test_runs
        .get_live_matrix(&actor, &project_id, &run_id)
        .await?;

    Ok((
        etag_headers(&etag),
        Json(ApiSuccess::ok(request_id_from_headers(&headers), matrix)),
    ))
}

async fn get_run_report(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
) -> Result<Json<ApiSuccess<RunReportDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let report = state
        .test_runs
        .get_report(&actor, &project_id, &run_id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        report,
    )))
}

async fn download_artifact_content(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(artifact_id): Path<String>,
) -> Result<Response, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;

    let range = match headers.get(RANGE).and_then(|v| v.to_str().ok()) {
        Some(raw) => Some(parse_http_range_header(raw)?),
        None => None,
    };

    let obj = state
        .test_runs
        .download_artifact(&actor, &project_id, &artifact_id, range)
        .await?;

    let status = if obj.is_partial {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };

    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(ct) = HeaderValue::from_str(&obj.content_type) {
        resp_headers.insert(CONTENT_TYPE, ct);
    }
    if let Some(cr) = obj.content_range {
        if let Ok(val) = HeaderValue::from_str(&cr) {
            resp_headers.insert(CONTENT_RANGE, val);
        }
    }

    Ok((status, resp_headers, Body::from(obj.bytes)).into_response())
}

async fn stream_run_progress(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
    Query(query): Query<StreamQuery>,
) -> Result<Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;

    // OpenAPI 契约：Last-Event-ID 与 cursor 同时存在时以请求头为准
    let last_event_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let effective_cursor = last_event_id.or(query.cursor.as_deref());

    let ctx = state
        .test_runs
        .prepare_progress_stream(&actor, &project_id, &run_id, effective_cursor)
        .await?;

    let service = state.test_runs.clone();
    let mut rev_rx = service.events().subscribe_revocations();
    let mut prog_rx = service.events().subscribe_progress();

    let sse_stream = stream! {
        if let Some(resync) = ctx.initial_resync {
            if let Ok(json) = serde_json::to_string(&resync) {
                yield Ok(Event::default().event("resync_required").data(json));
            }
            return;
        }

        let mut last_emitted_pv: i64 = ctx.initial_projection_version;
        for (cursor, event) in ctx.replay_events {
            if event.run.projection_version > last_emitted_pv {
                last_emitted_pv = event.run.projection_version;
                if let Ok(json) = serde_json::to_string(&event) {
                    yield Ok(Event::default().id(cursor).event("progress").data(json));
                }
            }
        }

        let mut recheck_interval = tokio::time::interval(Duration::from_secs(5));
        recheck_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        recheck_interval.tick().await;

        loop {
            tokio::select! {
                rev = rev_rx.recv() => {
                    match rev {
                        Ok(ev) => {
                            let same_tenant = ev.tenant_id == ctx.tenant_id;
                            let affects_actor = ev.user_id.is_none() || ev.user_id.as_deref() == Some(ctx.actor.actor_id());
                            if same_tenant
                                && affects_actor
                                && !service
                                    .recheck_stream_authorization(
                                        &ctx.actor,
                                        &ctx.project_id,
                                        &ctx.run_id,
                                    )
                                    .await
                            {
                                break;
                            }
                        }
                        Err(RecvError::Lagged(_)) => {
                            if !service.recheck_stream_authorization(&ctx.actor, &ctx.project_id, &ctx.run_id).await {
                                break;
                            }
                        }
                        Err(RecvError::Closed) => break,
                    }
                }
                frame = prog_rx.recv() => {
                    match frame {
                        Ok(f) => {
                            if f.tenant_id == ctx.tenant_id
                                && f.project_id == ctx.project_id
                                && f.run_id == ctx.run_id
                            {
                                if !service.recheck_stream_authorization(&ctx.actor, &ctx.project_id, &ctx.run_id).await {
                                    break;
                                }
                                // 忽略重复或旧版本帧（确保重复事件不重复累计）
                                if f.payload.run.projection_version <= last_emitted_pv {
                                    continue;
                                }
                                last_emitted_pv = f.payload.run.projection_version;
                                if let Ok(json) = serde_json::to_string(&f.payload) {
                                    yield Ok(Event::default().id(f.cursor).event("progress").data(json));
                                }
                            }
                        }
                        Err(RecvError::Lagged(_)) => {
                            let resync = shared_protocol::ResyncEventDto {
                                reason: shared_protocol::ResyncReason::StreamGap,
                            };
                            if let Ok(json) = serde_json::to_string(&resync) {
                                yield Ok(Event::default().event("resync_required").data(json));
                            }
                            break;
                        }
                        Err(RecvError::Closed) => break,
                    }
                }
                _ = recheck_interval.tick() => {
                    if !service.recheck_stream_authorization(&ctx.actor, &ctx.project_id, &ctx.run_id).await {
                        break;
                    }
                }
            }
        }
    };

    Ok(Sse::new(sse_stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

async fn get_execution_metrics(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<crate::modules::test_runs::service::ExecutionMetricsDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let metrics = state
        .test_runs
        .get_execution_metrics(&actor, &project_id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        metrics,
    )))
}
