use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use shared_protocol::{ApiErrorBody, ErrorCode};
use thiserror::Error;
use tracing::error;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("authentication required")]
    AuthRequired,

    #[error("authentication token expired or revoked")]
    AuthTokenExpired,

    #[error("email address is not verified")]
    EmailNotVerified,

    #[error("invalid credentials")]
    InvalidCredentials,

    #[error("permission denied: {0}")]
    Forbidden(String),

    #[error("resource not found")]
    NotFound,

    #[error("precondition required: {0}")]
    PreconditionRequired(String),

    #[error("control version stale")]
    PreconditionFailed,

    #[error("run state conflict: {0}")]
    RunStateConflict(String),

    #[error("idempotency conflict: {0}")]
    IdempotencyConflict(String),

    #[error("invalid run input: {0}")]
    InvalidRunInput(String),

    #[error("release candidate mismatch: {0}")]
    CandidateMismatch(String),

    #[error("release gate blocked: {0}")]
    GateBlocked(String),

    #[error("stale worker execution epoch")]
    StaleExecutionEpoch,

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("invitation is invalid, expired, or email mismatch")]
    InvitationInvalid,

    #[error("cursor is invalid or stale for current authorization revision")]
    CursorStale,

    #[error("invalid byte range")]
    InvalidRange,

    #[error("bad request: {0}")]
    BadRequest(String),

    #[error("step-up verification required: {0}")]
    StepUpRequired(String),

    #[error("chatops action forbidden: {0}")]
    ChatopsForbidden(String),

    #[error("intervention state changed: {0}")]
    InterventionChanged(String),

    #[error("chatops action expired")]
    ChatopsActionExpired,

    #[error("model is currently in use: {0}")]
    ModelInUse(String),

    #[error("model config stale")]
    ModelConfigStale,

    #[error("model capability mismatch: {0}")]
    ModelCapabilityMismatch(String),

    #[error("model not verified: {0}")]
    ModelNotVerified(String),

    #[error("device lock conflict: {0}")]
    DeviceLockConflict(String),

    #[error("device transfer blocked: {0}")]
    DeviceTransferBlocked(String),

    #[error("device config stale")]
    DeviceConfigStale,

    #[error("service unavailable")]
    ServiceUnavailable(String),

    #[error("internal error")]
    Internal(#[from] anyhow::Error),
}

impl AppError {
    pub fn status_and_code(&self) -> (StatusCode, ErrorCode, String) {
        match self {
            Self::AuthRequired => (
                StatusCode::UNAUTHORIZED,
                ErrorCode::AuthRequired,
                "authentication required".to_string(),
            ),
            Self::AuthTokenExpired => (
                StatusCode::UNAUTHORIZED,
                ErrorCode::AuthTokenExpired,
                "authentication token expired or revoked".to_string(),
            ),
            Self::EmailNotVerified => (
                StatusCode::FORBIDDEN,
                ErrorCode::EmailNotVerified,
                "email address must be verified before signing in".to_string(),
            ),
            Self::InvalidCredentials => (
                StatusCode::UNAUTHORIZED,
                ErrorCode::InvalidCredentials,
                "invalid email or password".to_string(),
            ),
            Self::Forbidden(msg) => (
                StatusCode::FORBIDDEN,
                ErrorCode::RbacPermissionDenied,
                msg.clone(),
            ),
            Self::NotFound => (
                StatusCode::NOT_FOUND,
                ErrorCode::ResourceNotFound,
                "resource not found or not accessible".to_string(),
            ),
            Self::PreconditionRequired(msg) => (
                StatusCode::PRECONDITION_REQUIRED,
                ErrorCode::PreconditionRequired,
                msg.clone(),
            ),
            Self::PreconditionFailed => (
                StatusCode::PRECONDITION_FAILED,
                ErrorCode::RunControlStale,
                "resource version is stale; reload and retry".to_string(),
            ),
            Self::RunStateConflict(msg) => (
                StatusCode::CONFLICT,
                ErrorCode::RunStateConflict,
                msg.clone(),
            ),
            Self::IdempotencyConflict(msg) => (
                StatusCode::CONFLICT,
                ErrorCode::IdempotencyConflict,
                msg.clone(),
            ),
            Self::InvalidRunInput(msg) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                ErrorCode::InvalidRunInput,
                msg.clone(),
            ),
            Self::CandidateMismatch(msg) => (
                StatusCode::CONFLICT,
                ErrorCode::CandidateMismatch,
                msg.clone(),
            ),
            Self::GateBlocked(msg) => (StatusCode::CONFLICT, ErrorCode::GateBlocked, msg.clone()),
            Self::StaleExecutionEpoch => (
                StatusCode::CONFLICT,
                ErrorCode::RunStateConflict,
                "execution lease epoch is stale".to_string(),
            ),
            Self::Conflict(msg) => (StatusCode::CONFLICT, ErrorCode::Conflict, msg.clone()),
            Self::InvitationInvalid => (
                StatusCode::BAD_REQUEST,
                ErrorCode::InvitationInvalid,
                "invitation is invalid, expired, or does not match account email".to_string(),
            ),
            Self::CursorStale => (
                StatusCode::CONFLICT,
                ErrorCode::CursorStale,
                "pagination cursor is invalid or stale; reload from first page".to_string(),
            ),
            Self::InvalidRange => (
                StatusCode::RANGE_NOT_SATISFIABLE,
                ErrorCode::InvalidRange,
                "requested byte range is invalid".to_string(),
            ),
            Self::BadRequest(msg) => (StatusCode::BAD_REQUEST, ErrorCode::BadRequest, msg.clone()),
            Self::StepUpRequired(msg) => (
                StatusCode::FORBIDDEN,
                ErrorCode::StepUpRequired,
                msg.clone(),
            ),
            Self::ChatopsForbidden(msg) => (
                StatusCode::FORBIDDEN,
                ErrorCode::ChatopsForbidden,
                msg.clone(),
            ),
            Self::InterventionChanged(msg) => (
                StatusCode::CONFLICT,
                ErrorCode::InterventionChanged,
                msg.clone(),
            ),
            Self::ChatopsActionExpired => (
                StatusCode::GONE,
                ErrorCode::ChatopsActionExpired,
                "chatops action reference has expired".to_string(),
            ),
            Self::ModelInUse(msg) => (StatusCode::CONFLICT, ErrorCode::ModelInUse, msg.clone()),
            Self::ModelConfigStale => (
                StatusCode::PRECONDITION_FAILED,
                ErrorCode::ModelConfigStale,
                "model configuration version is stale; reload and retry".to_string(),
            ),
            Self::ModelCapabilityMismatch(msg) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                ErrorCode::ModelCapabilityMismatch,
                msg.clone(),
            ),
            Self::ModelNotVerified(msg) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                ErrorCode::ModelNotVerified,
                msg.clone(),
            ),
            Self::DeviceLockConflict(msg) => (
                StatusCode::CONFLICT,
                ErrorCode::DeviceLockConflict,
                msg.clone(),
            ),
            Self::DeviceTransferBlocked(msg) => (
                StatusCode::CONFLICT,
                ErrorCode::DeviceTransferBlocked,
                msg.clone(),
            ),
            Self::DeviceConfigStale => (
                StatusCode::PRECONDITION_FAILED,
                ErrorCode::DeviceConfigStale,
                "device configuration version is stale; reload and retry".to_string(),
            ),
            Self::ServiceUnavailable(msg) => (
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorCode::ServiceUnavailable,
                msg.clone(),
            ),
            Self::Internal(err) => {
                error!(error = %err, "internal server error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    ErrorCode::ServiceUnavailable,
                    "internal service error".to_string(),
                )
            }
        }
    }

    pub fn into_response_with_request_id(self, request_id: String) -> Response {
        let (status, code, message) = self.status_and_code();
        let body = ApiErrorBody {
            code: code.as_str().to_string(),
            message,
            request_id,
        };
        (status, Json(body)).into_response()
    }
}

impl From<sqlx::Error> for AppError {
    fn from(err: sqlx::Error) -> Self {
        match &err {
            sqlx::Error::PoolTimedOut | sqlx::Error::Io(_) | sqlx::Error::PoolClosed => {
                Self::ServiceUnavailable("database unavailable".to_string())
            }
            _ => Self::Internal(err.into()),
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let req_id = format!("req_{}", ulid::Ulid::generate());
        self.into_response_with_request_id(req_id)
    }
}
