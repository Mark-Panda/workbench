use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::crypto::SecretCipher;
use crate::error::{EngineError, EngineResult};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestCredentialDto {
    pub id: String,
    pub label: String,
    pub target_scope: String,
    pub username: String,
    pub masked_password: String,
    pub notes: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateTestCredentialRequest {
    pub label: String,
    #[serde(default)]
    pub target_scope: String,
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub notes: String,
}

#[derive(sqlx::FromRow)]
struct CredentialRow {
    id: String,
    label: String,
    target_scope: String,
    username: String,
    password_enc: String,
    notes: String,
    created_at: String,
    updated_at: String,
}

impl From<CredentialRow> for TestCredentialDto {
    fn from(r: CredentialRow) -> Self {
        Self {
            id: r.id,
            label: r.label,
            target_scope: r.target_scope,
            username: r.username,
            masked_password: "••••••••".to_string(),
            notes: r.notes,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

/// 本地加密测试账号库：密码采用 AES-256-GCM 密文存储，严禁进入日志、模型提示词或前端态；
/// 仅在执行真机/桌面输入前在内存中替换 `{{CRED:<id>:username}}` / `{{CRED:<id>:password}}` 占位符。
#[derive(Clone)]
pub struct TestCredentialService {
    pool: SqlitePool,
    cipher: SecretCipher,
}

impl TestCredentialService {
    pub fn new(pool: SqlitePool, cipher: SecretCipher) -> Self {
        Self { pool, cipher }
    }

    pub async fn list_credentials(&self) -> EngineResult<Vec<TestCredentialDto>> {
        let rows: Vec<CredentialRow> = sqlx::query_as(
            "SELECT id, label, target_scope, username, password_enc, notes, created_at, updated_at
             FROM test_credentials
             ORDER BY updated_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn create_credential(
        &self,
        req: CreateTestCredentialRequest,
    ) -> EngineResult<TestCredentialDto> {
        if req.label.trim().is_empty() {
            return Err(EngineError::BadRequest("账号标签不能为空".to_string()));
        }
        if req.username.trim().is_empty() {
            return Err(EngineError::BadRequest("用户名不能为空".to_string()));
        }
        if req.password.is_empty() {
            return Err(EngineError::BadRequest("密码不能为空".to_string()));
        }

        let id = format!("cred_{}", ulid::Ulid::generate());
        let now = Utc::now().to_rfc3339();
        let password_enc = self
            .cipher
            .encrypt(&req.password)
            .map_err(|e| EngineError::Internal(format!("加密测试密码失败：{e}")))?;

        sqlx::query(
            "INSERT INTO test_credentials
             (id, label, target_scope, username, password_enc, notes, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(req.label.trim())
        .bind(req.target_scope.trim())
        .bind(req.username.trim())
        .bind(&password_enc)
        .bind(req.notes.trim())
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await
        .map_err(|err| {
            if err.to_string().contains("UNIQUE constraint failed") {
                EngineError::Conflict("同名测试账号标签已存在，请更换名称".to_string())
            } else {
                EngineError::Database(err)
            }
        })?;

        let row: CredentialRow = sqlx::query_as(
            "SELECT id, label, target_scope, username, password_enc, notes, created_at, updated_at
             FROM test_credentials WHERE id = ?",
        )
        .bind(&id)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.into())
    }

    pub async fn delete_credential(&self, id: &str) -> EngineResult<()> {
        let res = sqlx::query("DELETE FROM test_credentials WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(EngineError::NotFound("未找到指定的测试账号凭据".to_string()));
        }
        Ok(())
    }

    /// 仅在内存中解析 `{{CRED:<id>:username}}` 与 `{{CRED:<id>:password}}` 占位符，返回真实输入文本。
    /// 调用方严禁将返回值写入日志、数据库步骤详情或模型上下文。
    pub async fn resolve_placeholders_in_memory(&self, raw: &str) -> String {
        if !raw.contains("{{CRED:") {
            return raw.to_string();
        }
        let mut out = String::with_capacity(raw.len());
        let mut rest = raw;
        while let Some(start) = rest.find("{{CRED:") {
            out.push_str(&rest[..start]);
            let after_prefix = &rest[start + 7..];
            let Some(end) = after_prefix.find("}}") else {
                out.push_str(&rest[start..]);
                return out;
            };
            let token = &after_prefix[..end];
            if let Some((cred_id, field)) = token.split_once(':') {
                if let Ok(Some(row)) = sqlx::query_as::<_, CredentialRow>(
                    "SELECT id, label, target_scope, username, password_enc, notes, created_at, updated_at
                     FROM test_credentials WHERE id = ?",
                )
                .bind(cred_id.trim())
                .fetch_optional(&self.pool)
                .await
                {
                    match field.trim() {
                        "username" => out.push_str(&row.username),
                        "password" => {
                            if let Ok(plain) = self.cipher.decrypt(&row.password_enc) {
                                out.push_str(&plain);
                            }
                        }
                        _ => out.push_str(&rest[start..start + 7 + end + 2]),
                    }
                } else {
                    out.push_str(&rest[start..start + 7 + end + 2]);
                }
            } else {
                out.push_str(&rest[start..start + 7 + end + 2]);
            }
            rest = &after_prefix[end + 2..];
        }
        out.push_str(rest);
        out
    }
}
