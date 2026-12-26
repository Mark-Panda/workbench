use std::sync::Arc;

use chrono::{Duration, Utc};
use serde::Serialize;
use sqlx::PgPool;

use crate::config::AppConfig;
use crate::error::AppError;
use crate::infra::mail::{MailDelivery, MailEnvelope, MailKind};
use crate::modules::identity::domain::{
    decode_access_token, encode_access_token, generate_random_token, hash_password,
    normalize_email, sha256_hex, validate_password_strength, verify_password, ActorContext,
    CiActor, SessionSummaryDto, UserActor, UserSummaryDto, UserTenantSummaryDto,
    MAX_CHALLENGE_ATTEMPTS,
};
use crate::modules::identity::repo;

#[derive(Debug, Clone, Serialize)]
pub struct LoginResponseDto {
    pub access_token: String,
    pub expires_in: i64,
    pub user: UserSummaryDto,
    pub tenants: Vec<UserTenantSummaryDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AccountMeDto {
    pub user: UserSummaryDto,
    pub tenants: Vec<UserTenantSummaryDto>,
}

#[derive(Clone)]
pub struct IdentityService {
    pool: PgPool,
    config: AppConfig,
    mail: Arc<dyn MailDelivery>,
}

impl IdentityService {
    pub fn new(pool: PgPool, config: AppConfig, mail: Arc<dyn MailDelivery>) -> Self {
        Self { pool, config, mail }
    }

    pub fn mail_delivery(&self) -> &Arc<dyn MailDelivery> {
        &self.mail
    }

    /// 邮箱注册：始终返回 202 语义，不泄露账号存在性，不授予任何租户/项目权限。
    pub async fn register(
        &self,
        email: &str,
        display_name: &str,
        password: &str,
    ) -> Result<(), AppError> {
        let email_norm = normalize_email(email)?;
        let display_name = display_name.trim();
        if display_name.is_empty() || display_name.len() > 80 {
            return Err(AppError::BadRequest(
                "display_name must be 1..80 characters".to_string(),
            ));
        }
        validate_password_strength(password)?;

        if let Some(existing) = repo::find_user_by_email(&self.pool, &email_norm).await? {
            if existing.email_verified_at.is_none() && existing.status == "active" {
                let challenge_id = format!("chl_{}", ulid::Ulid::generate());
                let proof = generate_random_token(24);
                let verifier = sha256_hex(&proof);
                let expires_at = Utc::now() + Duration::minutes(30);
                repo::create_verify_challenge(
                    &self.pool,
                    &challenge_id,
                    &existing.id,
                    &verifier,
                    expires_at,
                )
                .await?;
                let _ = self
                    .mail
                    .send(MailEnvelope {
                        to: existing.email,
                        kind: MailKind::VerifyEmail,
                        subject: "Verify your AI Workbench email".to_string(),
                        challenge_id,
                        proof,
                    })
                    .await;
            }
            return Ok(());
        }

        let user_id = format!("usr_{}", ulid::Ulid::generate());
        let password_hash = hash_password(password)?;
        let challenge_id = format!("chl_{}", ulid::Ulid::generate());
        let proof = generate_random_token(24);
        let verifier = sha256_hex(&proof);
        let expires_at = Utc::now() + Duration::minutes(30);

        repo::create_user_and_verify_challenge(
            &self.pool,
            repo::NewUserWithChallenge {
                user_id: &user_id,
                email: &email_norm,
                display_name,
                password_hash: &password_hash,
                challenge_id: &challenge_id,
                verifier_ref: &verifier,
                expires_at,
            },
        )
        .await?;

        self.mail
            .send(MailEnvelope {
                to: email_norm,
                kind: MailKind::VerifyEmail,
                subject: "Verify your AI Workbench email".to_string(),
                challenge_id,
                proof,
            })
            .await
            .map_err(|e| AppError::ServiceUnavailable(format!("mail delivery failed: {e}")))?;

        Ok(())
    }

    /// 一次性校验邮箱验证码，不签发项目凭证。
    pub async fn verify_email(&self, challenge_id: &str, proof: &str) -> Result<(), AppError> {
        if challenge_id.trim().is_empty() || proof.trim().is_empty() {
            return Err(AppError::BadRequest(
                "challenge_id and proof are required".to_string(),
            ));
        }
        let verifier = sha256_hex(proof.trim());
        let verified_user = repo::consume_email_challenge(
            &self.pool,
            challenge_id.trim(),
            &verifier,
            MAX_CHALLENGE_ATTEMPTS,
        )
        .await?;

        if verified_user.is_none() {
            return Err(AppError::BadRequest(
                "verification challenge is invalid, expired, or consumed".to_string(),
            ));
        }
        Ok(())
    }

    /// 邮箱密码登录：仅允许已验证邮箱且处于 active 状态的用户建立会话。
    pub async fn login(
        &self,
        email: &str,
        password: &str,
        client_kind: &str,
    ) -> Result<(LoginResponseDto, String), AppError> {
        let email_norm = normalize_email(email)?;
        let user = repo::find_user_by_email(&self.pool, &email_norm)
            .await?
            .ok_or(AppError::InvalidCredentials)?;

        if user.status != "active" {
            return Err(AppError::InvalidCredentials);
        }
        let Some(ref hash) = user.password_hash else {
            return Err(AppError::InvalidCredentials);
        };
        if !verify_password(password, hash) {
            return Err(AppError::InvalidCredentials);
        }
        if user.email_verified_at.is_none() {
            return Err(AppError::EmailNotVerified);
        }

        let session_id = format!("ses_{}", ulid::Ulid::generate());
        let family_id = format!("fam_{}", ulid::Ulid::generate());
        let refresh_token = generate_random_token(32);
        let refresh_verifier = sha256_hex(&refresh_token);
        let refresh_expires_at =
            Utc::now() + Duration::seconds(self.config.refresh_token_ttl_seconds);

        let kind = if client_kind == "desktop" {
            "desktop"
        } else {
            "web"
        };

        repo::insert_session(
            &self.pool,
            &session_id,
            &family_id,
            &user.id,
            &refresh_verifier,
            kind,
            refresh_expires_at,
        )
        .await?;

        let access_token = encode_access_token(
            &self.config.jwt_secret,
            &user.id,
            &session_id,
            &family_id,
            self.config.access_token_ttl_seconds,
        )?;
        let tenants = repo::list_user_tenants(&self.pool, &user.id).await?;

        let dto = LoginResponseDto {
            access_token,
            expires_in: self.config.access_token_ttl_seconds,
            user: UserSummaryDto {
                id: user.id,
                email: user.email,
                display_name: user.display_name,
                email_verified: true,
                status: user.status,
            },
            tenants,
        };
        Ok((dto, refresh_token))
    }

    /// 轮换刷新凭证；重用已轮换凭证会撤销整个会话族。
    pub async fn refresh(
        &self,
        raw_refresh_token: &str,
    ) -> Result<(LoginResponseDto, String), AppError> {
        let verifier = sha256_hex(raw_refresh_token);
        let new_session_id = format!("ses_{}", ulid::Ulid::generate());
        let new_refresh_token = generate_random_token(32);
        let new_refresh_verifier = sha256_hex(&new_refresh_token);
        let new_expires_at = Utc::now() + Duration::seconds(self.config.refresh_token_ttl_seconds);

        let Some((user_id, family_id)) = repo::rotate_refresh_session(
            &self.pool,
            &verifier,
            &new_session_id,
            &new_refresh_verifier,
            new_expires_at,
        )
        .await?
        else {
            return Err(AppError::AuthTokenExpired);
        };

        let user = repo::find_user_by_id(&self.pool, &user_id)
            .await?
            .ok_or(AppError::AuthTokenExpired)?;
        if user.status != "active" || user.email_verified_at.is_none() {
            repo::revoke_session_family(&self.pool, &user.id, &family_id).await?;
            return Err(AppError::AuthTokenExpired);
        }

        let access_token = encode_access_token(
            &self.config.jwt_secret,
            &user.id,
            &new_session_id,
            &family_id,
            self.config.access_token_ttl_seconds,
        )?;
        let tenants = repo::list_user_tenants(&self.pool, &user.id).await?;

        Ok((
            LoginResponseDto {
                access_token,
                expires_in: self.config.access_token_ttl_seconds,
                user: UserSummaryDto {
                    id: user.id,
                    email: user.email,
                    display_name: user.display_name,
                    email_verified: true,
                    status: user.status,
                },
                tenants,
            },
            new_refresh_token,
        ))
    }

    pub async fn logout(&self, actor: &UserActor) -> Result<(), AppError> {
        repo::revoke_session_family(&self.pool, &actor.user_id, &actor.family_id).await?;
        Ok(())
    }

    pub async fn get_me(&self, actor: &UserActor) -> Result<AccountMeDto, AppError> {
        let user = repo::find_user_by_id(&self.pool, &actor.user_id)
            .await?
            .ok_or(AppError::AuthTokenExpired)?;
        let tenants = repo::list_user_tenants(&self.pool, &user.id).await?;
        Ok(AccountMeDto {
            user: UserSummaryDto {
                id: user.id,
                email: user.email,
                display_name: user.display_name,
                email_verified: user.email_verified_at.is_some(),
                status: user.status,
            },
            tenants,
        })
    }

    pub async fn list_sessions(
        &self,
        actor: &UserActor,
    ) -> Result<Vec<SessionSummaryDto>, AppError> {
        repo::list_user_sessions(&self.pool, &actor.user_id).await
    }

    pub async fn revoke_session(
        &self,
        actor: &UserActor,
        session_id: &str,
    ) -> Result<(), AppError> {
        let ok = repo::revoke_session_by_id(&self.pool, &actor.user_id, session_id).await?;
        if !ok {
            return Err(AppError::NotFound);
        }
        Ok(())
    }

    /// 校验 Bearer JWT 并实时核对数据库会话有效性与账号状态。
    pub async fn authenticate_bearer(&self, token: &str) -> Result<UserActor, AppError> {
        let claims = decode_access_token(&self.config.jwt_secret, token)?;
        let session = repo::find_active_session_by_id(&self.pool, &claims.sid, &claims.sub)
            .await?
            .ok_or(AppError::AuthTokenExpired)?;

        if session.family_id != claims.fid {
            return Err(AppError::AuthTokenExpired);
        }

        let user = repo::find_user_by_id(&self.pool, &claims.sub)
            .await?
            .ok_or(AppError::AuthTokenExpired)?;
        if user.status != "active" || user.email_verified_at.is_none() {
            return Err(AppError::AuthTokenExpired);
        }

        Ok(UserActor {
            user_id: user.id,
            email: user.email,
            display_name: user.display_name,
            session_id: session.id,
            family_id: session.family_id,
        })
    }

    /// 校验 CI / Webhook `X-API-Key`（SHA-256 查表 + 有效期校验）。
    pub async fn authenticate_api_key(&self, raw_key: &str) -> Result<CiActor, AppError> {
        let key_hash = sha256_hex(raw_key.trim());
        let resolved = repo::resolve_api_key(&self.pool, &key_hash)
            .await?
            .ok_or(AppError::AuthRequired)?;

        if let Some(exp) = resolved.expires_at {
            if exp <= Utc::now() {
                return Err(AppError::AuthTokenExpired);
            }
        }

        let scopes: Vec<String> = serde_json::from_value(resolved.scopes).unwrap_or_default();
        Ok(CiActor {
            api_key_id: resolved.api_key_id,
            tenant_id: resolved.tenant_id,
            project_id: resolved.project_id,
            scopes,
        })
    }

    pub async fn authenticate_headers(
        &self,
        authorization: Option<&str>,
        api_key: Option<&str>,
    ) -> Result<ActorContext, AppError> {
        if let Some(auth) = authorization {
            if let Some(bearer) = auth
                .strip_prefix("Bearer ")
                .or_else(|| auth.strip_prefix("bearer "))
            {
                let user = self.authenticate_bearer(bearer.trim()).await?;
                return Ok(ActorContext::User(user));
            }
            return Err(AppError::AuthRequired);
        }
        if let Some(key) = api_key {
            let ci = self.authenticate_api_key(key).await?;
            return Ok(ActorContext::Ci(ci));
        }
        Err(AppError::AuthRequired)
    }
}
