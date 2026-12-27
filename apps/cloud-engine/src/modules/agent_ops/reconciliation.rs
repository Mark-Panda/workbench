use sqlx::PgPool;

use crate::error::AppError;
use crate::infra::db::{run_in_tenant_tx, TenantScope};

/// Fence expired executions before marking outstanding actions unknown.
/// A lost worker never hands these runs to another executor for automatic replay.
pub async fn mark_expired_agent_runs(
    pool: &PgPool,
    tenant_id: &str,
    project_id: &str,
) -> Result<(u64, u64), AppError> {
    let scope = TenantScope::with_project(tenant_id, project_id);
    let (tenant, project) = (tenant_id.to_owned(), project_id.to_owned());
    run_in_tenant_tx(pool, &scope, move |tx| Box::pin(async move {
        let agent_ids: Vec<String> = sqlx::query_scalar(
            "UPDATE agent_runs SET status='needs_reconciliation',
                    error_message='Agent 执行期限已到，需核对已发出的动作；未自动重试',
                    updated_at=clock_timestamp(), execution_deadline_at=NULL
             WHERE tenant_id=$1 AND project_id=$2 AND status='running'
               AND execution_deadline_at <= clock_timestamp()
             RETURNING id",
        ).bind(&tenant).bind(&project).fetch_all(&mut **tx).await?;
        if !agent_ids.is_empty() {
            sqlx::query(
                "UPDATE agent_tool_approvals SET execution_outcome='outcome_unknown', updated_at=clock_timestamp()
                 WHERE tenant_id=$1 AND project_id=$2 AND agent_run_id=ANY($3)
                   AND execution_outcome='dispatching'",
            ).bind(&tenant).bind(&project).bind(&agent_ids).execute(&mut **tx).await?;
            sqlx::query(
                "UPDATE agent_trace_spans SET status='needs_reconciliation', ended_at=clock_timestamp()
                 WHERE tenant_id=$1 AND agent_run_id=ANY($2) AND parent_span_id IS NULL AND status='running'",
            ).bind(&tenant).bind(&agent_ids).execute(&mut **tx).await?;
        }
        let device_ids: Vec<String> = sqlx::query_scalar(
            "UPDATE device_agent_runs SET status='needs_reconciliation',
                    verdict='设备 Agent 执行期限已到，需核对已发出的动作；未自动重试',
                    updated_at=clock_timestamp(), finished_at=clock_timestamp(), execution_deadline_at=NULL
             WHERE tenant_id=$1 AND project_id=$2 AND status='running'
               AND execution_deadline_at <= clock_timestamp()
             RETURNING id",
        ).bind(&tenant).bind(&project).fetch_all(&mut **tx).await?;
        if !device_ids.is_empty() {
            sqlx::query(
                "UPDATE device_agent_action_journal SET state='outcome_unknown', updated_at=clock_timestamp()
                 WHERE tenant_id=$1 AND project_id=$2 AND run_id=ANY($3) AND state='dispatching'",
            ).bind(tenant).bind(project).bind(&device_ids).execute(&mut **tx).await?;
        }
        Ok((agent_ids.len() as u64, device_ids.len() as u64))
    })).await
}
