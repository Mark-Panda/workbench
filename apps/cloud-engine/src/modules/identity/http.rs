use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use serde::{Deserialize, Serialize};
use shared_protocol::ApiSuccess;

use crate::error::AppError;
use crate::modules::identity::domain::{SessionSummaryDto, UserActor};
use crate::modules::identity::service::{AccountMeDto, LoginResponseDto};
use crate::AppState;

pub const REFRESH_COOKIE_NAME: &str = "wb_refresh_token";

#[derive(Debug, Deserialize)]
pub struct RegisterRequest {
    pub email: String,
    pub display_name: String,
    pub password: String,
}

#[derive(Debug, Deserialize)]
pub struct VerifyEmailRequest {
    pub challenge_id: String,
    pub proof: String,
}

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
    #[serde(default)]
    pub client_kind: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AckDto {
    pub accepted: bool,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/register", post(register))
        .route("/auth/verify-email", post(verify_email))
        .route("/auth/login", post(login))
        .route("/auth/refresh", post(refresh))
        .route("/auth/logout", post(logout))
        .route("/account/me", get(get_me))
        .route("/account/sessions", get(list_sessions))
        .route("/account/sessions/{id}", delete(revoke_session))
}

pub async fn extract_user_actor(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<UserActor, AppError> {
    let auth = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let Some(auth) = auth else {
        return Err(AppError::AuthRequired);
    };
    let Some(token) = auth
        .strip_prefix("Bearer ")
        .or_else(|| auth.strip_prefix("bearer "))
    else {
        return Err(AppError::AuthRequired);
    };
    state.identity.authenticate_bearer(token.trim()).await
}

pub fn request_id_from_headers(headers: &HeaderMap) -> String {
    headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("req_{}", ulid::Ulid::generate()))
}

fn build_refresh_cookie(token: String, secure: bool, max_age_secs: i64) -> Cookie<'static> {
    Cookie::build((REFRESH_COOKIE_NAME, token))
        .http_only(true)
        .secure(secure)
        .same_site(SameSite::Lax)
        .path("/api/v1/auth")
        .max_age(time::Duration::seconds(max_age_secs))
        .build()
}

fn clear_refresh_cookie(secure: bool) -> Cookie<'static> {
    Cookie::build((REFRESH_COOKIE_NAME, ""))
        .http_only(true)
        .secure(secure)
        .same_site(SameSite::Lax)
        .path("/api/v1/auth")
        .max_age(time::Duration::seconds(0))
        .build()
}

async fn register(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RegisterRequest>,
) -> Result<(StatusCode, Json<ApiSuccess<AckDto>>), AppError> {
    state
        .identity
        .register(&req.email, &req.display_name, &req.password)
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(ApiSuccess::ok(
            request_id_from_headers(&headers),
            AckDto { accepted: true },
        )),
    ))
}

async fn verify_email(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<VerifyEmailRequest>,
) -> Result<Json<ApiSuccess<AckDto>>, AppError> {
    state
        .identity
        .verify_email(&req.challenge_id, &req.proof)
        .await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        AckDto { accepted: true },
    )))
}

async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    jar: CookieJar,
    Json(req): Json<LoginRequest>,
) -> Result<(CookieJar, Json<ApiSuccess<LoginResponseDto>>), AppError> {
    let client_kind = req.client_kind.as_deref().unwrap_or("web");
    let (dto, refresh_token) = state
        .identity
        .login(&req.email, &req.password, client_kind)
        .await?;
    let cookie = build_refresh_cookie(
        refresh_token,
        state.config.cookie_secure,
        state.config.refresh_token_ttl_seconds,
    );
    Ok((
        jar.add(cookie),
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn refresh(
    State(state): State<AppState>,
    headers: HeaderMap,
    jar: CookieJar,
) -> Result<(CookieJar, Json<ApiSuccess<LoginResponseDto>>), AppError> {
    let Some(raw_cookie) = jar.get(REFRESH_COOKIE_NAME) else {
        return Err(AppError::AuthRequired);
    };
    let (dto, new_refresh_token) = state.identity.refresh(raw_cookie.value()).await?;
    let cookie = build_refresh_cookie(
        new_refresh_token,
        state.config.cookie_secure,
        state.config.refresh_token_ttl_seconds,
    );
    Ok((
        jar.add(cookie),
        Json(ApiSuccess::ok(request_id_from_headers(&headers), dto)),
    ))
}

async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
    jar: CookieJar,
) -> Result<(CookieJar, Json<ApiSuccess<AckDto>>), AppError> {
    let actor = extract_user_actor(&state, &headers).await?;
    state.identity.logout(&actor).await?;
    Ok((
        jar.add(clear_refresh_cookie(state.config.cookie_secure)),
        Json(ApiSuccess::ok(
            request_id_from_headers(&headers),
            AckDto { accepted: true },
        )),
    ))
}

async fn get_me(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<AccountMeDto>>, AppError> {
    let actor = extract_user_actor(&state, &headers).await?;
    let me = state.identity.get_me(&actor).await?;
    Ok(Json(ApiSuccess::ok(request_id_from_headers(&headers), me)))
}

async fn list_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiSuccess<Vec<SessionSummaryDto>>>, AppError> {
    let actor = extract_user_actor(&state, &headers).await?;
    let sessions = state.identity.list_sessions(&actor).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        sessions,
    )))
}

async fn revoke_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Result<Json<ApiSuccess<AckDto>>, AppError> {
    let actor = extract_user_actor(&state, &headers).await?;
    state.identity.revoke_session(&actor, &session_id).await?;
    Ok(Json(ApiSuccess::ok(
        request_id_from_headers(&headers),
        AckDto { accepted: true },
    )))
}
