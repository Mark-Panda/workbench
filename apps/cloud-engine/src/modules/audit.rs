use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};

use crate::error::AppError;

pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[derive(Debug, Clone)]
pub struct NewAuditEntry<'a> {
    pub tenant_id: &'a str,
    pub project_id: Option<&'a str>,
    pub actor_id: &'a str,
    pub actor_type: &'a str,
    pub action: &'a str,
    pub target_type: &'a str,
    pub target_id: &'a str,
    pub detail: Value,
    pub client_ip: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct AuditLogRecord {
    pub id: String,
    pub tenant_id: String,
    pub project_id: Option<String>,
    pub actor_id: String,
    pub actor_type: String,
    pub action: String,
    pub target_type: String,
    pub target_id: String,
    pub detail: Value,
    pub prev_hash: String,
    pub entry_hash: String,
    pub created_at: DateTime<Utc>,
}

pub fn compute_entry_hash(prev_hash: &str, entry: &NewAuditEntry<'_>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prev_hash.as_bytes());
    hasher.update(b"|");
    hasher.update(entry.tenant_id.as_bytes());
    hasher.update(b"|");
    hasher.update(entry.project_id.unwrap_or("").as_bytes());
    hasher.update(b"|");
    hasher.update(entry.actor_id.as_bytes());
    hasher.update(b"|");
    hasher.update(entry.actor_type.as_bytes());
    hasher.update(b"|");
    hasher.update(entry.action.as_bytes());
    hasher.update(b"|");
    hasher.update(entry.target_type.as_bytes());
    hasher.update(b"|");
    hasher.update(entry.target_id.as_bytes());
    hasher.update(b"|");
    let canonical = serde_json::to_string(&entry.detail).unwrap_or_else(|_| "{}".to_string());
    hasher.update(canonical.as_bytes());
    hex::encode(hasher.finalize())
}

/// 在调用方已建立的租户 RLS 事务内追加防篡改哈希链审计日志。
/// 严禁把密码、令牌、挑战明文或敏感业务正文写入 `detail`。
pub async fn append_audit_log(
    tx: &mut Transaction<'static, Postgres>,
    entry: NewAuditEntry<'_>,
) -> Result<String, AppError> {
    // 锁定租户行保证同一租户的哈希链严格串行
    let _ = sqlx::query("SELECT id FROM tenants WHERE id = $1 FOR UPDATE")
        .bind(entry.tenant_id)
        .execute(&mut **tx)
        .await?;

    let prev_hash: Option<(String,)> = sqlx::query_as(
        "SELECT entry_hash
         FROM audit_logs
         WHERE tenant_id = $1
         ORDER BY created_at DESC, id DESC
         LIMIT 1",
    )
    .bind(entry.tenant_id)
    .fetch_optional(&mut **tx)
    .await?;

    let prev = prev_hash
        .map(|(h,)| h)
        .unwrap_or_else(|| GENESIS_HASH.to_string());
    let id = format!("aud_{}", ulid::Ulid::generate());
    let entry_hash = compute_entry_hash(&prev, &entry);

    sqlx::query(
        "INSERT INTO audit_logs
            (id, tenant_id, project_id, actor_id, actor_type, action, target_type, target_id, detail, client_ip, prev_hash, entry_hash)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
    )
    .bind(&id)
    .bind(entry.tenant_id)
    .bind(entry.project_id)
    .bind(entry.actor_id)
    .bind(entry.actor_type)
    .bind(entry.action)
    .bind(entry.target_type)
    .bind(entry.target_id)
    .bind(&entry.detail)
    .bind(entry.client_ip)
    .bind(&prev)
    .bind(&entry_hash)
    .execute(&mut **tx)
    .await?;

    Ok(id)
}

pub async fn list_and_verify_audit_logs(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    limit: i64,
    verify_chain: bool,
) -> Result<(Vec<AuditLogRecord>, Option<bool>), AppError> {
    let rows: Vec<AuditLogRecord> = sqlx::query_as(
        "SELECT id, tenant_id, project_id, actor_id, actor_type, action, target_type, target_id, detail, prev_hash, entry_hash, created_at
         FROM audit_logs
         WHERE tenant_id = $1
         ORDER BY created_at ASC, id ASC",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await?;

    let chain_valid = if verify_chain {
        let mut expected_prev = GENESIS_HASH.to_string();
        let mut ok = true;
        for row in &rows {
            if row.prev_hash != expected_prev {
                ok = false;
                break;
            }
            let entry_view = NewAuditEntry {
                tenant_id: &row.tenant_id,
                project_id: row.project_id.as_deref(),
                actor_id: &row.actor_id,
                actor_type: &row.actor_type,
                action: &row.action,
                target_type: &row.target_type,
                target_id: &row.target_id,
                detail: row.detail.clone(),
                client_ip: None,
            };
            let recomputed = compute_entry_hash(&row.prev_hash, &entry_view);
            if recomputed != row.entry_hash {
                ok = false;
                break;
            }
            expected_prev = row.entry_hash.clone();
        }
        Some(ok)
    } else {
        None
    };

    let mut records: Vec<AuditLogRecord> = rows
        .into_iter()
        .rev()
        .take(limit.clamp(1, 200) as usize)
        .collect();
    records.shrink_to_fit();

    Ok((records, chain_valid))
}
