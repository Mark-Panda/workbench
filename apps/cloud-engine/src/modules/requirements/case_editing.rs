use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Postgres, Transaction};

use crate::error::AppError;
use crate::infra::db::{run_in_tenant_tx, TenantScope};
use crate::modules::audit::{append_audit_log, NewAuditEntry};
use crate::modules::authz::domain::PermissionKey;
use crate::modules::identity::domain::ActorContext;
use crate::modules::requirements::connectors::BaseRecordFields;
use crate::modules::requirements::service::{
    resolve_feishu_base_url, BaseSyncItemStatusDto, DraftCaseSummaryDto, RequirementsService,
    CONNECTOR_FEISHU_BASE,
};

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateTestCaseRequest {
    #[serde(default)]
    pub expected_revision: Option<i32>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub acceptance_id: Option<String>,
    #[serde(default)]
    pub module_path: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub preconditions: Option<String>,
    #[serde(default)]
    pub steps_spec: Option<Value>,
    #[serde(default)]
    pub change_reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ArchiveTestCaseRequest {
    #[serde(default)]
    pub expected_revision: Option<i32>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ResolveSyncConflictRequest {
    pub resolution: String,
    #[serde(default)]
    pub merged_title: Option<String>,
    #[serde(default)]
    pub merged_steps_spec: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConflictSideDto {
    pub title: String,
    pub steps_spec: Value,
    pub revision: Option<i32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncConflictDetailDto {
    pub operation_key: String,
    pub case_id: String,
    pub base: Option<ConflictSideDto>,
    pub local: ConflictSideDto,
    pub remote: ConflictSideDto,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct TestCaseRevisionDto {
    pub revision: i32,
    pub title: String,
    pub acceptance_id: Option<String>,
    pub module_path: Option<String>,
    pub platform: String,
    pub preconditions: Option<String>,
    pub steps_spec: Value,
    pub source: String,
    pub change_reason: Option<String>,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TestCaseEditResultDto {
    pub case: DraftCaseSummaryDto,
    pub sync: Option<BaseSyncItemStatusDto>,
}

pub(crate) struct NewCaseRevision<'a> {
    pub tenant_id: &'a str,
    pub project_id: &'a str,
    pub case_id: &'a str,
    pub revision: i32,
    pub title: &'a str,
    pub acceptance_id: Option<&'a str>,
    pub module_path: Option<&'a str>,
    pub platform: &'a str,
    pub preconditions: Option<&'a str>,
    pub steps_spec: &'a Value,
    pub source: &'a str,
    pub change_reason: Option<&'a str>,
    pub created_by: Option<&'a str>,
    pub agent_run_id: Option<&'a str>,
    pub created_at: DateTime<Utc>,
}

pub(crate) async fn insert_case_revision_tx(
    tx: &mut Transaction<'static, Postgres>,
    r: NewCaseRevision<'_>,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO test_case_revisions
            (tenant_id, project_id, case_id, revision, title, acceptance_id, module_path,
             platform, preconditions, steps_spec, source, change_reason, created_by,
             agent_run_id, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
    )
    .bind(r.tenant_id)
    .bind(r.project_id)
    .bind(r.case_id)
    .bind(r.revision)
    .bind(r.title)
    .bind(r.acceptance_id)
    .bind(r.module_path)
    .bind(r.platform)
    .bind(r.preconditions)
    .bind(r.steps_spec)
    .bind(r.source)
    .bind(r.change_reason)
    .bind(r.created_by)
    .bind(r.agent_run_id)
    .bind(r.created_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) fn validate_title(raw: &str) -> Result<(), AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::BadRequest("title must not be empty".to_string()));
    }
    if trimmed.chars().count() > 200 {
        return Err(AppError::BadRequest(
            "title must be at most 200 characters".to_string(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_steps_spec(value: &Value) -> Result<(), AppError> {
    match value {
        Value::Array(items) if !items.is_empty() => {}
        Value::Object(map) if !map.is_empty() => {}
        _ => {
            return Err(AppError::BadRequest(
                "steps_spec must be a non-empty JSON array or object".to_string(),
            ))
        }
    }
    let size = serde_json::to_string(value)
        .map(|s| s.len())
        .unwrap_or(usize::MAX);
    if size > 256 * 1024 {
        return Err(AppError::BadRequest("steps_spec is too large".to_string()));
    }
    Ok(())
}

pub(crate) fn validate_platform(raw: &str) -> Result<String, AppError> {
    let platform = raw.trim().to_ascii_lowercase();
    if !matches!(
        platform.as_str(),
        "web" | "android" | "ios" | "harmony" | "desktop_macos" | "desktop_windows"
    ) {
        return Err(AppError::BadRequest(format!(
            "unsupported platform '{platform}'"
        )));
    }
    Ok(platform)
}

fn normalize_optional(raw: Option<&str>) -> Option<Option<String>> {
    raw.map(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn normalize_reason(raw: Option<&str>) -> Result<Option<String>, AppError> {
    let Some(value) = raw else { return Ok(None) };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > 500 {
        return Err(AppError::BadRequest(
            "change_reason must be at most 500 characters".to_string(),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

#[derive(Clone)]
pub(crate) struct PendingSync {
    pub op_key: String,
    pub app_token: String,
    pub table_id: String,
    pub existing_record_id: Option<String>,
    pub fields: BaseRecordFields,
}

#[derive(sqlx::FromRow)]
struct CaseDbRow {
    id: String,
    owner_user_id: Option<String>,
    visibility_scope: String,
    prd_id: Option<String>,
    acceptance_id: Option<String>,
    title: String,
    module_path: Option<String>,
    platform: String,
    preconditions: Option<String>,
    steps_spec: Value,
    review_status: String,
    revision: i32,
    base_record_id: Option<String>,
    sync_status: String,
}

fn case_visible(actor_user_id: Option<&str>, row: &CaseDbRow) -> bool {
    row.visibility_scope == "project"
        || actor_user_id.is_some_and(|uid| row.owner_user_id.as_deref() == Some(uid))
}

pub(crate) async fn has_unresolved_conflict_tx(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    case_id: &str,
) -> Result<bool, AppError> {
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM project_sync_operations
         WHERE tenant_id = $1 AND project_id = $2
           AND connector_id = $3 AND direction = 'outbound'
           AND LEFT(operation_key, length($4)) = $4 AND state = 'conflict'
         LIMIT 1",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(CONNECTOR_FEISHU_BASE)
    .bind(format!("base_sync:{case_id}:"))
    .fetch_optional(&mut **tx)
    .await?;
    Ok(found.is_some())
}

pub(crate) async fn load_binding_tx(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    case_id: &str,
) -> Result<Option<(String, String, Option<String>)>, AppError> {
    #[derive(sqlx::FromRow)]
    struct BindingRow {
        feishu_app_or_doc_token: String,
        feishu_table_id: Option<String>,
        feishu_record_id: Option<String>,
    }
    let row: Option<BindingRow> = sqlx::query_as(
        "SELECT feishu_app_or_doc_token, feishu_table_id, feishu_record_id
         FROM feishu_bindings
         WHERE tenant_id = $1 AND project_id = $2
           AND local_entity_type = 'test_case' AND local_entity_id = $3
           AND feishu_carrier_type = 'bitable_record'",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(case_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|b| {
        (
            b.feishu_app_or_doc_token,
            b.feishu_table_id.unwrap_or_default(),
            b.feishu_record_id,
        )
    }))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn enqueue_case_sync_tx(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    case_id: &str,
    revision: i32,
    base_record_id: Option<&str>,
    mut fields: BaseRecordFields,
    default_target: Option<&(String, String)>,
    change_source: &str,
    now: DateTime<Utc>,
) -> Result<Option<PendingSync>, AppError> {
    let binding = load_binding_tx(tx, tenant_id, project_id, case_id).await?;
    let (app_token, table_id, existing_record_id) = match (&binding, default_target) {
        (Some((app, table, record)), _) if !app.trim().is_empty() && !table.trim().is_empty() => (
            app.clone(),
            table.clone(),
            record
                .clone()
                .or_else(|| base_record_id.map(str::to_string)),
        ),
        (None, Some((app, table))) if base_record_id.is_some() => (
            app.clone(),
            table.clone(),
            base_record_id.map(str::to_string),
        ),
        _ => (String::new(), String::new(), None),
    };
    if app_token.trim().is_empty()
        || table_id.trim().is_empty()
        || (base_record_id.is_none() && binding.is_none())
    {
        return Ok(None);
    }

    fields.revision = revision;
    let op_key = format!("base_sync:{case_id}:rev{revision}");
    let reference = json!({
        "test_case_id": case_id,
        "revision": revision,
        "base_app_token": app_token,
        "base_table_id": table_id,
        "existing_record_id": existing_record_id,
        "change_source": change_source,
    });
    sqlx::query(
        "INSERT INTO project_sync_operations
            (tenant_id, project_id, connector_id, direction, operation_key, state, reference, attempts, updated_at)
         VALUES ($1, $2, $3, 'outbound', $4, 'pending', $5, 0, $6)
         ON CONFLICT (tenant_id, project_id, connector_id, direction, operation_key)
         DO UPDATE SET state = 'pending', reference = EXCLUDED.reference, updated_at = EXCLUDED.updated_at",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(CONNECTOR_FEISHU_BASE)
    .bind(&op_key)
    .bind(&reference)
    .bind(now)
    .execute(&mut **tx)
    .await?;

    Ok(Some(PendingSync {
        op_key,
        app_token,
        table_id,
        existing_record_id,
        fields,
    }))
}

impl RequirementsService {
    pub(super) async fn flush_pending_sync(
        &self,
        tenant_id: &str,
        project_id: &str,
        case_id: &str,
        pending: PendingSync,
    ) -> Result<BaseSyncItemStatusDto, AppError> {
        let write_res = self
            .base
            .upsert_record(
                &pending.app_token,
                &pending.table_id,
                &pending.op_key,
                pending.existing_record_id.as_deref(),
                &pending.fields,
            )
            .await;
        self.persist_base_write_outcome(
            tenant_id,
            project_id,
            case_id,
            &pending.op_key,
            &pending.app_token,
            &pending.table_id,
            pending.fields.revision,
            write_res,
        )
        .await
    }
}

impl RequirementsService {
    /// 人工修改用例：乐观锁校验 revision，生成新的不可变修订；已绑定飞书的用例登记出站同步并立即尝试写入。
    pub async fn update_test_case(
        &self,
        actor: &ActorContext,
        project_id: &str,
        case_id: &str,
        req: UpdateTestCaseRequest,
    ) -> Result<TestCaseEditResultDto, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::RequirementsEdit)?;

        let expected_revision = req.expected_revision.ok_or_else(|| {
            AppError::PreconditionRequired(
                "expected_revision or If-Match header is required".to_string(),
            )
        })?;
        if expected_revision <= 0 {
            return Err(AppError::BadRequest(
                "expected_revision must be positive".to_string(),
            ));
        }

        let title = match req.title.as_deref() {
            Some(raw) => {
                validate_title(raw)?;
                Some(raw.trim().to_string())
            }
            None => None,
        };
        let platform = match req.platform.as_deref() {
            Some(raw) => Some(validate_platform(raw)?),
            None => None,
        };
        if let Some(spec) = req.steps_spec.as_ref() {
            validate_steps_spec(spec)?;
        }
        let change_reason = normalize_reason(req.change_reason.as_deref())?;
        let acceptance_id_update = normalize_optional(req.acceptance_id.as_deref());
        let module_path_update = normalize_optional(req.module_path.as_deref());
        let preconditions_update = normalize_optional(req.preconditions.as_deref());
        let steps_spec_update = req.steps_spec.clone();

        let has_any_update = title.is_some()
            || platform.is_some()
            || steps_spec_update.is_some()
            || acceptance_id_update.is_some()
            || module_path_update.is_some()
            || preconditions_update.is_some();
        if !has_any_update {
            return Err(AppError::BadRequest(
                "no editable fields provided".to_string(),
            ));
        }

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let now = self.clock.now();
        let case_id_owned = case_id.to_string();
        let actor_id = actor.actor_id().to_string();
        let actor_type = actor.actor_kind().to_string();
        let actor_user_id = actor.as_user().map(|u| u.user_id.clone());
        let default_target = self.default_base_target.clone();

        let (case_id_out, pending) = run_in_tenant_tx(&self.pool, &scope, {
            let tid = tid.clone();
            let pid = pid.clone();
            let case_id_owned = case_id_owned.clone();
            let actor_id = actor_id.clone();
            let actor_type = actor_type.clone();
            let actor_user_id = actor_user_id.clone();
            let title = title.clone();
            let platform = platform.clone();
            let acceptance_id_update = acceptance_id_update.clone();
            let module_path_update = module_path_update.clone();
            let preconditions_update = preconditions_update.clone();
            let steps_spec_update = steps_spec_update.clone();
            let change_reason = change_reason.clone();
            move |tx| {
                Box::pin(async move {
                    let row: Option<CaseDbRow> = sqlx::query_as(
                        "SELECT id, owner_user_id, visibility_scope, prd_id, acceptance_id, title,
                                module_path, platform, preconditions, steps_spec, review_status,
                                revision, base_record_id, sync_status
                         FROM test_cases
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3
                         FOR UPDATE",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&case_id_owned)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let Some(row) = row else {
                        return Err(AppError::NotFound);
                    };
                    if !case_visible(actor_user_id.as_deref(), &row) {
                        return Err(AppError::NotFound);
                    }
                    if row.review_status == "archived" || row.sync_status == "archived" {
                        return Err(AppError::Conflict(
                            "archived test case cannot be edited".to_string(),
                        ));
                    }
                    if row.revision != expected_revision {
                        return Err(AppError::Conflict(format!(
                            "test case revision is stale; current revision is {}",
                            row.revision
                        )));
                    }
                    if has_unresolved_conflict_tx(tx, &tid, &pid, &row.id).await? {
                        return Err(AppError::Conflict(
                            "resolve the existing Feishu sync conflict before editing this case"
                                .to_string(),
                        ));
                    }

                    let new_title = title.unwrap_or_else(|| row.title.clone());
                    let new_platform = platform.unwrap_or_else(|| row.platform.clone());
                    let new_acceptance_id =
                        acceptance_id_update.unwrap_or_else(|| row.acceptance_id.clone());
                    let new_module_path =
                        module_path_update.unwrap_or_else(|| row.module_path.clone());
                    let new_preconditions =
                        preconditions_update.unwrap_or_else(|| row.preconditions.clone());
                    let new_steps_spec =
                        steps_spec_update.unwrap_or_else(|| row.steps_spec.clone());

                    if let (Some(prd_id), Some(acc_id)) =
                        (row.prd_id.as_deref(), new_acceptance_id.as_deref())
                    {
                        if Some(acc_id) != row.acceptance_id.as_deref() {
                            let parsed: Option<Value> = sqlx::query_scalar(
                                "SELECT parsed_features FROM prd_documents
                                 WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                            )
                            .bind(&tid)
                            .bind(&pid)
                            .bind(prd_id)
                            .fetch_optional(&mut **tx)
                            .await?;
                            if let Some(Value::Array(items)) = parsed {
                                let ids: Vec<&str> =
                                    items.iter().filter_map(|v| v.as_str()).collect();
                                if !ids.is_empty() && !ids.contains(&acc_id) {
                                    return Err(AppError::BadRequest(
                                        "acceptance_id does not belong to the linked requirement"
                                            .to_string(),
                                    ));
                                }
                            }
                        }
                    }

                    let mut changed_fields = Vec::new();
                    if new_title != row.title {
                        changed_fields.push("title");
                    }
                    if new_acceptance_id != row.acceptance_id {
                        changed_fields.push("acceptance_id");
                    }
                    if new_module_path != row.module_path {
                        changed_fields.push("module_path");
                    }
                    if new_platform != row.platform {
                        changed_fields.push("platform");
                    }
                    if new_preconditions != row.preconditions {
                        changed_fields.push("preconditions");
                    }
                    if new_steps_spec != row.steps_spec {
                        changed_fields.push("steps_spec");
                    }
                    if changed_fields.is_empty() {
                        return Err(AppError::BadRequest("no fields changed".to_string()));
                    }

                    let new_revision = row.revision + 1;
                    let updated = sqlx::query(
                        "UPDATE test_cases
                         SET title = $4, acceptance_id = $5, module_path = $6, platform = $7,
                             preconditions = $8, steps_spec = $9, revision = $10, updated_at = $11
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3 AND revision = $12",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&row.id)
                    .bind(&new_title)
                    .bind(&new_acceptance_id)
                    .bind(&new_module_path)
                    .bind(&new_platform)
                    .bind(&new_preconditions)
                    .bind(&new_steps_spec)
                    .bind(new_revision)
                    .bind(now)
                    .bind(expected_revision)
                    .execute(&mut **tx)
                    .await?;
                    if updated.rows_affected() == 0 {
                        return Err(AppError::Conflict(
                            "test case revision changed concurrently".to_string(),
                        ));
                    }

                    insert_case_revision_tx(
                        tx,
                        NewCaseRevision {
                            tenant_id: &tid,
                            project_id: &pid,
                            case_id: &row.id,
                            revision: new_revision,
                            title: &new_title,
                            acceptance_id: new_acceptance_id.as_deref(),
                            module_path: new_module_path.as_deref(),
                            platform: &new_platform,
                            preconditions: new_preconditions.as_deref(),
                            steps_spec: &new_steps_spec,
                            source: "human_edit",
                            change_reason: change_reason.as_deref(),
                            created_by: actor_user_id.as_deref(),
                            agent_run_id: None,
                            created_at: now,
                        },
                    )
                    .await?;

                    let pending = enqueue_case_sync_tx(
                        tx,
                        &tid,
                        &pid,
                        &row.id,
                        new_revision,
                        row.base_record_id.as_deref(),
                        BaseRecordFields {
                            case_id: row.id.clone(),
                            acceptance_id: new_acceptance_id.clone().unwrap_or_default(),
                            title: new_title.clone(),
                            revision: new_revision,
                            steps_spec: new_steps_spec.clone(),
                        },
                        default_target.as_ref(),
                        "human_edit",
                        now,
                    )
                    .await?;

                    append_audit_log(
                        tx,
                        NewAuditEntry {
                            tenant_id: &tid,
                            project_id: Some(&pid),
                            actor_id: &actor_id,
                            actor_type: &actor_type,
                            action: "test_case.updated",
                            target_type: "test_case",
                            target_id: &row.id,
                            detail: json!({
                                "revision_before": row.revision,
                                "revision_after": new_revision,
                                "changed_fields": changed_fields,
                                "change_reason": change_reason,
                                "source": "human_edit",
                            }),
                            client_ip: None,
                        },
                    )
                    .await?;

                    Ok((row.id.clone(), pending))
                })
            }
        })
        .await?;

        let sync = match pending {
            Some(p) => Some(
                self.flush_pending_sync(&authz.tenant_id, &authz.project_id, &case_id_out, p)
                    .await?,
            ),
            None => None,
        };

        let case = self
            .load_case_summary(&authz.tenant_id, &authz.project_id, &case_id_out)
            .await?;
        Ok(TestCaseEditResultDto { case, sync })
    }

    /// 归档用例：不再出现在已评审可运行清单，不物理删除以保留追溯与冻结项引用。
    pub async fn archive_test_case(
        &self,
        actor: &ActorContext,
        project_id: &str,
        case_id: &str,
        req: ArchiveTestCaseRequest,
    ) -> Result<TestCaseEditResultDto, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::RequirementsEdit)?;

        let expected_revision = req.expected_revision.ok_or_else(|| {
            AppError::PreconditionRequired(
                "expected_revision or If-Match header is required".to_string(),
            )
        })?;
        if expected_revision <= 0 {
            return Err(AppError::BadRequest(
                "expected_revision must be positive".to_string(),
            ));
        }
        let reason = normalize_reason(req.reason.as_deref())?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let now = self.clock.now();
        let case_id_owned = case_id.to_string();
        let actor_id = actor.actor_id().to_string();
        let actor_type = actor.actor_kind().to_string();
        let actor_user_id = actor.as_user().map(|u| u.user_id.clone());

        let case_id_out = run_in_tenant_tx(&self.pool, &scope, {
            let tid = tid.clone();
            let pid = pid.clone();
            let case_id_owned = case_id_owned.clone();
            let actor_id = actor_id.clone();
            let actor_type = actor_type.clone();
            let actor_user_id = actor_user_id.clone();
            let reason = reason.clone();
            move |tx| {
                Box::pin(async move {
                    let row: Option<CaseDbRow> = sqlx::query_as(
                        "SELECT id, owner_user_id, visibility_scope, prd_id, acceptance_id, title,
                                module_path, platform, preconditions, steps_spec, review_status,
                                revision, base_record_id, sync_status
                         FROM test_cases
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3
                         FOR UPDATE",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&case_id_owned)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let Some(row) = row else {
                        return Err(AppError::NotFound);
                    };
                    if !case_visible(actor_user_id.as_deref(), &row) {
                        return Err(AppError::NotFound);
                    }
                    if row.review_status == "archived" || row.sync_status == "archived" {
                        return Err(AppError::Conflict(
                            "test case is already archived".to_string(),
                        ));
                    }
                    if row.revision != expected_revision {
                        return Err(AppError::Conflict(format!(
                            "test case revision is stale; current revision is {}",
                            row.revision
                        )));
                    }
                    if has_unresolved_conflict_tx(tx, &tid, &pid, &row.id).await? {
                        return Err(AppError::Conflict(
                            "resolve the existing Feishu sync conflict before archiving this case"
                                .to_string(),
                        ));
                    }

                    let updated = sqlx::query(
                        "UPDATE test_cases
                         SET review_status = 'archived', sync_status = 'archived', updated_at = $4
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3 AND revision = $5",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&row.id)
                    .bind(now)
                    .bind(expected_revision)
                    .execute(&mut **tx)
                    .await?;
                    if updated.rows_affected() == 0 {
                        return Err(AppError::Conflict(
                            "test case revision changed concurrently".to_string(),
                        ));
                    }

                    append_audit_log(
                        tx,
                        NewAuditEntry {
                            tenant_id: &tid,
                            project_id: Some(&pid),
                            actor_id: &actor_id,
                            actor_type: &actor_type,
                            action: "test_case.archived",
                            target_type: "test_case",
                            target_id: &row.id,
                            detail: json!({
                                "revision": row.revision,
                                "reason": reason,
                            }),
                            client_ip: None,
                        },
                    )
                    .await?;

                    Ok(row.id.clone())
                })
            }
        })
        .await?;

        let case = self
            .load_case_summary(&authz.tenant_id, &authz.project_id, &case_id_out)
            .await?;
        Ok(TestCaseEditResultDto { case, sync: None })
    }

    /// 用例执行前可执行性校验（确定性断言是否被当前执行器支持）。
    pub async fn preflight_test_case(
        &self,
        actor: &ActorContext,
        project_id: &str,
        case_id: &str,
    ) -> Result<crate::modules::test_runs::preflight::CasePreflightResult, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::RequirementsRead)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let cid = case_id.to_string();
        let actor_user_id = actor.as_user().map(|u| u.user_id.clone());

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let row: Option<CaseDbRow> = sqlx::query_as(
                    "SELECT id, owner_user_id, visibility_scope, prd_id, acceptance_id, title,
                            module_path, platform, preconditions, steps_spec, review_status,
                            revision, base_record_id, sync_status
                     FROM test_cases
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&cid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(row) = row else {
                    return Err(AppError::NotFound);
                };
                if !case_visible(actor_user_id.as_deref(), &row) {
                    return Err(AppError::NotFound);
                }
                Ok(crate::modules::test_runs::preflight::validate_case_steps(
                    &row.platform,
                    &row.steps_spec,
                ))
            })
        })
        .await
    }

    /// 查看用例修订历史（仅返回当前用户可见的用例）。
    pub async fn list_test_case_revisions(
        &self,
        actor: &ActorContext,
        project_id: &str,
        case_id: &str,
    ) -> Result<Vec<TestCaseRevisionDto>, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::RequirementsRead)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let case_id_owned = case_id.to_string();
        let actor_user_id = actor.as_user().map(|u| u.user_id.clone());

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let case_row: Option<CaseDbRow> = sqlx::query_as(
                    "SELECT id, owner_user_id, visibility_scope, prd_id, acceptance_id, title,
                            module_path, platform, preconditions, steps_spec, review_status,
                            revision, base_record_id, sync_status
                     FROM test_cases
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&case_id_owned)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(case_row) = case_row else {
                    return Err(AppError::NotFound);
                };
                if !case_visible(actor_user_id.as_deref(), &case_row) {
                    return Err(AppError::NotFound);
                }

                let rows: Vec<TestCaseRevisionDto> = sqlx::query_as(
                    "SELECT revision, title, acceptance_id, module_path, platform, preconditions,
                            steps_spec, source, change_reason, created_by, created_at
                     FROM test_case_revisions
                     WHERE tenant_id = $1 AND project_id = $2 AND case_id = $3
                     ORDER BY revision DESC",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&case_id_owned)
                .fetch_all(&mut **tx)
                .await?;
                Ok(rows)
            })
        })
        .await
    }

    /// 读取飞书同步冲突的三方内容：上次同步基线修订、本地当前修订、飞书远端修改。
    pub async fn get_sync_conflict(
        &self,
        actor: &ActorContext,
        project_id: &str,
        operation_key: &str,
    ) -> Result<SyncConflictDetailDto, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::RequirementsRead)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let op_key_owned = operation_key.to_string();
        let actor_user_id = actor.as_user().map(|u| u.user_id.clone());

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let op_row: Option<(String, Value)> = sqlx::query_as(
                    "SELECT state, reference
                     FROM project_sync_operations
                     WHERE tenant_id = $1 AND project_id = $2
                       AND connector_id = $3 AND direction = 'outbound'
                       AND operation_key = $4",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(CONNECTOR_FEISHU_BASE)
                .bind(&op_key_owned)
                .fetch_optional(&mut **tx)
                .await?;
                let Some((state, reference)) = op_row else {
                    return Err(AppError::NotFound);
                };
                if state != "conflict" {
                    return Err(AppError::Conflict(
                        "sync operation is not in conflict state".to_string(),
                    ));
                }
                let case_id = reference
                    .get("test_case_id")
                    .and_then(|v| v.as_str())
                    .ok_or(AppError::NotFound)?
                    .to_string();

                let row: Option<CaseDbRow> = sqlx::query_as(
                    "SELECT id, owner_user_id, visibility_scope, prd_id, acceptance_id, title,
                            module_path, platform, preconditions, steps_spec, review_status,
                            revision, base_record_id, sync_status
                     FROM test_cases
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&case_id)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(row) = row else {
                    return Err(AppError::NotFound);
                };
                if !case_visible(actor_user_id.as_deref(), &row) {
                    return Err(AppError::NotFound);
                }

                let conflict = reference.get("conflict");
                let remote_title = conflict
                    .and_then(|c| c.get("remote_title"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let remote_steps_spec = conflict
                    .and_then(|c| c.get("remote_steps_spec"))
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                let last_synced_revision = conflict
                    .and_then(|c| c.get("last_synced_revision"))
                    .and_then(|v| v.as_i64())
                    .and_then(|v| i32::try_from(v).ok());

                let base = if let Some(rev) = last_synced_revision {
                    let base_row: Option<(String, Value)> = sqlx::query_as(
                        "SELECT title, steps_spec
                         FROM test_case_revisions
                         WHERE tenant_id = $1 AND project_id = $2 AND case_id = $3 AND revision = $4",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&row.id)
                    .bind(rev)
                    .fetch_optional(&mut **tx)
                    .await?;
                    base_row.map(|(title, steps_spec)| ConflictSideDto {
                        title,
                        steps_spec,
                        revision: Some(rev),
                    })
                } else {
                    None
                };

                Ok(SyncConflictDetailDto {
                    operation_key: op_key_owned.clone(),
                    case_id: row.id.clone(),
                    base,
                    local: ConflictSideDto {
                        title: row.title,
                        steps_spec: row.steps_spec,
                        revision: Some(row.revision),
                    },
                    remote: ConflictSideDto {
                        title: remote_title,
                        steps_spec: remote_steps_spec,
                        revision: None,
                    },
                })
            })
        })
        .await
    }

    /// 解决飞书同步冲突：采用本地（强制回写）、采用远端（生成 `feishu_import` 修订）或保存三方合并结果。
    pub async fn resolve_sync_conflict(
        &self,
        actor: &ActorContext,
        project_id: &str,
        operation_key: &str,
        req: ResolveSyncConflictRequest,
    ) -> Result<TestCaseEditResultDto, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::RequirementsEdit)?;

        let resolution = req.resolution.trim().to_ascii_lowercase();
        if resolution != "use_local" && resolution != "use_remote" && resolution != "use_merged" {
            return Err(AppError::BadRequest(
                "resolution must be 'use_local', 'use_remote' or 'use_merged'".to_string(),
            ));
        }
        let merged_title = req
            .merged_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let merged_steps_spec = req.merged_steps_spec;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id.clone();
        let pid = authz.project_id.clone();
        let now = self.clock.now();
        let op_key_owned = operation_key.to_string();
        let actor_id = actor.actor_id().to_string();
        let actor_type = actor.actor_kind().to_string();
        let actor_user_id = actor.as_user().map(|u| u.user_id.clone());
        let default_target = self.default_base_target.clone();

        enum ResolveOutcome {
            Applied {
                case_id: String,
                operation_key: String,
                base_record_id: Option<String>,
            },
            PendingLocal {
                case_id: String,
                pending: PendingSync,
            },
        }

        let outcome = run_in_tenant_tx(&self.pool, &scope, {
            let tid = tid.clone();
            let pid = pid.clone();
            let op_key_owned = op_key_owned.clone();
            let actor_id = actor_id.clone();
            let actor_type = actor_type.clone();
            let actor_user_id = actor_user_id.clone();
            let resolution = resolution.clone();
            let default_target = default_target.clone();
            let merged_title = merged_title.clone();
            let merged_steps_spec = merged_steps_spec.clone();
            move |tx| {
                Box::pin(async move {
                    let op_row: Option<(String, Value)> = sqlx::query_as(
                        "SELECT state, reference
                         FROM project_sync_operations
                         WHERE tenant_id = $1 AND project_id = $2
                           AND connector_id = $3 AND direction = 'outbound'
                           AND operation_key = $4
                         FOR UPDATE",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(CONNECTOR_FEISHU_BASE)
                    .bind(&op_key_owned)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let Some((state, reference)) = op_row else {
                        return Err(AppError::NotFound);
                    };
                    if state != "conflict" {
                        return Err(AppError::Conflict(
                            "sync operation is not in conflict state".to_string(),
                        ));
                    }
                    let case_id = reference
                        .get("test_case_id")
                        .and_then(|v| v.as_str())
                        .ok_or(AppError::NotFound)?
                        .to_string();

                    let row: Option<CaseDbRow> = sqlx::query_as(
                        "SELECT id, owner_user_id, visibility_scope, prd_id, acceptance_id, title,
                                module_path, platform, preconditions, steps_spec, review_status,
                                revision, base_record_id, sync_status
                         FROM test_cases
                         WHERE tenant_id = $1 AND project_id = $2 AND id = $3
                         FOR UPDATE",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(&case_id)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let Some(row) = row else {
                        return Err(AppError::NotFound);
                    };
                    if !case_visible(actor_user_id.as_deref(), &row) {
                        return Err(AppError::NotFound);
                    }

                    if resolution == "use_remote" {
                        let conflict = reference
                            .get("conflict")
                            .ok_or_else(|| {
                                AppError::BadRequest(
                                    "conflict payload is missing from sync operation".to_string(),
                                )
                            })?;
                        let remote_title = conflict
                            .get("remote_title")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                AppError::BadRequest(
                                    "remote_title is missing from conflict payload".to_string(),
                                )
                            })?
                            .to_string();
                        validate_title(&remote_title)?;
                        let remote_steps_spec = conflict
                            .get("remote_steps_spec")
                            .cloned()
                            .ok_or_else(|| {
                                AppError::BadRequest(
                                    "remote_steps_spec is missing from conflict payload"
                                        .to_string(),
                                )
                            })?;
                        validate_steps_spec(&remote_steps_spec)?;

                        let new_revision = row.revision + 1;
                        let updated = sqlx::query(
                            "UPDATE test_cases
                             SET title = $4, steps_spec = $5, revision = $6, updated_at = $7
                             WHERE tenant_id = $1 AND project_id = $2 AND id = $3 AND revision = $8",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&row.id)
                        .bind(&remote_title)
                        .bind(&remote_steps_spec)
                        .bind(new_revision)
                        .bind(now)
                        .bind(row.revision)
                        .execute(&mut **tx)
                        .await?;
                        if updated.rows_affected() == 0 {
                            return Err(AppError::Conflict(
                                "test case revision changed concurrently".to_string(),
                            ));
                        }

                        insert_case_revision_tx(
                            tx,
                            NewCaseRevision {
                                tenant_id: &tid,
                                project_id: &pid,
                                case_id: &row.id,
                                revision: new_revision,
                                title: &remote_title,
                                acceptance_id: row.acceptance_id.as_deref(),
                                module_path: row.module_path.as_deref(),
                                platform: &row.platform,
                                preconditions: row.preconditions.as_deref(),
                                steps_spec: &remote_steps_spec,
                                source: "feishu_import",
                                change_reason: Some("conflict resolved: use_remote"),
                                created_by: actor_user_id.as_deref(),
                                agent_run_id: None,
                                created_at: now,
                            },
                        )
                        .await?;

                        sqlx::query(
                            "UPDATE feishu_bindings
                             SET last_synced_revision = $4, synced_at = $5
                             WHERE tenant_id = $1 AND project_id = $2
                               AND local_entity_type = 'test_case' AND local_entity_id = $3
                               AND feishu_carrier_type = 'bitable_record'",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&row.id)
                        .bind(new_revision.to_string())
                        .bind(now)
                        .execute(&mut **tx)
                        .await?;

                        sqlx::query(
                            "UPDATE project_sync_operations
                             SET state = 'succeeded',
                                 attempts = attempts + 1,
                                 reference = (reference - 'conflict')
                                     || $5,
                                 updated_at = $6
                             WHERE tenant_id = $1 AND project_id = $2
                               AND connector_id = $3 AND direction = 'outbound'
                               AND operation_key = $4",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(CONNECTOR_FEISHU_BASE)
                        .bind(&op_key_owned)
                        .bind(json!({
                            "resolution": "use_remote",
                            "resolved_revision": new_revision,
                        }))
                        .bind(now)
                        .execute(&mut **tx)
                        .await?;

                        append_audit_log(
                            tx,
                            NewAuditEntry {
                                tenant_id: &tid,
                                project_id: Some(&pid),
                                actor_id: &actor_id,
                                actor_type: &actor_type,
                                action: "requirements.case.conflict.resolve",
                                target_type: "test_case",
                                target_id: &row.id,
                                detail: json!({
                                    "resolution": "use_remote",
                                    "operation_key": op_key_owned,
                                    "revision_before": row.revision,
                                    "revision_after": new_revision,
                                }),
                                client_ip: None,
                            },
                        )
                        .await?;

                        Ok(ResolveOutcome::Applied {
                            case_id: row.id.clone(),
                            operation_key: op_key_owned.clone(),
                            base_record_id: row.base_record_id.clone(),
                        })
                    } else if resolution == "use_merged" {
                        let merged_title = merged_title.clone().ok_or_else(|| {
                            AppError::BadRequest(
                                "merged_title is required for use_merged resolution".to_string(),
                            )
                        })?;
                        validate_title(&merged_title)?;
                        let merged_steps_spec = merged_steps_spec.clone().ok_or_else(|| {
                            AppError::BadRequest(
                                "merged_steps_spec is required for use_merged resolution"
                                    .to_string(),
                            )
                        })?;
                        validate_steps_spec(&merged_steps_spec)?;

                        let new_revision = row.revision + 1;
                        let updated = sqlx::query(
                            "UPDATE test_cases
                             SET title = $4, steps_spec = $5, revision = $6, updated_at = $7
                             WHERE tenant_id = $1 AND project_id = $2 AND id = $3 AND revision = $8",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&row.id)
                        .bind(&merged_title)
                        .bind(&merged_steps_spec)
                        .bind(new_revision)
                        .bind(now)
                        .bind(row.revision)
                        .execute(&mut **tx)
                        .await?;
                        if updated.rows_affected() == 0 {
                            return Err(AppError::Conflict(
                                "test case revision changed concurrently".to_string(),
                            ));
                        }

                        insert_case_revision_tx(
                            tx,
                            NewCaseRevision {
                                tenant_id: &tid,
                                project_id: &pid,
                                case_id: &row.id,
                                revision: new_revision,
                                title: &merged_title,
                                acceptance_id: row.acceptance_id.as_deref(),
                                module_path: row.module_path.as_deref(),
                                platform: &row.platform,
                                preconditions: row.preconditions.as_deref(),
                                steps_spec: &merged_steps_spec,
                                source: "human_edit",
                                change_reason: Some("conflict resolved: use_merged"),
                                created_by: actor_user_id.as_deref(),
                                agent_run_id: None,
                                created_at: now,
                            },
                        )
                        .await?;

                        sqlx::query(
                            "UPDATE project_sync_operations
                             SET state = 'succeeded',
                                 attempts = attempts + 1,
                                 reference = (reference - 'conflict') || $5,
                                 updated_at = $6
                             WHERE tenant_id = $1 AND project_id = $2
                               AND connector_id = $3 AND direction = 'outbound'
                               AND operation_key = $4",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(CONNECTOR_FEISHU_BASE)
                        .bind(&op_key_owned)
                        .bind(json!({
                            "resolution": "use_merged",
                            "resolved_revision": new_revision,
                        }))
                        .bind(now)
                        .execute(&mut **tx)
                        .await?;

                        let pending = enqueue_case_sync_tx(
                            tx,
                            &tid,
                            &pid,
                            &row.id,
                            new_revision,
                            row.base_record_id.as_deref(),
                            BaseRecordFields {
                                case_id: row.id.clone(),
                                acceptance_id: row.acceptance_id.clone().unwrap_or_default(),
                                title: merged_title.clone(),
                                revision: new_revision,
                                steps_spec: merged_steps_spec.clone(),
                            },
                            default_target.as_ref(),
                            "conflict_merge",
                            now,
                        )
                        .await?
                        .ok_or_else(|| {
                            AppError::Conflict(
                                "missing Feishu Base target for this test case".to_string(),
                            )
                        })?;

                        append_audit_log(
                            tx,
                            NewAuditEntry {
                                tenant_id: &tid,
                                project_id: Some(&pid),
                                actor_id: &actor_id,
                                actor_type: &actor_type,
                                action: "requirements.case.conflict.resolve",
                                target_type: "test_case",
                                target_id: &row.id,
                                detail: json!({
                                    "resolution": "use_merged",
                                    "operation_key": op_key_owned,
                                    "revision_before": row.revision,
                                    "revision_after": new_revision,
                                }),
                                client_ip: None,
                            },
                        )
                        .await?;

                        Ok(ResolveOutcome::PendingLocal {
                            case_id: row.id.clone(),
                            pending,
                        })
                    } else {
                        let reference_app = reference
                            .get("base_app_token")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let reference_table = reference
                            .get("base_table_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let reference_record = reference
                            .get("existing_record_id")
                            .and_then(|v| v.as_str())
                            .map(str::to_string);
                        let binding = load_binding_tx(tx, &tid, &pid, &row.id).await?;

                        let (app_token, table_id, existing_record_id) =
                            if !reference_app.trim().is_empty()
                                && !reference_table.trim().is_empty()
                            {
                                (
                                    reference_app,
                                    reference_table,
                                    reference_record.or_else(|| row.base_record_id.clone()),
                                )
                            } else if let Some((app, table, record)) = binding {
                                (app, table, record.or_else(|| row.base_record_id.clone()))
                            } else if let (Some((app, table)), true) =
                                (&default_target, row.base_record_id.is_some())
                            {
                                (app.clone(), table.clone(), row.base_record_id.clone())
                            } else {
                                (String::new(), String::new(), None)
                            };
                        if app_token.trim().is_empty() || table_id.trim().is_empty() {
                            return Err(AppError::Conflict(
                                "missing Feishu Base target for this test case".to_string(),
                            ));
                        }

                        sqlx::query(
                            "UPDATE project_sync_operations
                             SET state = 'pending',
                                 reference = (reference - 'conflict') || $5,
                                 updated_at = $6
                             WHERE tenant_id = $1 AND project_id = $2
                               AND connector_id = $3 AND direction = 'outbound'
                               AND operation_key = $4",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(CONNECTOR_FEISHU_BASE)
                        .bind(&op_key_owned)
                        .bind(json!({ "resolution": "use_local" }))
                        .bind(now)
                        .execute(&mut **tx)
                        .await?;

                        append_audit_log(
                            tx,
                            NewAuditEntry {
                                tenant_id: &tid,
                                project_id: Some(&pid),
                                actor_id: &actor_id,
                                actor_type: &actor_type,
                                action: "requirements.case.conflict.resolve",
                                target_type: "test_case",
                                target_id: &row.id,
                                detail: json!({
                                    "resolution": "use_local",
                                    "operation_key": op_key_owned,
                                    "revision": row.revision,
                                }),
                                client_ip: None,
                            },
                        )
                        .await?;

                        Ok(ResolveOutcome::PendingLocal {
                            case_id: row.id.clone(),
                            pending: PendingSync {
                                op_key: op_key_owned.clone(),
                                app_token,
                                table_id,
                                existing_record_id,
                                fields: BaseRecordFields {
                                    case_id: row.id.clone(),
                                    acceptance_id: row.acceptance_id.clone().unwrap_or_default(),
                                    title: row.title.clone(),
                                    revision: row.revision,
                                    steps_spec: row.steps_spec.clone(),
                                },
                            },
                        })
                    }
                })
            }
        })
        .await?;

        match outcome {
            ResolveOutcome::Applied {
                case_id,
                operation_key,
                base_record_id,
            } => {
                let case = self
                    .load_case_summary(&authz.tenant_id, &authz.project_id, &case_id)
                    .await?;
                Ok(TestCaseEditResultDto {
                    case,
                    sync: Some(BaseSyncItemStatusDto {
                        test_case_id: case_id,
                        operation_key,
                        state: "succeeded".to_string(),
                        base_record_id,
                    }),
                })
            }
            ResolveOutcome::PendingLocal { case_id, pending } => {
                let write_res = self
                    .base
                    .upsert_record(
                        &pending.app_token,
                        &pending.table_id,
                        &pending.op_key,
                        pending.existing_record_id.as_deref(),
                        &pending.fields,
                    )
                    .await;
                let sync = self
                    .persist_base_write_outcome(
                        &authz.tenant_id,
                        &authz.project_id,
                        &case_id,
                        &pending.op_key,
                        &pending.app_token,
                        &pending.table_id,
                        pending.fields.revision,
                        write_res,
                    )
                    .await?;
                let case = self
                    .load_case_summary(&authz.tenant_id, &authz.project_id, &case_id)
                    .await?;
                Ok(TestCaseEditResultDto {
                    case,
                    sync: Some(sync),
                })
            }
        }
    }

    pub(super) async fn load_case_summary(
        &self,
        tenant_id: &str,
        project_id: &str,
        case_id: &str,
    ) -> Result<DraftCaseSummaryDto, AppError> {
        let scope = TenantScope::with_project(tenant_id.to_string(), project_id.to_string());
        let tid = tenant_id.to_string();
        let pid = project_id.to_string();
        let cid = case_id.to_string();
        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                load_case_summary_tx(tx, &tid, &pid, &cid)
                    .await?
                    .ok_or(AppError::NotFound)
            })
        })
        .await
    }
}

async fn load_case_summary_tx(
    tx: &mut Transaction<'static, Postgres>,
    tenant_id: &str,
    project_id: &str,
    case_id: &str,
) -> Result<Option<DraftCaseSummaryDto>, AppError> {
    #[derive(sqlx::FromRow)]
    struct Row {
        id: String,
        acceptance_id: Option<String>,
        title: String,
        module_path: Option<String>,
        platform: String,
        preconditions: Option<String>,
        steps_spec: Value,
        review_status: String,
        revision: i32,
        base_record_id: Option<String>,
        base_app_token: Option<String>,
        base_table_id: Option<String>,
        feishu_url: Option<String>,
        sync_status: String,
        last_synced_revision: Option<String>,
        latest_sync_state: Option<String>,
    }

    let row: Option<Row> = sqlx::query_as(
        "SELECT tc.id, tc.acceptance_id, tc.title, tc.module_path, tc.platform, tc.preconditions,
                tc.steps_spec, tc.review_status, tc.revision, tc.base_record_id, tc.sync_status,
                fb.feishu_app_or_doc_token AS base_app_token,
                fb.feishu_table_id AS base_table_id,
                fb.feishu_url,
                fb.last_synced_revision,
                (SELECT o.state
                   FROM project_sync_operations o
                  WHERE o.tenant_id = tc.tenant_id
                    AND o.project_id = tc.project_id
                    AND o.connector_id = 'feishu_base_primary'
                    AND o.direction = 'outbound'
                    AND LEFT(o.operation_key, length('base_sync:' || tc.id || ':')) = ('base_sync:' || tc.id || ':')
                  ORDER BY o.updated_at DESC, o.operation_key DESC
                  LIMIT 1) AS latest_sync_state
         FROM test_cases tc
         LEFT JOIN feishu_bindings fb
           ON fb.tenant_id = tc.tenant_id
          AND fb.local_entity_type = 'test_case'
          AND fb.local_entity_id = tc.id
          AND fb.feishu_carrier_type = 'bitable_record'
         WHERE tc.tenant_id = $1 AND tc.project_id = $2 AND tc.id = $3",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(case_id)
    .fetch_optional(&mut **tx)
    .await?;

    Ok(row.map(|r| {
        let feishu_record_url = resolve_feishu_base_url(
            r.feishu_url.as_deref(),
            r.base_app_token.as_deref(),
            r.base_table_id.as_deref(),
            r.base_record_id.as_deref(),
        );
        let archived = r.review_status == "archived" || r.sync_status == "archived";
        let last_synced_revision = r
            .last_synced_revision
            .as_deref()
            .and_then(|s| s.parse::<i32>().ok());
        let has_unsynced_changes = !archived
            && r.base_record_id.is_some()
            && last_synced_revision.is_some_and(|lr| lr != r.revision);
        let sync_state = if archived {
            Some("archived".to_string())
        } else if r.latest_sync_state.as_deref() == Some("conflict") {
            Some("conflict".to_string())
        } else if has_unsynced_changes {
            Some(
                r.latest_sync_state
                    .clone()
                    .unwrap_or_else(|| "pending".to_string()),
            )
        } else {
            r.latest_sync_state
        };
        DraftCaseSummaryDto {
            test_case_id: r.id,
            acceptance_id: r.acceptance_id,
            title: r.title,
            module_path: r.module_path,
            platform: r.platform,
            preconditions: r.preconditions,
            steps_spec: r.steps_spec,
            review_status: r.review_status,
            revision: r.revision,
            base_record_id: r.base_record_id,
            base_app_token: r.base_app_token,
            base_table_id: r.base_table_id,
            feishu_record_url,
            sync_state,
            last_synced_revision,
            has_unsynced_changes,
            archived,
        }
    }))
}
