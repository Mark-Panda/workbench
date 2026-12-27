use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use shared_protocol::{CodingCliCandidate, TunnelControlEvent};
use sqlx::PgPool;

use crate::error::AppError;
use crate::infra::db::{run_in_tenant_tx, TenantScope};
use crate::infra::events::EventBus;
use crate::modules::audit::{append_audit_log, NewAuditEntry};
use crate::modules::authz::service::AuthzService;
use crate::modules::identity::domain::{generate_random_token, sha256_hex, ActorContext};

#[derive(Debug, Clone, Deserialize)]
pub struct IssueEdgeTokenRequest {
    pub hostname: String,
    pub os_type: String,
    #[serde(default = "default_agent_mode")]
    pub agent_mode: String,
    #[serde(default = "default_visibility")]
    pub visibility_scope: String,
    #[serde(default)]
    pub project_id: Option<String>,
}

fn default_agent_mode() -> String {
    "desktop_gui".to_string()
}

fn default_visibility() -> String {
    "owner_only".to_string()
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct EdgeAgentSummaryDto {
    pub id: String,
    pub project_id: Option<String>,
    pub owner_user_id: Option<String>,
    pub visibility_scope: String,
    pub agent_mode: String,
    pub hostname: String,
    pub os_type: String,
    pub app_version: String,
    pub status: String,
    pub last_seen_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub coding_cli_inventory: sqlx::types::Json<Vec<CodingCliCandidate>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IssueEdgeTokenDto {
    pub agent_id: String,
    pub token: String,
    pub deep_link: String,
    pub visibility_scope: String,
}

#[derive(Clone)]
pub struct EdgeAgentService {
    pool: PgPool,
    authz: AuthzService,
    events: EventBus,
}

impl EdgeAgentService {
    pub fn new(pool: PgPool, authz: AuthzService, events: EventBus) -> Self {
        Self {
            pool,
            authz,
            events,
        }
    }

    pub async fn list_agents(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
    ) -> Result<Vec<EdgeAgentSummaryDto>, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let membership = self.authz.authorize_tenant(actor, tenant_id).await?;
        let is_tenant_admin = matches!(membership.tenant_role.as_str(), "owner" | "admin");
        let scope = TenantScope::tenant_only(membership.tenant_id.clone());
        let tid = membership.tenant_id;
        let uid = user.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let rows: Vec<EdgeAgentSummaryDto> = if is_tenant_admin {
                    sqlx::query_as(
                        "SELECT id, project_id, owner_user_id, visibility_scope, agent_mode,
                                hostname, os_type, app_version, status, last_seen_at, created_at,
                                CASE WHEN owner_user_id = $2 AND status <> 'revoked'
                                     AND EXISTS (SELECT 1 FROM tenant_members WHERE tenant_id = $1 AND user_id = $2)
                                     AND (project_id IS NULL OR public.auth_resolve_user_project_tenant($2, project_id) = $1)
                                     THEN coding_cli_inventory ELSE '[]'::jsonb END AS coding_cli_inventory
                         FROM edge_agents
                         WHERE tenant_id = $1
                           AND (owner_user_id = $2 OR visibility_scope = 'tenant')
                         ORDER BY created_at DESC
                         LIMIT 100",
                    )
                    .bind(&tid)
                    .bind(&uid)
                    .fetch_all(&mut **tx)
                    .await?
                } else {
                    sqlx::query_as(
                        "SELECT id, project_id, owner_user_id, visibility_scope, agent_mode,
                                hostname, os_type, app_version, status, last_seen_at, created_at,
                                CASE WHEN status <> 'revoked'
                                     AND EXISTS (SELECT 1 FROM tenant_members WHERE tenant_id = $1 AND user_id = $2)
                                     AND (project_id IS NULL OR public.auth_resolve_user_project_tenant($2, project_id) = $1)
                                     THEN coding_cli_inventory ELSE '[]'::jsonb END AS coding_cli_inventory
                         FROM edge_agents
                         WHERE tenant_id = $1 AND owner_user_id = $2
                         ORDER BY created_at DESC
                         LIMIT 100",
                    )
                    .bind(&tid)
                    .bind(&uid)
                    .fetch_all(&mut **tx)
                    .await?
                };
                Ok(rows)
            })
        })
        .await
    }

    pub async fn issue_token(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        req: IssueEdgeTokenRequest,
    ) -> Result<IssueEdgeTokenDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let membership = self.authz.authorize_tenant(actor, tenant_id).await?;
        let hostname = req.hostname.trim().to_string();
        let os_type = req.os_type.trim().to_string();
        if hostname.is_empty() || os_type.is_empty() {
            return Err(AppError::BadRequest(
                "hostname and os_type are required".to_string(),
            ));
        }

        let vis = req.visibility_scope.trim().to_string();
        if !matches!(vis.as_str(), "owner_only" | "project" | "tenant") {
            return Err(AppError::BadRequest(
                "visibility_scope must be owner_only, project, or tenant".to_string(),
            ));
        }
        if vis == "tenant" && !matches!(membership.tenant_role.as_str(), "owner" | "admin") {
            return Err(AppError::Forbidden(
                "tenant-scoped edge token requires tenant admin or owner".to_string(),
            ));
        }
        if let Some(ref pid) = req.project_id {
            let _ = self.authz.authorize_project(actor, pid).await?;
        }

        let agent_mode = match req.agent_mode.as_str() {
            "desktop_gui" | "rack_daemon" => req.agent_mode.clone(),
            _ => {
                return Err(AppError::BadRequest(
                    "agent_mode must be desktop_gui or rack_daemon".to_string(),
                ));
            }
        };

        let raw_token = format!("eak_{}", generate_random_token(24));
        let token_hash = sha256_hex(&raw_token);
        let agent_id = format!("edge_{}", ulid::Ulid::generate());

        let scope = TenantScope::tenant_only(membership.tenant_id.clone());
        let tid = membership.tenant_id;
        let uid = user.user_id.clone();
        let pid_opt = req.project_id.clone();
        let vis_db = vis.clone();
        let aid_db = agent_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "INSERT INTO edge_agents
                        (id, tenant_id, project_id, owner_user_id, visibility_scope, agent_mode,
                         hostname, os_type, app_version, token_hash, status, last_seen_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, '0.1.0', $9, 'paired', NOW())",
                )
                .bind(&aid_db)
                .bind(&tid)
                .bind(&pid_opt)
                .bind(&uid)
                .bind(&vis_db)
                .bind(&agent_mode)
                .bind(&hostname)
                .bind(&os_type)
                .bind(&token_hash)
                .execute(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: pid_opt.as_deref(),
                        actor_id: &uid,
                        actor_type: "user",
                        action: "edge.agent.token_issued",
                        target_type: "edge_agent",
                        target_id: &aid_db,
                        detail: json!({
                            "agent_mode": agent_mode,
                            "visibility_scope": vis_db,
                            "os_type": os_type
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(())
            })
        })
        .await?;

        Ok(IssueEdgeTokenDto {
            deep_link: format!("aiworkbench://pair?agent_id={agent_id}"),
            agent_id,
            token: raw_token,
            visibility_scope: vis,
        })
    }

    pub async fn replace_coding_cli_inventory(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        edge_token: &str,
        candidates: Vec<CodingCliCandidate>,
    ) -> Result<(), AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".into()))?;
        let tenant = self
            .authz
            .authorize_tenant(actor, tenant_id)
            .await?
            .tenant_id;
        let uid = user.user_id.clone();
        let kinds: std::collections::HashSet<_> =
            candidates.iter().map(|candidate| candidate.kind).collect();
        if kinds.len() != candidates.len() || candidates.len() > 4 {
            return Err(AppError::BadRequest(
                "CLI 注册列表包含重复项或超出数量".into(),
            ));
        }
        let hash = sha256_hex(edge_token);
        let scope = TenantScope::tenant_only(tenant.clone());
        run_in_tenant_tx(&self.pool, &scope, move |tx| Box::pin(async move {
            let id: Option<String> = sqlx::query_scalar(
                "UPDATE edge_agents SET coding_cli_inventory = $4
                 WHERE tenant_id = $1 AND owner_user_id = $2 AND token_hash = $3
                   AND agent_mode = 'desktop_gui' AND status <> 'revoked'
                   AND EXISTS (SELECT 1 FROM tenant_members WHERE tenant_id = $1 AND user_id = $2)
                   AND (project_id IS NULL OR public.auth_resolve_user_project_tenant($2, project_id) = $1)
                 RETURNING id",
            )
            .bind(&tenant).bind(&uid).bind(&hash).bind(sqlx::types::Json(&candidates))
            .fetch_optional(&mut **tx).await?;
            let id = id.ok_or(AppError::NotFound)?;
            append_audit_log(tx, NewAuditEntry {
                tenant_id: &tenant, project_id: None, actor_id: &uid, actor_type: "user",
                action: "edge.coding_cli_inventory.replaced", target_type: "edge_agent",
                target_id: &id, detail: json!({"registered_count": candidates.len()}), client_ip: None,
            }).await?;
            Ok(())
        })).await
    }

    pub async fn revoke_agent(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        agent_id: &str,
    ) -> Result<(), AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let membership = self.authz.authorize_tenant(actor, tenant_id).await?;
        let is_tenant_admin = matches!(membership.tenant_role.as_str(), "owner" | "admin");
        let scope = TenantScope::tenant_only(membership.tenant_id.clone());
        let tid = membership.tenant_id;
        let tid_event = tid.clone();
        let uid = user.user_id.clone();
        let aid = agent_id.to_string();
        let aid_event = aid.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let owner_row: Option<(Option<String>, String)> = sqlx::query_as(
                    "SELECT owner_user_id, visibility_scope
                     FROM edge_agents
                     WHERE tenant_id = $1 AND id = $2
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&aid)
                .fetch_optional(&mut **tx)
                .await?;

                let Some((owner_id, vis)) = owner_row else {
                    return Err(AppError::NotFound);
                };

                let is_owner = owner_id.as_deref() == Some(uid.as_str());
                let allowed = is_owner || (is_tenant_admin && vis == "tenant");
                if !allowed {
                    return Err(AppError::NotFound);
                }

                // 03 专册 §3.3：逻辑吊销令牌并保留节点与设备历史引用，不物理删除
                let revoked_hash = sha256_hex(&format!("revoked:{aid}:{}", ulid::Ulid::generate()));
                sqlx::query(
                    "UPDATE edge_agents
                     SET status = 'revoked', token_hash = $3
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&aid)
                .bind(&revoked_hash)
                .execute(&mut **tx)
                .await?;

                sqlx::query(
                    "UPDATE devices
                     SET status = 'offline'
                     WHERE tenant_id = $1 AND edge_agent_id = $2
                       AND registry_state <> 'deregistered'",
                )
                .bind(&tid)
                .bind(&aid)
                .execute(&mut **tx)
                .await?;

                sqlx::query(
                    "UPDATE edge_device_observations
                     SET present = FALSE
                     WHERE tenant_id = $1 AND edge_agent_id = $2",
                )
                .bind(&tid)
                .bind(&aid)
                .execute(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: None,
                        actor_id: &uid,
                        actor_type: "user",
                        action: "edge.agent.revoked",
                        target_type: "edge_agent",
                        target_id: &aid,
                        detail: json!({ "visibility_scope": vis }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(())
            })
        })
        .await?;

        self.events
            .clear_edge_agent_online(&tid_event, &aid_event)
            .await;
        self.events
            .publish_tunnel_control(TunnelControlEvent {
                tenant_id: tid_event,
                kind: "agent_revoked".to_string(),
                agent_id: Some(aid_event),
                device_id: None,
                lease_id: None,
                binding_generation: None,
                lease_epoch: None,
                reason: "edge agent token revoked".to_string(),
                privacy_policy: None,
                platform: None,
                edge_ref: None,
            })
            .await;

        Ok(())
    }
}
