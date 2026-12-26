use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::Argon2;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Utc};
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::AppError;

pub const MAX_CHALLENGE_ATTEMPTS: i32 = 5;

/// 服务端构造的已认证主体，绝不直接从客户端或 JWT 角色字段继承项目权限。
#[derive(Debug, Clone)]
pub enum ActorContext {
    User(UserActor),
    Ci(CiActor),
}

#[derive(Debug, Clone)]
pub struct UserActor {
    pub user_id: String,
    pub email: String,
    pub display_name: String,
    pub session_id: String,
    pub family_id: String,
}

#[derive(Debug, Clone)]
pub struct CiActor {
    pub api_key_id: String,
    pub tenant_id: String,
    pub project_id: Option<String>,
    pub scopes: Vec<String>,
}

impl ActorContext {
    pub fn actor_kind(&self) -> &'static str {
        match self {
            Self::User(_) => "user",
            Self::Ci(_) => "ci",
        }
    }

    pub fn actor_id(&self) -> &str {
        match self {
            Self::User(u) => &u.user_id,
            Self::Ci(c) => &c.api_key_id,
        }
    }

    pub fn as_user(&self) -> Option<&UserActor> {
        match self {
            Self::User(u) => Some(u),
            Self::Ci(_) => None,
        }
    }
}

/// Access JWT 载荷：仅携带身份与会话族标识，严禁将角色声称作为授权依据。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessTokenClaims {
    pub sub: String,
    pub sid: String,
    pub fid: String,
    pub iat: i64,
    pub exp: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct UserSummaryDto {
    pub id: String,
    pub email: String,
    pub display_name: String,
    pub email_verified: bool,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UserTenantSummaryDto {
    pub tenant_id: String,
    pub name: String,
    pub slug: String,
    pub tenant_role: String,
    pub authz_revision: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionSummaryDto {
    pub id: String,
    pub family_id: String,
    pub client_kind: String,
    pub expires_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

pub fn normalize_email(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim().to_lowercase();
    if trimmed.len() < 5
        || !trimmed.contains('@')
        || trimmed.starts_with('@')
        || trimmed.ends_with('@')
    {
        return Err(AppError::BadRequest("invalid email address".to_string()));
    }
    Ok(trimmed)
}

pub fn validate_password_strength(password: &str) -> Result<(), AppError> {
    if password.len() < 8 || password.len() > 128 {
        return Err(AppError::BadRequest(
            "password must be between 8 and 128 characters".to_string(),
        ));
    }
    Ok(())
}

pub fn hash_password(password: &str) -> Result<String, AppError> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| AppError::Internal(anyhow::anyhow!("argon2 hash failed: {e}")))
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

pub fn generate_random_token(byte_len: usize) -> String {
    let mut buf = vec![0u8; byte_len];
    rand::fill(&mut buf[..]);
    URL_SAFE_NO_PAD.encode(buf)
}

pub fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn encode_access_token(
    secret: &str,
    user_id: &str,
    session_id: &str,
    family_id: &str,
    ttl_seconds: i64,
) -> Result<String, AppError> {
    let now = Utc::now().timestamp();
    let claims = AccessTokenClaims {
        sub: user_id.to_string(),
        sid: session_id.to_string(),
        fid: family_id.to_string(),
        iat: now,
        exp: now + ttl_seconds,
    };
    let key = EncodingKey::from_secret(secret.as_bytes())
        .map_err(|e| AppError::Internal(anyhow::anyhow!("jwt key init failed: {e}")))?;
    encode(&Header::new(Algorithm::HS256), &claims, &key)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("jwt encode failed: {e}")))
}

pub fn decode_access_token(secret: &str, token: &str) -> Result<AccessTokenClaims, AppError> {
    let mut validation = Validation::new(Algorithm::HS256);
    validation.validate_exp = true;
    let key = DecodingKey::from_secret(secret.as_bytes()).map_err(|_| AppError::AuthTokenExpired)?;
    decode::<AccessTokenClaims>(token, &key, &validation)
        .map(|data| data.claims)
        .map_err(|_| AppError::AuthTokenExpired)
}
