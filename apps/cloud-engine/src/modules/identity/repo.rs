use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::error::AppError;
use crate::modules::identity::domain::{SessionSummaryDto, UserTenantSummaryDto};

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct UserRow {
    pub id: String,
    pub email: String,
    pub display_name: String,
    pub password_hash: Option<String>,
    pub status: String,
    pub email_verified_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ChallengeRow {
    pub id: String,
    pub user_id: Option<String>,
    pub purpose: String,
    pub verifier_ref: Option<String>,
    pub attempts: i32,
    pub expires_at: DateTime<Utc>,
    pub consumed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SessionRow {
    pub id: String,
    pub family_id: String,
    pub user_id: String,
    pub refresh_verifier: String,
    pub client_kind: String,
    pub expires_at: DateTime<Utc>,
    pub replaced_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ApiKeyResolvedRow {
    pub api_key_id: String,
    pub tenant_id: String,
    pub project_id: Option<String>,
    pub scopes: serde_json::Value,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct NewUserWithChallenge<'a> {
    pub user_id: &'a str,
    pub email: &'a str,
    pub display_name: &'a str,
    pub password_hash: &'a str,
    pub challenge_id: &'a str,
    pub verifier_ref: &'a str,
    pub expires_at: DateTime<Utc>,
}

pub async fn find_user_by_email(
    pool: &PgPool,
    email_lower: &str,
) -> Result<Option<UserRow>, AppError> {
    let row: Option<UserRow> = sqlx::query_as(
        "SELECT id, email, display_name, password_hash, status, email_verified_at
         FROM users
         WHERE lower(email) = $1",
    )
    .bind(email_lower)
    .fetch_optional(pool)
    .await?;

    Ok(row)
}

pub async fn find_user_by_id(pool: &PgPool, user_id: &str) -> Result<Option<UserRow>, AppError> {
    let row: Option<UserRow> = sqlx::query_as(
        "SELECT id, email, display_name, password_hash, status, email_verified_at
         FROM users
         WHERE id = $1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?;

    Ok(row)
}

pub async fn create_user_and_verify_challenge(
    pool: &PgPool,
    params: NewUserWithChallenge<'_>,
) -> Result<(), AppError> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO users (id, email, display_name, password_hash, status)
         VALUES ($1, $2, $3, $4, 'active')",
    )
    .bind(params.user_id)
    .bind(params.email)
    .bind(params.display_name)
    .bind(params.password_hash)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO account_challenges (id, user_id, purpose, verifier_ref, attempts, expires_at)
         VALUES ($1, $2, 'verify_email', $3, 0, $4)",
    )
    .bind(params.challenge_id)
    .bind(params.user_id)
    .bind(params.verifier_ref)
    .bind(params.expires_at)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(())
}

pub async fn create_verify_challenge(
    pool: &PgPool,
    challenge_id: &str,
    user_id: &str,
    verifier_ref: &str,
    expires_at: DateTime<Utc>,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO account_challenges (id, user_id, purpose, verifier_ref, attempts, expires_at)
         VALUES ($1, $2, 'verify_email', $3, 0, $4)",
    )
    .bind(challenge_id)
    .bind(user_id)
    .bind(verifier_ref)
    .bind(expires_at)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn consume_email_challenge(
    pool: &PgPool,
    challenge_id: &str,
    expected_verifier: &str,
    max_attempts: i32,
) -> Result<Option<String>, AppError> {
    let mut tx = pool.begin().await?;
    let row: Option<ChallengeRow> = sqlx::query_as(
        "SELECT id, user_id, purpose, verifier_ref, attempts, expires_at, consumed_at
         FROM account_challenges
         WHERE id = $1 AND purpose = 'verify_email'
         FOR UPDATE",
    )
    .bind(challenge_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(ch) = row else {
        tx.rollback().await?;
        return Ok(None);
    };

    let now: (DateTime<Utc>,) = sqlx::query_as("SELECT NOW()").fetch_one(&mut *tx).await?;
    if ch.consumed_at.is_some() || ch.expires_at <= now.0 || ch.attempts >= max_attempts {
        tx.rollback().await?;
        return Ok(None);
    }

    if ch.verifier_ref.as_deref() != Some(expected_verifier) {
        sqlx::query("UPDATE account_challenges SET attempts = attempts + 1 WHERE id = $1")
            .bind(&ch.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(None);
    }

    let Some(user_id) = ch.user_id else {
        tx.rollback().await?;
        return Ok(None);
    };

    sqlx::query("UPDATE account_challenges SET consumed_at = NOW() WHERE id = $1")
        .bind(&ch.id)
        .execute(&mut *tx)
        .await?;

    sqlx::query(
        "UPDATE users
         SET email_verified_at = COALESCE(email_verified_at, NOW())
         WHERE id = $1",
    )
    .bind(&user_id)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(Some(user_id))
}

pub async fn insert_session(
    pool: &PgPool,
    session_id: &str,
    family_id: &str,
    user_id: &str,
    refresh_verifier: &str,
    client_kind: &str,
    expires_at: DateTime<Utc>,
) -> Result<(), AppError> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO account_sessions (id, family_id, user_id, refresh_verifier, client_kind, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(session_id)
    .bind(family_id)
    .bind(user_id)
    .bind(refresh_verifier)
    .bind(client_kind)
    .bind(expires_at)
    .execute(&mut *tx)
    .await?;

    sqlx::query("UPDATE users SET last_login_at = NOW() WHERE id = $1")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn find_active_session_by_id(
    pool: &PgPool,
    session_id: &str,
    user_id: &str,
) -> Result<Option<SessionRow>, AppError> {
    let row: Option<SessionRow> = sqlx::query_as(
        "SELECT id, family_id, user_id, refresh_verifier, client_kind, expires_at, replaced_at, revoked_at, created_at
         FROM account_sessions
         WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL AND expires_at > NOW()",
    )
    .bind(session_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;

    Ok(row)
}

/// 刷新凭证轮换：若发现已替换的旧刷新凭证被重用，立即吊销整个 `family_id` 会话族。
pub async fn rotate_refresh_session(
    pool: &PgPool,
    refresh_verifier: &str,
    new_session_id: &str,
    new_refresh_verifier: &str,
    new_expires_at: DateTime<Utc>,
) -> Result<Option<(String, String)>, AppError> {
    let mut tx = pool.begin().await?;
    let row: Option<SessionRow> = sqlx::query_as(
        "SELECT id, family_id, user_id, refresh_verifier, client_kind, expires_at, replaced_at, revoked_at, created_at
         FROM account_sessions
         WHERE refresh_verifier = $1
         FOR UPDATE",
    )
    .bind(refresh_verifier)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(sess) = row else {
        tx.rollback().await?;
        return Ok(None);
    };
    let SessionRow {
        id,
        family_id,
        user_id,
        client_kind,
        expires_at,
        replaced_at,
        revoked_at,
        ..
    } = sess;

    let now: (DateTime<Utc>,) = sqlx::query_as("SELECT NOW()").fetch_one(&mut *tx).await?;
    if replaced_at.is_some() || revoked_at.is_some() {
        // 检测到重用已轮换/已吊销凭证，吊销整个会话族
        sqlx::query(
            "UPDATE account_sessions
             SET revoked_at = COALESCE(revoked_at, NOW())
             WHERE family_id = $1",
        )
        .bind(&family_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(None);
    }

    if expires_at <= now.0 {
        sqlx::query("UPDATE account_sessions SET revoked_at = NOW() WHERE id = $1")
            .bind(&id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(None);
    }

    sqlx::query("UPDATE account_sessions SET replaced_at = NOW() WHERE id = $1")
        .bind(&id)
        .execute(&mut *tx)
        .await?;

    sqlx::query(
        "INSERT INTO account_sessions (id, family_id, user_id, refresh_verifier, client_kind, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(new_session_id)
    .bind(&family_id)
    .bind(&user_id)
    .bind(new_refresh_verifier)
    .bind(&client_kind)
    .bind(new_expires_at)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(Some((user_id, family_id)))
}

pub async fn revoke_session_family(
    pool: &PgPool,
    user_id: &str,
    family_id: &str,
) -> Result<u64, AppError> {
    let res = sqlx::query(
        "UPDATE account_sessions
         SET revoked_at = COALESCE(revoked_at, NOW())
         WHERE user_id = $1 AND family_id = $2",
    )
    .bind(user_id)
    .bind(family_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn revoke_session_by_id(
    pool: &PgPool,
    user_id: &str,
    session_id: &str,
) -> Result<bool, AppError> {
    let fam: Option<(String,)> =
        sqlx::query_as("SELECT family_id FROM account_sessions WHERE id = $1 AND user_id = $2")
            .bind(session_id)
            .bind(user_id)
            .fetch_optional(pool)
            .await?;

    let Some((family_id,)) = fam else {
        return Ok(false);
    };
    revoke_session_family(pool, user_id, &family_id).await?;
    Ok(true)
}

pub async fn list_user_sessions(
    pool: &PgPool,
    user_id: &str,
) -> Result<Vec<SessionSummaryDto>, AppError> {
    let rows: Vec<SessionRow> = sqlx::query_as(
        "SELECT id, family_id, user_id, refresh_verifier, client_kind, expires_at, replaced_at, revoked_at, created_at
         FROM account_sessions
         WHERE user_id = $1 AND replaced_at IS NULL
         ORDER BY created_at DESC",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| SessionSummaryDto {
            id: r.id,
            family_id: r.family_id,
            client_kind: r.client_kind,
            expires_at: r.expires_at,
            revoked_at: r.revoked_at,
            created_at: r.created_at,
        })
        .collect())
}

pub async fn list_user_tenants(
    pool: &PgPool,
    user_id: &str,
) -> Result<Vec<UserTenantSummaryDto>, AppError> {
    let rows: Vec<(String, String, String, String, i64)> = sqlx::query_as(
        "SELECT tenant_id, tenant_name, tenant_slug, tenant_role, authz_revision
         FROM public.auth_list_user_tenants($1)",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| UserTenantSummaryDto {
            tenant_id: r.0,
            name: r.1,
            slug: r.2,
            tenant_role: r.3,
            authz_revision: r.4,
        })
        .collect())
}

pub async fn resolve_api_key(
    pool: &PgPool,
    key_hash: &str,
) -> Result<Option<ApiKeyResolvedRow>, AppError> {
    let row: Option<ApiKeyResolvedRow> = sqlx::query_as(
        "SELECT api_key_id, tenant_id, project_id, scopes, expires_at
         FROM public.auth_resolve_api_key($1)",
    )
    .bind(key_hash)
    .fetch_optional(pool)
    .await?;

    Ok(row)
}
