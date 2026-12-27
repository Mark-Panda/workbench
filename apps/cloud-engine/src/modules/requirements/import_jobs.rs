use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{Postgres, Transaction};

use crate::error::AppError;
use crate::infra::db::{run_in_tenant_tx, TenantScope};
use crate::modules::authz::domain::{EffectiveProjectAuthz, PermissionKey};
use crate::modules::authz::service::AuthzService;
use crate::modules::identity::domain::{sha256_hex, ActorContext};
use crate::modules::requirements::connectors::FeishuDocumentInput;
use crate::modules::requirements::service::{
    ImportFeishuDocxRequest, RequirementsService, ResolvedSplitAgent,
};

const EXECUTION_LIMIT: Duration = Duration::from_secs(600);

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct ImportJobDto {
    id: String,
    source_ref: String,
    revision: String,
    state: String,
    stage: String,
    error_message: Option<String>,
    prd_document_id: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Clone, sqlx::FromRow)]
pub(super) struct ImportJob {
    id: String,
    tenant_id: String,
    project_id: String,
    owner_user_id: String,
    source_ref: String,
    revision: String,
    agent_id: Option<String>,
    pub(super) agent_fingerprint: String,
}

impl ImportJob {
    fn scope(&self) -> TenantScope {
        TenantScope::with_project(self.tenant_id.clone(), self.project_id.clone())
    }

    async fn authorize_tx(
        &self,
        tx: &mut Transaction<'static, Postgres>,
    ) -> Result<EffectiveProjectAuthz, AppError> {
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM users WHERE id=$1 AND status='active')",
        )
        .bind(&self.owner_user_id)
        .fetch_one(&mut **tx)
        .await?;
        if !active {
            return Err(AppError::NotFound);
        }
        let authz = AuthzService::authorize_user_in_project_tx(
            tx,
            &self.tenant_id,
            &self.project_id,
            &self.owner_user_id,
        )
        .await?;
        authz.require_action(PermissionKey::RequirementsEdit)?;
        Ok(authz)
    }

    async fn advance_tx(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        stage: &str,
        result: Option<&str>,
    ) -> Result<EffectiveProjectAuthz, AppError> {
        let authz = self.authorize_tx(tx).await?;
        let updated = sqlx::query(
            "UPDATE requirement_import_jobs
             SET stage=$2, prd_document_id=$3,
                 state=CASE WHEN $3::text IS NULL THEN 'running' ELSE 'succeeded' END,
                 updated_at=clock_timestamp()
             WHERE id=$1 AND state='running' AND deadline_at > clock_timestamp()",
        )
        .bind(&self.id)
        .bind(stage)
        .bind(result)
        .execute(&mut **tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(AppError::StaleExecutionEpoch);
        }
        Ok(authz)
    }

    pub(super) async fn complete_tx(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        prd_id: &str,
    ) -> Result<(), AppError> {
        self.advance_tx(tx, "done", Some(prd_id)).await?;
        Ok(())
    }
}

pub(super) fn fingerprint_agent(agent: Option<&ResolvedSplitAgent>) -> Result<String, AppError> {
    let serialized = serde_json::to_string(&agent).map_err(anyhow::Error::from)?;
    Ok(sha256_hex(&serialized))
}

impl RequirementsService {
    pub async fn queue_import_job(
        &self,
        actor: &ActorContext,
        project_id: &str,
        req: ImportFeishuDocxRequest,
    ) -> Result<ImportJobDto, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::RequirementsEdit)?;
        let owner = actor.as_user().ok_or(AppError::NotFound)?.user_id.clone();
        let input = FeishuDocumentInput::parse(&req.doc_token)
            .map_err(|detail| AppError::BadRequest(detail.to_owned()))?;
        let key = input.connector_token();
        let source = input.web_url();
        let revision = req.revision.trim().to_owned();
        if revision.is_empty() || revision.len() > 128 {
            return Err(AppError::BadRequest("请输入有效的修订版本号".to_owned()));
        }
        let agent = self
            .resolve_split_agent(
                &authz.tenant_id,
                &authz.project_id,
                &owner,
                req.agent_id.as_deref(),
            )
            .await?;
        let fingerprint = fingerprint_agent(agent.as_ref())?;
        let agent_id = agent.map(|a| a.id);
        let scope = TenantScope::with_project(&authz.tenant_id, &authz.project_id);
        run_in_tenant_tx(&self.pool, &scope, move |tx| Box::pin(async move {
            // Return the same job after a double click or lost HTTP response while it is active.
            Ok(sqlx::query_as(
                "INSERT INTO requirement_import_jobs AS job
                   (id, tenant_id, project_id, owner_user_id, source_ref, source_key, revision, agent_id, agent_fingerprint)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)
                 ON CONFLICT (tenant_id, project_id, owner_user_id, source_key, revision)
                 WHERE state IN ('queued', 'running', 'needs_reconciliation')
                 DO UPDATE SET source_key=job.source_key
                 RETURNING id, source_ref, revision, state, stage, error_message, prd_document_id, created_at, updated_at"
            )
                .bind(format!("imp_{}", ulid::Ulid::generate()))
                .bind(authz.tenant_id).bind(authz.project_id).bind(owner)
                .bind(source).bind(key).bind(revision).bind(agent_id).bind(fingerprint)
                .fetch_one(&mut **tx).await?)
        })).await
    }

    pub async fn list_import_jobs(
        &self,
        actor: &ActorContext,
        project_id: &str,
    ) -> Result<Vec<ImportJobDto>, AppError> {
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::RequirementsRead)?;
        let owner = actor.as_user().ok_or(AppError::NotFound)?.user_id.clone();
        let scope = TenantScope::with_project(&authz.tenant_id, &authz.project_id);
        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                Ok(sqlx::query_as(
                    "SELECT id, source_ref, revision, state, stage, error_message, prd_document_id, created_at, updated_at
                 FROM requirement_import_jobs
                 WHERE tenant_id=$1 AND project_id=$2 AND owner_user_id=$3
                 ORDER BY (state IN ('queued','running')) DESC, created_at DESC, id DESC LIMIT 50"
                )
                    .bind(authz.tenant_id)
                    .bind(authz.project_id)
                    .bind(owner)
                    .fetch_all(&mut **tx)
                    .await?)
            })
        })
        .await
    }

    pub(super) async fn import_job_stage(
        &self,
        job: &ImportJob,
        stage: &'static str,
    ) -> Result<EffectiveProjectAuthz, AppError> {
        let scope = job.scope();
        let job = job.clone();
        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move { job.advance_tx(tx, stage, None).await })
        })
        .await
    }

    /// One claim per worker tick. A killed worker never reclaims an in-flight job.
    pub async fn process_import_job(&self) -> Result<(), AppError> {
        let scopes = sqlx::query_as::<_, (String, String)>(
            "SELECT tenant_id, project_id FROM public.requirement_import_job_scopes()",
        )
        .fetch_all(&self.pool)
        .await?;
        for (tenant_id, project_id) in scopes {
            let scope = TenantScope::with_project(&tenant_id, &project_id);
            let claimed = run_in_tenant_tx(&self.pool, &scope, move |tx| Box::pin(async move {
                sqlx::query(
                    "UPDATE requirement_import_jobs
                     SET state=CASE WHEN stage IN ('publishing','saving') THEN 'needs_reconciliation' ELSE 'failed' END,
                         error_message=CASE
                           WHEN state='queued' THEN '排队超时，请重新提交。'
                           WHEN stage IN ('publishing','saving') THEN '任务中断，飞书思维导图可能已创建。请先核对飞书结果。'
                           ELSE '任务超时或被服务重启中断，请重新提交。' END,
                         updated_at=clock_timestamp()
                     WHERE tenant_id=$1 AND project_id=$2 AND state IN ('queued','running')
                       AND deadline_at <= clock_timestamp()",
                ).bind(&tenant_id).bind(&project_id).execute(&mut **tx).await?;
                Ok(sqlx::query_as::<_, ImportJob>(
                    "UPDATE requirement_import_jobs
                     SET state='running', stage='reading', updated_at=clock_timestamp(),
                         deadline_at=clock_timestamp() + $3 * interval '1 second'
                     WHERE id=(SELECT queued.id FROM requirement_import_jobs queued
                               WHERE queued.tenant_id=$1 AND queued.project_id=$2 AND queued.state='queued'
                                 AND queued.deadline_at > clock_timestamp()
                                 AND NOT EXISTS (
                                     SELECT 1 FROM requirement_import_jobs writer
                                     WHERE writer.tenant_id=queued.tenant_id AND writer.project_id=queued.project_id
                                       AND writer.source_key=queued.source_key AND writer.revision=queued.revision
                                       AND writer.state IN ('running','needs_reconciliation')
                                 )
                               ORDER BY queued.created_at, queued.id LIMIT 1 FOR UPDATE SKIP LOCKED)
                     RETURNING id, tenant_id, project_id, owner_user_id, source_ref, revision, agent_id, agent_fingerprint",
                ).bind(&tenant_id).bind(&project_id).bind(EXECUTION_LIMIT.as_secs() as i32)
                 .fetch_optional(&mut **tx).await?)
            })).await?;
            if let Some(job) = claimed {
                self.execute_import_job(job).await?;
                break;
            }
        }
        Ok(())
    }

    async fn execute_import_job(&self, job: ImportJob) -> Result<(), AppError> {
        let outcome = tokio::time::timeout(EXECUTION_LIMIT, async {
            let authz = self.import_job_stage(&job, "reading").await?;
            self.execute_docx_import(
                authz,
                &job.owner_user_id,
                ImportFeishuDocxRequest {
                    doc_token: job.source_ref.clone(),
                    revision: job.revision.clone(),
                    event_id: None,
                    agent_id: job.agent_id.clone(),
                },
                Some(&job),
            )
            .await
        })
        .await;
        let message = match outcome {
            Ok(Ok(_)) => return Ok(()),
            Ok(Err(AppError::NotFound | AppError::Forbidden(_))) => {
                "无法访问需求、所选智能体或项目。请检查权限后重新提交。"
            }
            Ok(Err(AppError::ModelConfigStale)) => "所选智能体配置已修改，请重新提交。",
            Ok(Err(AppError::ServiceUnavailable(ref detail)))
                if detail.starts_with("PRD 覆盖校验未通过：")
                    || detail == "PRD 覆盖分析或用例批次未返回完整 JSON" =>
            {
                "未通过全文覆盖或用例校验，未保存部分草稿。请检查 PRD 和所选智能体后重新提交。"
            }
            Ok(Err(AppError::ServiceUnavailable(ref detail))) if detail.starts_with("PRD 关联 MCP") => {
                "关联 MCP 查询未完成，未生成草稿。请检查 Agent 的授权只读文档工具和运行追踪。"
            }
            Ok(Err(AppError::ServiceUnavailable(ref detail))) if detail == "PRD 拆分配置已改变" => {
                "拆分期间智能体或绑定资源已修改，请重新提交。"
            }
            Ok(Err(AppError::ServiceUnavailable(ref detail)))
                if detail == "PRD 拆分任务已失去权限或超时" || detail == "需求拆分 Agent 执行超时" =>
            {
                "拆分超时或权限已改变，未保存部分草稿。请检查后重新提交。"
            }
            Ok(Err(AppError::ServiceUnavailable(ref detail))) if detail.contains("99991672") => {
                "飞书拒绝了工作台的应用身份（99991672），请检查飞书开放平台的应用身份权限。"
            }
            Ok(Err(AppError::ServiceUnavailable(ref detail)))
                if detail == "cloud mindmap model output was empty" =>
            {
                "模型未返回最终答案，未生成用例。请重新提交，或调整拆分输入后再试。"
            }
            Ok(Err(AppError::ServiceUnavailable(ref detail)))
                if detail == "cloud mindmap model output reached its token limit" =>
            {
                "模型输出达到长度限制，未生成用例。请分批导入需求后重试。"
            }
            Ok(Err(AppError::ServiceUnavailable(ref detail)))
                if detail == "cloud mindmap input exceeded its supported length" =>
            {
                "需求正文超过单次拆分长度限制，未生成用例。请将需求拆成多份文档后导入。"
            }
            Ok(Err(AppError::ServiceUnavailable(ref detail)))
                if detail.starts_with("cloud mindmap model output") =>
            {
                "Agent 返回的思维导图格式无效，未生成用例。可调整拆分输入或 Agent 后重新提交。"
            }
            Ok(Err(AppError::ServiceUnavailable(_))) => {
                "飞书或模型服务暂不可用，请检查失败阶段后重新提交。"
            }
            Ok(Err(_)) => "导入未完成，请检查失败阶段后重新提交。",
            Err(_) => "导入执行超时，请重新提交。",
        };
        let scope = job.scope();
        run_in_tenant_tx(&self.pool, &scope, move |tx| Box::pin(async move {
            sqlx::query(
                "UPDATE requirement_import_jobs
                 SET state=CASE WHEN stage IN ('publishing','saving') THEN 'needs_reconciliation' ELSE 'failed' END,
                     error_message=CASE WHEN stage IN ('publishing','saving')
                       THEN '未能确认导入完成，飞书思维导图可能已创建。请先核对飞书结果。' ELSE $2 END,
                     updated_at=clock_timestamp()
                 WHERE id=$1 AND state='running'",
            ).bind(job.id).bind(message).execute(&mut **tx).await?;
            Ok(())
        })).await
    }
}
