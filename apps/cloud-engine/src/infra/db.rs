use std::future::Future;
use std::pin::Pin;

use anyhow::{bail, Context, Result};
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgPool, Postgres, Transaction};

use crate::error::AppError;

#[derive(Debug, Clone)]
pub struct TenantScope {
    pub tenant_id: String,
    pub project_id: Option<String>,
}

impl TenantScope {
    pub fn tenant_only(tenant_id: impl Into<String>) -> Self {
        Self {
            tenant_id: tenant_id.into(),
            project_id: None,
        }
    }

    pub fn with_project(tenant_id: impl Into<String>, project_id: impl Into<String>) -> Self {
        Self {
            tenant_id: tenant_id.into(),
            project_id: Some(project_id.into()),
        }
    }
}

pub async fn connect_pool(database_url: &str, max_connections: u32) -> Result<PgPool> {
    PgPoolOptions::new()
        .max_connections(max_connections)
        .connect(database_url)
        .await
        .context("failed to connect PostgreSQL pool")
}

/// 仅通过管理员/表所有者连接执行结构迁移。
pub async fn run_migrations(admin_pool: &PgPool) -> Result<()> {
    sqlx::migrate!("../../migrations")
        .run(admin_pool)
        .await
        .context("failed to run PostgreSQL migrations")?;
    Ok(())
}

/// 验证业务连接角色不具备 SUPERUSER 或 BYPASSRLS 权限（满足 05 §4.3 与工程规则）。
pub async fn verify_non_privileged_app_role(app_pool: &PgPool) -> Result<()> {
    let row: (String, bool, bool) = sqlx::query_as(
        "SELECT current_user::text, r.rolsuper, r.rolbypassrls
         FROM pg_roles r
         WHERE r.rolname = current_user",
    )
    .fetch_one(app_pool)
    .await
    .context("failed to inspect database application role privileges")?;

    let (role_name, is_super, bypass_rls) = row;
    if is_super || bypass_rls {
        bail!(
            "database role '{}' violates least-privilege requirement (rolsuper={}, rolbypassrls={})",
            role_name,
            is_super,
            bypass_rls
        );
    }
    Ok(())
}

/// 闭包式短事务 RLS 隔离（见 04 专册 §3.1）。
/// 事务首条语句设置 `app.current_tenant_id` 与 `app.current_project_id`（事务级 `is_local = true`），
/// 严禁在闭包内等待外部网络、LLM 或对象存储 I/O。
pub async fn run_in_tenant_tx<T, F>(
    pool: &PgPool,
    scope: &TenantScope,
    op: F,
) -> Result<T, AppError>
where
    F: for<'a> FnOnce(
        &'a mut Transaction<'static, Postgres>,
    ) -> Pin<Box<dyn Future<Output = Result<T, AppError>> + Send + 'a>>,
{
    let mut tx = pool.begin().await?;
    sqlx::query(
        "SELECT set_config('app.current_tenant_id', $1, true),
                set_config('app.current_project_id', $2, true)",
    )
    .bind(&scope.tenant_id)
    .bind(scope.project_id.as_deref().unwrap_or(""))
    .execute(&mut *tx)
    .await?;

    let result = op(&mut tx).await;
    match result {
        Ok(value) => {
            tx.commit().await?;
            Ok(value)
        }
        Err(err) => {
            let _ = tx.rollback().await;
            Err(err)
        }
    }
}
