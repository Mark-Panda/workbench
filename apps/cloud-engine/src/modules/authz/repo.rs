use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};

use crate::error::AppError;
use crate::modules::authz::domain::{
    OverrideEffect, PermissionKey, PermissionOverrideItem, ProjectAssignmentSpec, ProjectRole,
    TenantRole,
};

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct ProjectSummaryDto {
    pub id: String,
    pub key_code: String,
    pub name: String,
    pub description: Option<String>,
    pub project_role: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InvitationSummaryDto {
    pub id: String,
    pub email: String,
    pub tenant_role: String,
    pub project_assignments: Vec<ProjectAssignmentSpec>,
    pub expires_at: DateTime<Utc>,
    pub accepted_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectMemberDto {
    pub user_id: String,
    pub email: String,
    pub display_name: String,
    pub project_role: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct InvitationRow {
    pub id: String,
    pub tenant_id: String,
    pub email: String,
    pub tenant_role: String,
    pub project_assignments: Value,
    pub expires_at: DateTime<Utc>,
    pub accepted_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct NewInvitationParams<'a> {
    pub id: &'a str,
    pub tenant_id: &'a str,
    pub email: &'a str,
    pub tenant_role: &'a str,
    pub verifier_ref: &'a str,
    pub invited_by: &'a str,
    pub expires_at: DateTime<Utc>,
    pub project_assignments: &'a Value,
}

pub async fn resolve_invitation_tenant(
    pool: &PgPool,
    verifier_ref: &str,
) -> Result<Option<String>, AppError> {
    let row: Option<(Option<String>,)> =
        sqlx::query_as("SELECT public.auth_resolve_invitation_tenant($1)")
            .bind(verifier_ref)
            .fetch_optional(pool)
            .await?;
    Ok(row.and_then(|(t,)| t))
}

pub async fn resolve_user_project_tenant(
    pool: &PgPool,
    user_id: &str,
    project_id: &str,
) -> Result<Option<String>, AppError> {
    let row: Option<(Option<String>,)> =
        sqlx::query_as("SELECT public.auth_resolve_user_project_tenant($1, $2)")
            .bind(user_id)
            .bind(project_id)
            .fetch_optional(pool)
            .await?;
    Ok(row.and_then(|(t,)| t))
}

pub async fn get_tenant_role(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    user_id: &str,
) -> Result<Option<TenantRole>, AppError> {
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT tenant_role FROM tenant_members WHERE tenant_id = $1 AND user_id = $2",
    )
    .bind(tenant_id)
    .bind(user_id)
    .fetch_optional(&mut **tx)
    .await?;

    Ok(row.and_then(|(r,)| TenantRole::parse(&r)))
}

pub async fn get_tenant_authz_revision(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
) -> Result<i64, AppError> {
    let row: (i64,) = sqlx::query_as("SELECT authz_revision FROM tenants WHERE id = $1")
        .bind(tenant_id)
        .fetch_one(&mut **tx)
        .await?;
    Ok(row.0)
}

pub async fn bump_tenant_authz_revision(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    expected_revision: Option<i64>,
) -> Result<i64, AppError> {
    let row: Option<(i64,)> = if let Some(expected) = expected_revision {
        sqlx::query_as(
            "UPDATE tenants
             SET authz_revision = authz_revision + 1, updated_at = NOW()
             WHERE id = $1 AND authz_revision = $2
             RETURNING authz_revision",
        )
        .bind(tenant_id)
        .bind(expected)
        .fetch_optional(&mut **tx)
        .await?
    } else {
        sqlx::query_as(
            "UPDATE tenants
             SET authz_revision = authz_revision + 1, updated_at = NOW()
             WHERE id = $1
             RETURNING authz_revision",
        )
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await?
    };

    match row {
        Some((new_rev,)) => Ok(new_rev),
        None => Err(AppError::PreconditionFailed),
    }
}

pub async fn get_project_member_role(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    user_id: &str,
) -> Result<Option<ProjectRole>, AppError> {
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT project_role
         FROM project_members
         WHERE tenant_id = $1 AND project_id = $2 AND user_id = $3",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(user_id)
    .fetch_optional(&mut **tx)
    .await?;

    Ok(row.and_then(|(r,)| ProjectRole::parse(&r)))
}

pub async fn list_project_user_overrides(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    user_id: &str,
) -> Result<Vec<PermissionOverrideItem>, AppError> {
    let rows: Vec<(String, String, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT permission_key, effect, expires_at
         FROM project_user_permissions
         WHERE tenant_id = $1 AND project_id = $2 AND user_id = $3
         ORDER BY permission_key ASC",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(user_id)
    .fetch_all(&mut **tx)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for (k, e, exp) in rows {
        if let (Some(key), Some(effect)) = (PermissionKey::parse(&k), OverrideEffect::parse(&e)) {
            out.push(PermissionOverrideItem {
                permission_key: key,
                effect,
                expires_at: exp,
            });
        }
    }
    Ok(out)
}

pub async fn list_member_projects(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    user_id: &str,
) -> Result<Vec<ProjectSummaryDto>, AppError> {
    let rows: Vec<ProjectSummaryDto> = sqlx::query_as(
        "SELECT p.id, p.key_code, p.name, p.description, pm.project_role, p.created_at
         FROM projects p
         JOIN project_members pm
           ON pm.tenant_id = p.tenant_id
          AND pm.project_id = p.id
         WHERE p.tenant_id = $1 AND pm.user_id = $2
         ORDER BY p.created_at ASC, p.id ASC",
    )
    .bind(tenant_id)
    .bind(user_id)
    .fetch_all(&mut **tx)
    .await?;

    Ok(rows)
}

pub async fn project_exists(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
) -> Result<bool, AppError> {
    let row: Option<(String,)> =
        sqlx::query_as("SELECT id FROM projects WHERE tenant_id = $1 AND id = $2")
            .bind(tenant_id)
            .bind(project_id)
            .fetch_optional(&mut **tx)
            .await?;
    Ok(row.is_some())
}

pub async fn insert_project(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    key_code: &str,
    name: &str,
    description: Option<&str>,
) -> Result<DateTime<Utc>, AppError> {
    let row: (DateTime<Utc>,) = sqlx::query_as(
        "INSERT INTO projects (id, tenant_id, key_code, name, description)
         VALUES ($1, $2, $3, $4, $5)
         RETURNING created_at",
    )
    .bind(project_id)
    .bind(tenant_id)
    .bind(key_code)
    .bind(name)
    .bind(description)
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| match &e {
        sqlx::Error::Database(db_err) if db_err.code().as_deref() == Some("23505") => {
            AppError::Conflict("project key_code already exists in tenant".to_string())
        }
        _ => AppError::from(e),
    })?;
    Ok(row.0)
}

pub async fn insert_invitation(
    tx: &mut Transaction<'static, Postgres>,
    params: NewInvitationParams<'_>,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO tenant_invitations
            (id, tenant_id, email, tenant_role, verifier_ref, invited_by, expires_at, project_assignments)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(params.id)
    .bind(params.tenant_id)
    .bind(params.email)
    .bind(params.tenant_role)
    .bind(params.verifier_ref)
    .bind(params.invited_by)
    .bind(params.expires_at)
    .bind(params.project_assignments)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn list_invitations(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
) -> Result<Vec<InvitationSummaryDto>, AppError> {
    let rows: Vec<InvitationRow> = sqlx::query_as(
        "SELECT id, tenant_id, email, tenant_role, project_assignments, expires_at, accepted_at, revoked_at
         FROM tenant_invitations
         WHERE tenant_id = $1
         ORDER BY expires_at DESC, id DESC",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| InvitationSummaryDto {
            id: r.id,
            email: r.email,
            tenant_role: r.tenant_role,
            project_assignments: serde_json::from_value(r.project_assignments).unwrap_or_default(),
            expires_at: r.expires_at,
            accepted_at: r.accepted_at,
            revoked_at: r.revoked_at,
        })
        .collect())
}

pub async fn lock_invitation_by_verifier(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    verifier_ref: &str,
) -> Result<Option<InvitationRow>, AppError> {
    let row: Option<InvitationRow> = sqlx::query_as(
        "SELECT id, tenant_id, email, tenant_role, project_assignments, expires_at, accepted_at, revoked_at
         FROM tenant_invitations
         WHERE tenant_id = $1 AND verifier_ref = $2
         FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(verifier_ref)
    .fetch_optional(&mut **tx)
    .await?;

    Ok(row)
}

pub async fn mark_invitation_accepted(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    invitation_id: &str,
) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE tenant_invitations SET accepted_at = NOW() WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant_id)
    .bind(invitation_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn upsert_tenant_member(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    user_id: &str,
    tenant_role: &str,
) -> Result<(), AppError> {
    let id = format!("tm_{}", ulid::Ulid::generate());
    sqlx::query(
        "INSERT INTO tenant_members (id, tenant_id, user_id, tenant_role)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (tenant_id, user_id) DO NOTHING",
    )
    .bind(&id)
    .bind(tenant_id)
    .bind(user_id)
    .bind(tenant_role)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn upsert_project_member(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    user_id: &str,
    project_role: &str,
) -> Result<(), AppError> {
    let id = format!("pm_{}", ulid::Ulid::generate());
    sqlx::query(
        "INSERT INTO project_members (id, tenant_id, project_id, user_id, project_role)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (tenant_id, project_id, user_id)
         DO UPDATE SET project_role = EXCLUDED.project_role",
    )
    .bind(&id)
    .bind(tenant_id)
    .bind(project_id)
    .bind(user_id)
    .bind(project_role)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn delete_project_member(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    user_id: &str,
) -> Result<bool, AppError> {
    let res = sqlx::query(
        "DELETE FROM project_members
         WHERE tenant_id = $1 AND project_id = $2 AND user_id = $3",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(user_id)
    .execute(&mut **tx)
    .await?;
    Ok(res.rows_affected() > 0)
}

pub async fn list_project_members(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
) -> Result<Vec<ProjectMemberDto>, AppError> {
    let rows: Vec<(String, String, String, String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT pm.user_id, u.email, u.display_name, pm.project_role, pm.created_at
         FROM project_members pm
         JOIN users u ON u.id = pm.user_id
         WHERE pm.tenant_id = $1 AND pm.project_id = $2
         ORDER BY pm.created_at ASC, pm.user_id ASC",
    )
    .bind(tenant_id)
    .bind(project_id)
    .fetch_all(&mut **tx)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| ProjectMemberDto {
            user_id: r.0,
            email: r.1,
            display_name: r.2,
            project_role: r.3,
            created_at: r.4,
        })
        .collect())
}

pub async fn replace_project_user_overrides(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    target_user_id: &str,
    changed_by: &str,
    reason: &str,
    overrides: &[PermissionOverrideItem],
) -> Result<(), AppError> {
    sqlx::query(
        "DELETE FROM project_user_permissions
         WHERE tenant_id = $1 AND project_id = $2 AND user_id = $3",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(target_user_id)
    .execute(&mut **tx)
    .await?;

    for item in overrides {
        sqlx::query(
            "INSERT INTO project_user_permissions
                (tenant_id, project_id, user_id, permission_key, effect, expires_at, changed_by, reason)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(tenant_id)
        .bind(project_id)
        .bind(target_user_id)
        .bind(item.permission_key.as_str())
        .bind(item.effect.as_str())
        .bind(item.expires_at)
        .bind(changed_by)
        .bind(reason)
        .execute(&mut **tx)
        .await?;
    }

    Ok(())
}
