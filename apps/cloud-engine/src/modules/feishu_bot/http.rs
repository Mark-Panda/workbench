use axum::extract::{Path, State};
use axum::http::header::{ETAG, IF_MATCH};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use shared_protocol::ApiSuccess;

use crate::error::AppError;
use crate::modules::feishu_bot::domain::BotPreferences;
use crate::modules::feishu_bot::service::{
    BindAttemptCreatedDto, BindAttemptStatusDto, CreateBindAttemptRequest,
    CreateInterventionRequest, FeishuBotDebugProbeDto, FeishuConnectionSummaryDto, MyRunItemDto,
    PersonalBotBindingDto, PersonalBotOverviewDto, RegisterSharedFeishuConnectionRequest,
    RunInterventionDto, StepUpRequest, StepUpResultDto, TestDeliveryDto, WebhookDispatchResultDto,
};
use crate::modules::feishu_bot::ws_longconn::FeishuLongConnStatusDto;
use crate::modules::identity::domain::ActorContext;
use crate::modules::identity::http::request_id_from_headers;
use crate::AppState;

#[derive(Debug, Deserialize)]
struct ResolveInterventionRequest {
    choice_id: String,
}

#[derive(Debug, Serialize)]
struct UnbindAck {
    unbound: bool,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/account/step-up", post(verify_step_up))
        .route(
            "/tenants/current/feishu-bot-connections",
            post(register_shared_connection),
        )
        .route(
            "/account/feishu-bot",
            get(get_my_bot).patch(update_preferences).delete(unbind_bot),
        )
        .route("/account/feishu-bot/attempts", post(create_bind_attempt))
        .route("/account/feishu-bot/attempts/{id}", get(get_bind_attempt))
        .route(
            "/account/feishu-bot/attempts/{id}/confirm",
            post(confirm_bind_attempt),
        )
        .route("/account/feishu-bot/test", post(send_test_message))
        .route(
            "/account/feishu-bot/long-connection",
            get(get_long_connection_status),
        )
        .route(
            "/account/feishu-bot/bootstrap-env",
            post(bootstrap_env_connection),
        )
        .route("/account/feishu-bot/debug-probe", post(debug_probe_bot))
        .route(
            "/webhooks/feishu/personal/{connection_id}",
            post(handle_personal_webhook),
        )
        .route("/runs/me", get(list_my_runs))
        .route(
            "/runs/{run_id}/interventions",
            get(list_interventions).post(create_intervention),
        )
        .route(
            "/runs/{run_id}/interventions/{id}/resolve",
            post(resolve_intervention),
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

async fn verify_step_up(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<StepUpRequest>,
) -> Result<Json<ApiSuccess<StepUpResultDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state
        .feishu_bot
        .verify_step_up(&actor, &tenant_id, req)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn register_shared_connection(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RegisterSharedFeishuConnectionRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<FeishuConnectionSummaryDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state
        .feishu_bot
        .register_shared_connection(&actor, &tenant_id, req)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn get_my_bot(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<(HeaderMap, Json<ApiSuccess<PersonalBotOverviewDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state.feishu_bot.get_my_bot(&actor, &tenant_id).await?;
    let mut resp_headers = HeaderMap::new();
    if let Some(ref b) = dto.active_binding {
        if let Ok(val) = HeaderValue::from_str(&b.etag) {
            resp_headers.insert(ETAG, val);
        }
    }
    Ok((
        resp_headers,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn create_bind_attempt(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateBindAttemptRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<BindAttemptCreatedDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state
        .feishu_bot
        .create_bind_attempt(&actor, &tenant_id, req)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn get_bind_attempt(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<ApiSuccess<BindAttemptStatusDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state
        .feishu_bot
        .get_bind_attempt(&actor, &tenant_id, &id)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn confirm_bind_attempt(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<(HeaderMap, Json<ApiSuccess<PersonalBotBindingDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state
        .feishu_bot
        .confirm_bind_attempt(&actor, &tenant_id, &id)
        .await?;
    let mut resp_headers = HeaderMap::new();
    if let Ok(val) = HeaderValue::from_str(&dto.etag) {
        resp_headers.insert(ETAG, val);
    }
    Ok((
        resp_headers,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn update_preferences(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(prefs): Json<BotPreferences>,
) -> Result<(HeaderMap, Json<ApiSuccess<PersonalBotBindingDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let if_match = require_if_match(&headers)?;
    let dto = state
        .feishu_bot
        .update_preferences(&actor, &tenant_id, &if_match, prefs)
        .await?;
    let mut resp_headers = HeaderMap::new();
    if let Ok(val) = HeaderValue::from_str(&dto.etag) {
        resp_headers.insert(ETAG, val);
    }
    Ok((
        resp_headers,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn unbind_bot(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<UnbindAck>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let if_match = require_if_match(&headers)?;
    state
        .feishu_bot
        .unbind_bot(&actor, &tenant_id, &if_match)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        UnbindAck { unbound: true },
    )))
}

async fn send_test_message(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<(StatusCode, Json<ApiSuccess<TestDeliveryDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state
        .feishu_bot
        .send_test_message(&actor, &tenant_id)
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn get_long_connection_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<FeishuLongConnStatusDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state
        .feishu_bot
        .get_long_connection_status(&actor, &tenant_id)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn bootstrap_env_connection(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<FeishuConnectionSummaryDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state
        .feishu_bot
        .bootstrap_env_shared_connection(&actor, &tenant_id)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn debug_probe_bot(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<FeishuBotDebugProbeDto>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let dto = state
        .feishu_bot
        .debug_probe_bot(&actor, &tenant_id)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn handle_personal_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(connection_id): Path<String>,
    raw_body: String,
) -> Result<Json<ApiSuccess<WebhookDispatchResultDto>>, AppError> {
    let ts = headers
        .get("x-lark-request-timestamp")
        .and_then(|v| v.to_str().ok());
    let nonce = headers
        .get("x-lark-request-nonce")
        .and_then(|v| v.to_str().ok());
    let sig = headers
        .get("x-lark-signature")
        .and_then(|v| v.to_str().ok());

    let dto = state
        .feishu_bot
        .handle_personal_webhook(&connection_id, ts, nonce, sig, &raw_body)
        .await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)))
}

async fn list_my_runs(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<Vec<MyRunItemDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let tenant_id = require_tenant_header(&headers)?;
    let items = state.feishu_bot.list_my_runs(&actor, &tenant_id).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn list_interventions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
) -> Result<Json<ApiSuccess<Vec<RunInterventionDto>>>, AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let items = state
        .feishu_bot
        .list_interventions(&actor, &project_id, &run_id)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        items,
    )))
}

async fn create_intervention(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
    Json(req): Json<CreateInterventionRequest>,
) -> Result<(StatusCode, HeaderMap, Json<ApiSuccess<RunInterventionDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let dto = state
        .feishu_bot
        .create_intervention(&actor, &project_id, &run_id, req)
        .await?;
    let mut resp_headers = HeaderMap::new();
    if let Ok(val) = HeaderValue::from_str(&dto.etag) {
        resp_headers.insert(ETAG, val);
    }
    Ok((
        StatusCode::CREATED,
        resp_headers,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn resolve_intervention(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((run_id, id)): Path<(String, String)>,
    Json(req): Json<ResolveInterventionRequest>,
) -> Result<(HeaderMap, Json<ApiSuccess<RunInterventionDto>>), AppError> {
    let actor = authenticate_actor(&state, &headers).await?;
    let project_id = require_project_header(&headers)?;
    let if_match = require_if_match(&headers)?;
    let dto = state
        .feishu_bot
        .resolve_intervention_via_web(&actor, &project_id, &run_id, &id, &if_match, &req.choice_id)
        .await?;
    let mut resp_headers = HeaderMap::new();
    if let Ok(val) = HeaderValue::from_str(&dto.etag) {
        resp_headers.insert(ETAG, val);
    }
    Ok((
        resp_headers,
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}
