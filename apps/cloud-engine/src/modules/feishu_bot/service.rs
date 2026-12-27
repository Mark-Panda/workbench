use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;
use tokio::sync::RwLock;
use tracing::{info, warn};

use crate::config::{AppConfig, FeishuLiveConfig};
use crate::error::AppError;
use crate::infra::clock::Clock;
use crate::infra::crypto::SecretCipher;
use crate::infra::db::{run_in_tenant_tx, TenantScope};
use crate::modules::audit::{append_audit_log, NewAuditEntry};
use crate::modules::authz::domain::PermissionKey;
use crate::modules::authz::service::AuthzService;
use crate::modules::feishu_bot::domain::{
    format_bot_etag, format_intervention_etag, parse_bot_command, parse_bot_etag,
    parse_intervention_etag, verify_feishu_callback_authenticity, BotCommand, BotPreferences,
};
use crate::modules::feishu_bot::ws_longconn::{probe_ws_endpoint, FeishuLongConnStatusDto};
use crate::modules::identity::domain::{
    generate_random_token, sha256_hex, verify_password, ActorContext,
};
use crate::modules::memories::domain::redact_memory_secrets;
use crate::modules::requirements::feishu_live::FeishuAuthClient;

const STEP_UP_PURPOSE_FEISHU_BIND: &str = "personal_feishu_bind";

#[derive(Debug, Clone, Deserialize)]
pub struct StepUpRequest {
    pub password: String,
    #[serde(default = "default_step_up_purpose")]
    pub purpose: String,
}

fn default_step_up_purpose() -> String {
    STEP_UP_PURPOSE_FEISHU_BIND.to_string()
}

#[derive(Debug, Clone, Serialize)]
pub struct StepUpResultDto {
    pub verified: bool,
    pub purpose: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RegisterSharedFeishuConnectionRequest {
    pub app_name: String,
    pub feishu_tenant_key: String,
    pub app_id: String,
    pub app_secret: String,
    pub verification_token: String,
    #[serde(default)]
    pub encrypt_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct FeishuConnectionSummaryDto {
    pub id: String,
    pub mode: String,
    pub app_name: String,
    pub feishu_tenant_key: String,
    pub app_id: String,
    pub status: String,
    pub webhook_path: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateBindAttemptRequest {
    pub mode: String,
    /// `mode = "tenant_shared"` 时必填已登记的租户共享连接 ID
    #[serde(default)]
    pub connection_id: Option<String>,
    /// `mode = "dedicated"` 时提交自建应用只写凭据（绝不回显）
    #[serde(default)]
    pub app_name: Option<String>,
    #[serde(default)]
    pub feishu_tenant_key: Option<String>,
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub app_secret: Option<String>,
    #[serde(default)]
    pub verification_token: Option<String>,
    #[serde(default)]
    pub encrypt_key: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BindAttemptCreatedDto {
    pub attempt_id: String,
    pub connection_id: String,
    pub mode: String,
    pub state: String,
    pub challenge: String,
    pub expires_at: DateTime<Utc>,
    pub webhook_path: String,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct BindAttemptStatusDto {
    pub id: String,
    pub connection_id: String,
    pub mode: String,
    pub state: String,
    pub feishu_open_id_masked: Option<String>,
    pub feishu_tenant_key: Option<String>,
    pub expires_at: DateTime<Utc>,
    pub verified_at: Option<DateTime<Utc>>,
    pub confirmed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PersonalBotBindingDto {
    pub binding_id: String,
    pub mode: String,
    pub connection_id: String,
    pub app_name: String,
    pub app_id: String,
    pub feishu_open_id_masked: String,
    pub status: String,
    pub binding_version: i64,
    pub config_version: i64,
    pub etag: String,
    pub preferences: BotPreferences,
    pub activated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct OutboxDeliverySummaryDto {
    pub id: String,
    pub notice_kind: String,
    pub state: String,
    pub attempts: i32,
    pub last_error_code: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PersonalBotOverviewDto {
    pub active_binding: Option<PersonalBotBindingDto>,
    pub latest_attempt: Option<BindAttemptStatusDto>,
    pub shared_connections: Vec<FeishuConnectionSummaryDto>,
    pub recent_deliveries: Vec<OutboxDeliverySummaryDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TestDeliveryDto {
    pub delivery_id: String,
    pub state: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MyRunItemDto {
    pub test_run_id: String,
    pub project_id: String,
    pub name: String,
    pub visibility_scope: String,
    pub status: String,
    pub summary_metrics: Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct InterventionChoice {
    pub choice_id: String,
    pub label: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateInterventionRequest {
    pub occurrence_key: String,
    pub assignee_user_id: Option<String>,
    pub reason_code: String,
    pub prompt_summary: String,
    pub allowed_choices: Vec<InterventionChoice>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunInterventionDto {
    pub id: String,
    pub project_id: String,
    pub test_run_id: String,
    pub occurrence_key: String,
    pub assignee_user_id: Option<String>,
    pub reason_code: String,
    pub prompt_summary: String,
    pub allowed_choices: Value,
    pub state: String,
    pub version: i64,
    pub etag: String,
    pub resolved_choice_id: Option<String>,
    pub resolved_channel: Option<String>,
    pub created_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
    /// 仅用于服务端测试或卡片渲染的短时动作引用（绝不含可执行 SQL/命令参数）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chatops_action_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WebhookDispatchResultDto {
    pub accepted: bool,
    pub deduplicated: bool,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub challenge: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FeishuBotDebugProbeDto {
    pub auth_ok: bool,
    pub bot_name: Option<String>,
    pub bot_open_id: Option<String>,
    pub feishu_tenant_key: Option<String>,
    pub ws_endpoint_ok: bool,
    pub ws_endpoint_detail: String,
    pub long_connection: FeishuLongConnStatusDto,
    pub active_binding_present: bool,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct FeishuApprovalDecisionSummary {
    pub approval_status: String,
    pub run_status: String,
    pub approved_count: usize,
    pub required_approvals: i32,
    pub reply_message: String,
}

#[async_trait]
pub trait AgentApprovalDecisionHandler: Send + Sync {
    #[allow(clippy::too_many_arguments)]
    async fn decide_from_feishu_card(
        &self,
        tenant_id: &str,
        project_id: &str,
        run_id: &str,
        approval_id: &str,
        approver_user_id: &str,
        decision: &str,
        expected_arguments_hash: &str,
        note: &str,
    ) -> Result<FeishuApprovalDecisionSummary, AppError>;
}

#[derive(Clone)]
pub struct PersonalFeishuBotService {
    pool: PgPool,
    config: AppConfig,
    authz: AuthzService,
    clock: Arc<dyn Clock>,
    cipher: SecretCipher,
    long_conn_status: Arc<RwLock<FeishuLongConnStatusDto>>,
    approval_handler: Arc<OnceLock<Arc<dyn AgentApprovalDecisionHandler>>>,
}

impl PersonalFeishuBotService {
    pub fn new(
        pool: PgPool,
        config: AppConfig,
        authz: AuthzService,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let cipher = SecretCipher::from_master_material(&config.jwt_secret);
        Self {
            pool,
            config,
            authz,
            clock,
            cipher,
            long_conn_status: Arc::new(RwLock::new(FeishuLongConnStatusDto::default())),
            approval_handler: Arc::new(OnceLock::new()),
        }
    }

    pub fn set_approval_handler(&self, handler: Arc<dyn AgentApprovalDecisionHandler>) {
        let _ = self.approval_handler.set(handler);
    }

    pub async fn get_long_connection_status(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
    ) -> Result<FeishuLongConnStatusDto, AppError> {
        let _ = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let _ = self.authz.authorize_tenant(actor, tenant_id).await?;
        Ok(self.long_conn_status.read().await.clone())
    }

    pub async fn set_longconn_idle(&self) {
        let mut st = self.long_conn_status.write().await;
        st.connected = false;
    }

    pub async fn set_longconn_disconnected(&self) {
        let mut st = self.long_conn_status.write().await;
        st.connected = false;
    }

    pub async fn set_longconn_error(&self, conn_id: &str, app_id: &str, err: String) {
        let mut st = self.long_conn_status.write().await;
        st.enabled = true;
        st.connected = false;
        st.connection_id = Some(conn_id.to_string());
        st.app_id = Some(app_id.to_string());
        st.last_error = Some(err);
    }

    pub async fn set_longconn_connected(
        &self,
        conn_id: &str,
        app_id: &str,
        bot_name: Option<String>,
        bot_open_id: Option<String>,
        host: &str,
    ) {
        let mut st = self.long_conn_status.write().await;
        st.enabled = true;
        st.connected = true;
        st.connection_id = Some(conn_id.to_string());
        st.app_id = Some(app_id.to_string());
        st.bot_name = bot_name;
        st.bot_open_id = bot_open_id;
        st.endpoint_host = Some(host.to_string());
        st.last_connected_at = Some(self.clock.now());
        st.last_error = None;
    }

    pub async fn record_longconn_event(&self) {
        let mut st = self.long_conn_status.write().await;
        st.events_received = st.events_received.saturating_add(1);
        st.last_event_at = Some(self.clock.now());
    }

    /// 自动探测并登记环境已配置的真实飞书机器人连接（`tenant_shared`，加密落库，绝不向前端暴露密钥）。
    pub async fn bootstrap_env_shared_connection(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
    ) -> Result<FeishuConnectionSummaryDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let membership = self.authz.authorize_tenant(actor, tenant_id).await?;
        let live_cfg = self
            .config
            .resolve_feishu_live()
            .map_err(|e| AppError::ServiceUnavailable(format!("飞书配置无效: {e}")))?
            .ok_or_else(|| {
                AppError::BadRequest(
                    "服务端未配置 FEISHU_APP_ID / FEISHU_APP_SECRET 环境变量".to_string(),
                )
            })?;

        self.ensure_env_shared_connection_for_tenant(
            &membership.tenant_id,
            &user.user_id,
            &live_cfg,
        )
        .await
    }

    async fn ensure_env_shared_connection_for_tenant(
        &self,
        tenant_id: &str,
        actor_user_id: &str,
        live_cfg: &FeishuLiveConfig,
    ) -> Result<FeishuConnectionSummaryDto, AppError> {
        let auth = FeishuAuthClient::new(live_cfg)
            .map_err(|_| AppError::ServiceUnavailable("feishu client init failed".to_string()))?;
        let probe = auth.probe_connection().await;
        let app_name = probe
            .bot_name
            .clone()
            .unwrap_or_else(|| "飞书测试自动化机器人".to_string());

        // 从真实飞书群列表或环境变量推断真实 feishu_tenant_key
        let detected_tenant_key = detect_feishu_tenant_key(&auth)
            .await
            .unwrap_or_else(|| "feishu_live_tenant".to_string());

        let scope = TenantScope::tenant_only(tenant_id.to_string());
        let tid = tenant_id.to_string();
        let app_id = live_cfg.app_id.clone();
        let secret_enc = self.cipher.encrypt(&live_cfg.app_secret)?;
        let vtok_enc = self.cipher.encrypt(&generate_random_token(24))?;
        let uid = actor_user_id.to_string();
        let ft_key = detected_tenant_key.clone();
        let aname = app_name.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let existing: Option<(String, String, String, String, String, String)> =
                    sqlx::query_as(
                        "SELECT id, app_name, feishu_tenant_key, app_id, mode, status
                         FROM personal_feishu_connections
                         WHERE workspace_tenant_id = $1 AND app_id = $2
                         ORDER BY created_at DESC
                         LIMIT 1",
                    )
                    .bind(&tid)
                    .bind(&app_id)
                    .fetch_optional(&mut **tx)
                    .await?;

                if let Some((id, old_name, old_tk, aid, mode, _st)) = existing {
                    let final_tk = if ft_key != "feishu_live_tenant" {
                        ft_key
                    } else {
                        old_tk
                    };
                    let final_name = if !aname.is_empty() { aname } else { old_name };
                    sqlx::query(
                        "UPDATE personal_feishu_connections
                         SET status = 'active', app_name = $3, feishu_tenant_key = $4,
                             app_secret_encrypted = $5
                         WHERE workspace_tenant_id = $1 AND id = $2",
                    )
                    .bind(&tid)
                    .bind(&id)
                    .bind(&final_name)
                    .bind(&final_tk)
                    .bind(&secret_enc)
                    .execute(&mut **tx)
                    .await?;
                    let webhook_path = format!("/api/v1/webhooks/feishu/personal/{id}");
                    return Ok(FeishuConnectionSummaryDto {
                        id,
                        app_name: final_name,
                        feishu_tenant_key: final_tk,
                        app_id: aid,
                        mode,
                        status: "active".to_string(),
                        webhook_path,
                    });
                }

                let conn_id = format!("pfc_{}", ulid::Ulid::generate());
                sqlx::query(
                    "INSERT INTO personal_feishu_connections
                        (id, workspace_tenant_id, feishu_tenant_key, app_id, mode, credential_ref,
                         status, app_name, app_secret_encrypted, verification_token_encrypted, created_by)
                     VALUES ($1, $2, $3, $4, 'tenant_shared', $5, 'active', $6, $7, $8, $9)",
                )
                .bind(&conn_id)
                .bind(&tid)
                .bind(&ft_key)
                .bind(&app_id)
                .bind(format!("vault:feishu:{conn_id}"))
                .bind(&aname)
                .bind(&secret_enc)
                .bind(&vtok_enc)
                .bind(&uid)
                .execute(&mut **tx)
                .await?;

                let webhook_path = format!("/api/v1/webhooks/feishu/personal/{conn_id}");
                Ok(FeishuConnectionSummaryDto {
                    id: conn_id,
                    app_name: aname,
                    feishu_tenant_key: ft_key,
                    app_id,
                    mode: "tenant_shared".to_string(),
                    status: "active".to_string(),
                    webhook_path,
                })
            })
        })
        .await
    }

    /// 实时全链路诊断：检测飞书鉴权、机器人信息、官方长连接入口与当前绑定状态。
    pub async fn debug_probe_bot(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
    ) -> Result<FeishuBotDebugProbeDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let membership = self.authz.authorize_tenant(actor, tenant_id).await?;
        let overview = self.get_my_bot(actor, &membership.tenant_id).await?;
        let long_conn = self.long_conn_status.read().await.clone();

        let live_cfg = match self.config.resolve_feishu_live() {
            Ok(Some(cfg)) => cfg,
            _ => {
                return Ok(FeishuBotDebugProbeDto {
                    auth_ok: false,
                    bot_name: None,
                    bot_open_id: None,
                    feishu_tenant_key: None,
                    ws_endpoint_ok: false,
                    ws_endpoint_detail: "未配置真实飞书应用凭据（当前为离线模式）".to_string(),
                    long_connection: long_conn,
                    active_binding_present: overview.active_binding.is_some(),
                    detail: "请配置 FEISHU_APP_ID / FEISHU_APP_SECRET 后再执行真实飞书调试"
                        .to_string(),
                });
            }
        };

        let auth = FeishuAuthClient::new(&live_cfg)
            .map_err(|_| AppError::ServiceUnavailable("feishu client init failed".to_string()))?;
        let probe = auth.probe_connection().await;
        let tenant_key = if probe.ok {
            detect_feishu_tenant_key(&auth).await
        } else {
            None
        };
        let (ws_ok, ws_detail) = match probe_ws_endpoint(&live_cfg).await {
            Ok((_url, ping)) => (
                true,
                format!("飞书官方长连接入口可用（心跳间隔 {ping}s），本地无需公网 Webhook 即可收发私聊"),
            ),
            Err(err) => (false, err),
        };

        // 若尚未登记租户共享连接且鉴权通过，自动登记便于一键绑定
        if probe.ok && overview.shared_connections.is_empty() {
            let _ = self
                .ensure_env_shared_connection_for_tenant(
                    &membership.tenant_id,
                    &user.user_id,
                    &live_cfg,
                )
                .await;
        }

        let detail = if probe.ok && ws_ok {
            format!(
                "飞书机器人「{}」鉴权与官方 WebSocket 长连接均已验证通过",
                probe.bot_name.as_deref().unwrap_or(&live_cfg.app_id)
            )
        } else {
            probe.detail.clone()
        };

        Ok(FeishuBotDebugProbeDto {
            auth_ok: probe.ok,
            bot_name: probe.bot_name,
            bot_open_id: probe.bot_open_id,
            feishu_tenant_key: tenant_key,
            ws_endpoint_ok: ws_ok,
            ws_endpoint_detail: ws_detail,
            long_connection: self.long_conn_status.read().await.clone(),
            active_binding_present: overview.active_binding.is_some(),
            detail,
        })
    }

    /// 供后台长连接监管协程解析当前应维持的真实飞书长连接目标。
    pub async fn resolve_longconn_target(
        &self,
    ) -> Option<(String, FeishuLiveConfig, Option<String>, Option<String>)> {
        let live_cfg = self.config.resolve_feishu_live().ok().flatten()?;
        let pilot_tenant = std::env::var("WORKBENCH_PILOT_TENANT_ID")
            .unwrap_or_else(|_| "ten_pilot".to_string());
        let conn = self
            .ensure_env_shared_connection_for_tenant(&pilot_tenant, "usr_pilot_maintainer", &live_cfg)
            .await
            .ok()?;
        let auth = FeishuAuthClient::new(&live_cfg).ok()?;
        let probe = auth.probe_connection().await;
        Some((conn.id, live_cfg, probe.bot_name, probe.bot_open_id))
    }

    /// 处理由官方飞书长连接（WebSocket）投递的实时事件，复用完整入库去重、p2p 校验与私聊指令分发，并真实回发飞书私聊消息。
    pub async fn handle_longconn_event(
        &self,
        connection_id: &str,
        live_cfg: &FeishuLiveConfig,
        parsed: &Value,
    ) -> Result<WebhookDispatchResultDto, AppError> {
        let resolved: Option<(String, String, String)> = sqlx::query_as(
            "SELECT workspace_tenant_id, mode, status
             FROM public.feishu_resolve_connection_tenant($1)",
        )
        .bind(connection_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some((tenant_id, conn_mode, conn_status)) = resolved else {
            return Err(AppError::NotFound);
        };
        if conn_status == "revoked" {
            return Err(AppError::ChatopsForbidden(
                "feishu connection has been revoked".to_string(),
            ));
        }

        let scope = TenantScope::tenant_only(tenant_id.clone());
        let event_type = parsed
            .pointer("/header/event_type")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let event_id = parsed
            .pointer("/header/event_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("lcevt_{}", ulid::Ulid::generate()));
        let header_tenant = parsed
            .pointer("/header/tenant_key")
            .and_then(Value::as_str)
            .unwrap_or("feishu_live_tenant")
            .to_string();

        // 入站持久化去重
        let tid_in = tenant_id.clone();
        let cid_in = connection_id.to_string();
        let mode_in = conn_mode.clone();
        let eid_in = event_id.clone();
        let norm_event = json!({ "event_type": event_type, "event_id": event_id, "via": "ws_longconn" });
        let inserted = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let res = sqlx::query(
                    "INSERT INTO personal_bot_inbox
                        (tenant_id, connection_id, connection_mode, event_key, normalized_event, state)
                     VALUES ($1, $2, $3, $4, $5, 'processing')
                     ON CONFLICT (tenant_id, connection_id, event_key) DO NOTHING",
                )
                .bind(&tid_in)
                .bind(&cid_in)
                .bind(&mode_in)
                .bind(&eid_in)
                .bind(&norm_event)
                .execute(&mut **tx)
                .await?;
                Ok(res.rows_affected() > 0)
            })
        })
        .await?;

        if !inserted {
            return Ok(WebhookDispatchResultDto {
                accepted: true,
                deduplicated: true,
                action: "deduplicated".to_string(),
                reply_text: None,
                challenge: None,
            });
        }

        let dispatch = match event_type {
            "im.message.receive_v1" => {
                self.dispatch_private_message(&tenant_id, connection_id, &header_tenant, parsed)
                    .await
            }
            "card.action.trigger" => {
                self.dispatch_card_action(&tenant_id, connection_id, &event_id, parsed)
                    .await
            }
            _ => Ok(WebhookDispatchResultDto {
                accepted: true,
                deduplicated: false,
                action: format!("ignored:{event_type}"),
                reply_text: None,
                challenge: None,
            }),
        };

        // 若为私聊消息或交互卡片回调并产出回复文案，立即通过真实飞书 OpenAPI 回发私聊确认
        if let Ok(ref res) = dispatch {
            if let Some(ref reply) = res.reply_text {
                if let Some(target_open_id) = parsed
                    .pointer("/event/sender/sender_id/open_id")
                    .or_else(|| parsed.pointer("/event/operator/open_id"))
                    .or_else(|| parsed.pointer("/operator/open_id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    match send_feishu_p2p_text(live_cfg, target_open_id, reply).await {
                        Ok(msg_id) => {
                            info!(action = %res.action, msg_id = %msg_id, "sent real feishu private chat reply via long-connection");
                        }
                        Err(err) => {
                            warn!(action = %res.action, error = %err, "failed sending feishu private chat reply");
                        }
                    }
                }
            }
        }

        let final_state = if dispatch.is_ok() { "processed" } else { "failed" };
        let tid_fin = tenant_id.clone();
        let cid_fin = connection_id.to_string();
        let eid_fin = event_id.clone();
        let _ = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "UPDATE personal_bot_inbox
                     SET state = $4, attempts = attempts + 1
                     WHERE tenant_id = $1 AND connection_id = $2 AND event_key = $3",
                )
                .bind(&tid_fin)
                .bind(&cid_fin)
                .bind(&eid_fin)
                .bind(final_state)
                .execute(&mut **tx)
                .await?;
                Ok(())
            })
        })
        .await;

        dispatch
    }

    /// 10 专册 §2：绑定/换绑个人机器人前强制执行近期身份再验证（限定当前会话、租户与用途）。
    pub async fn verify_step_up(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        req: StepUpRequest,
    ) -> Result<StepUpResultDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let membership = self.authz.authorize_tenant(actor, tenant_id).await?;
        if !matches!(
            req.purpose.as_str(),
            "personal_feishu_bind" | "credential_admin"
        ) {
            return Err(AppError::BadRequest(
                "unsupported step-up purpose".to_string(),
            ));
        }

        let pw_hash: Option<(Option<String>, String)> =
            sqlx::query_as("SELECT password_hash, status FROM users WHERE id = $1")
                .bind(&user.user_id)
                .fetch_optional(&self.pool)
                .await?;
        let Some((Some(hash), status)) = pw_hash else {
            return Err(AppError::InvalidCredentials);
        };
        if status != "active" || !verify_password(&req.password, &hash) {
            return Err(AppError::InvalidCredentials);
        }

        let now = self.clock.now();
        let expires_at = now + Duration::minutes(10);
        let scope = TenantScope::tenant_only(membership.tenant_id.clone());
        let tid = membership.tenant_id;
        let uid = user.user_id.clone();
        let sid = user.session_id.clone();
        let purpose = req.purpose.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "INSERT INTO account_step_up_verifications
                        (id, tenant_id, user_id, session_id, purpose, expires_at, created_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7)",
                )
                .bind(format!("sup_{}", ulid::Ulid::generate()))
                .bind(&tid)
                .bind(&uid)
                .bind(&sid)
                .bind(&purpose)
                .bind(expires_at)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: None,
                        actor_id: &uid,
                        actor_type: "user",
                        action: "account.step_up.verified",
                        target_type: "account_session",
                        target_id: &sid,
                        detail: json!({ "purpose": purpose }),
                        client_ip: None,
                    },
                )
                .await?;
                Ok(())
            })
        })
        .await?;

        Ok(StepUpResultDto {
            verified: true,
            purpose: req.purpose,
            expires_at,
        })
    }

    /// 租户管理员登记「企业统一机器人」连接（多用户复用同一飞书应用，但私聊与权限完全独立）。
    pub async fn register_shared_connection(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        req: RegisterSharedFeishuConnectionRequest,
    ) -> Result<FeishuConnectionSummaryDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let membership = self.authz.authorize_tenant(actor, tenant_id).await?;
        if !matches!(membership.tenant_role.as_str(), "owner" | "admin") {
            return Err(AppError::Forbidden(
                "only tenant admin or owner may register shared feishu bot connection".to_string(),
            ));
        }

        if req.app_name.trim().is_empty()
            || req.feishu_tenant_key.trim().is_empty()
            || req.app_id.trim().is_empty()
            || req.app_secret.trim().is_empty()
            || req.verification_token.trim().is_empty()
        {
            return Err(AppError::BadRequest(
                "app_name, feishu_tenant_key, app_id, app_secret, and verification_token are required"
                    .to_string(),
            ));
        }

        let app_secret_enc = self.cipher.encrypt(req.app_secret.trim())?;
        let verify_tok_enc = self.cipher.encrypt(req.verification_token.trim())?;
        let enc_key_enc = match req
            .encrypt_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(k) => Some(self.cipher.encrypt(k)?),
            None => None,
        };

        let conn_id = format!("pfc_{}", ulid::Ulid::generate());
        let scope = TenantScope::tenant_only(membership.tenant_id.clone());
        let tid = membership.tenant_id;
        let uid = user.user_id.clone();
        let app_name = req.app_name.trim().to_string();
        let feishu_tenant_key = req.feishu_tenant_key.trim().to_string();
        let app_id = req.app_id.trim().to_string();
        let conn_id_db = conn_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "INSERT INTO personal_feishu_connections
                        (id, workspace_tenant_id, feishu_tenant_key, app_id, mode, credential_ref,
                         status, app_name, app_secret_encrypted, verification_token_encrypted,
                         encrypt_key_encrypted, created_by)
                     VALUES ($1, $2, $3, $4, 'tenant_shared', $5, 'active', $6, $7, $8, $9, $10)",
                )
                .bind(&conn_id_db)
                .bind(&tid)
                .bind(&feishu_tenant_key)
                .bind(&app_id)
                .bind(format!("vault:feishu:{conn_id_db}"))
                .bind(&app_name)
                .bind(&app_secret_enc)
                .bind(&verify_tok_enc)
                .bind(&enc_key_enc)
                .bind(&uid)
                .execute(&mut **tx)
                .await
                .map_err(|e| match &e {
                    sqlx::Error::Database(db_err) if db_err.code().as_deref() == Some("23505") => {
                        AppError::Conflict(
                            "feishu app installation is already registered to a tenant".to_string(),
                        )
                    }
                    _ => AppError::from(e),
                })?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: None,
                        actor_id: &uid,
                        actor_type: "user",
                        action: "feishu_bot.shared_connection.registered",
                        target_type: "personal_feishu_connection",
                        target_id: &conn_id_db,
                        detail: json!({
                            "app_id": app_id,
                            "feishu_tenant_key": feishu_tenant_key
                        }),
                        client_ip: None,
                    },
                )
                .await?;
                Ok(())
            })
        })
        .await?;

        Ok(FeishuConnectionSummaryDto {
            webhook_path: format!("/api/v1/webhooks/feishu/personal/{conn_id}"),
            id: conn_id,
            mode: "tenant_shared".to_string(),
            app_name: req.app_name.trim().to_string(),
            feishu_tenant_key: req.feishu_tenant_key.trim().to_string(),
            app_id: req.app_id.trim().to_string(),
            status: "active".to_string(),
        })
    }

    pub async fn get_my_bot(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
    ) -> Result<PersonalBotOverviewDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let membership = self.authz.authorize_tenant(actor, tenant_id).await?;
        let scope = TenantScope::tenant_only(membership.tenant_id.clone());
        let tid = membership.tenant_id;
        let uid = user.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct ActiveBotRow {
                    id: String,
                    mode: String,
                    connection_id: String,
                    app_name: String,
                    app_id: String,
                    feishu_open_id: Option<String>,
                    status: String,
                    binding_version: i64,
                    config_version: i64,
                    preferences: Value,
                    activated_at: Option<DateTime<Utc>>,
                }

                let active_row: Option<ActiveBotRow> = sqlx::query_as(
                    "SELECT b.id, b.mode, b.connection_id, c.app_name, c.app_id,
                            b.feishu_open_id, b.status, b.binding_version, b.config_version,
                            b.preferences, b.activated_at
                     FROM personal_feishu_bots b
                     JOIN personal_feishu_connections c
                       ON c.workspace_tenant_id = b.tenant_id AND c.id = b.connection_id
                     WHERE b.tenant_id = $1 AND b.user_id = $2 AND b.status = 'active'
                     LIMIT 1",
                )
                .bind(&tid)
                .bind(&uid)
                .fetch_optional(&mut **tx)
                .await?;

                let active_binding = active_row.map(|r| {
                    let prefs: BotPreferences =
                        serde_json::from_value(r.preferences).unwrap_or_default();
                    let etag = format_bot_etag(&r.id, r.config_version);
                    PersonalBotBindingDto {
                        binding_id: r.id,
                        mode: r.mode,
                        connection_id: r.connection_id,
                        app_name: if r.app_name.is_empty() {
                            r.app_id.clone()
                        } else {
                            r.app_name
                        },
                        app_id: r.app_id,
                        feishu_open_id_masked: mask_open_id(
                            r.feishu_open_id.as_deref().unwrap_or(""),
                        ),
                        status: r.status,
                        binding_version: r.binding_version,
                        config_version: r.config_version,
                        etag,
                        preferences: prefs,
                        activated_at: r.activated_at,
                    }
                });

                #[derive(sqlx::FromRow)]
                struct AttemptRow {
                    id: String,
                    connection_id: String,
                    mode: String,
                    state: String,
                    feishu_open_id: Option<String>,
                    feishu_tenant_key: Option<String>,
                    expires_at: DateTime<Utc>,
                    verified_at: Option<DateTime<Utc>>,
                    confirmed_at: Option<DateTime<Utc>>,
                }

                let attempt_row: Option<AttemptRow> = sqlx::query_as(
                    "SELECT id, connection_id, mode, state, feishu_open_id, feishu_tenant_key,
                            expires_at, verified_at, confirmed_at
                     FROM personal_bot_bind_attempts
                     WHERE tenant_id = $1 AND user_id = $2
                     ORDER BY created_at DESC
                     LIMIT 1",
                )
                .bind(&tid)
                .bind(&uid)
                .fetch_optional(&mut **tx)
                .await?;

                let latest_attempt = attempt_row.map(|a| BindAttemptStatusDto {
                    id: a.id,
                    connection_id: a.connection_id,
                    mode: a.mode,
                    state: a.state,
                    feishu_open_id_masked: a.feishu_open_id.as_deref().map(mask_open_id),
                    feishu_tenant_key: a.feishu_tenant_key,
                    expires_at: a.expires_at,
                    verified_at: a.verified_at,
                    confirmed_at: a.confirmed_at,
                });

                #[derive(sqlx::FromRow)]
                struct ConnRow {
                    id: String,
                    mode: String,
                    app_name: String,
                    feishu_tenant_key: String,
                    app_id: String,
                    status: String,
                }
                let shared_rows: Vec<ConnRow> = sqlx::query_as(
                    "SELECT id, mode, app_name, feishu_tenant_key, app_id, status
                     FROM personal_feishu_connections
                     WHERE workspace_tenant_id = $1 AND mode = 'tenant_shared' AND status = 'active'
                     ORDER BY created_at DESC",
                )
                .bind(&tid)
                .fetch_all(&mut **tx)
                .await?;
                let shared_connections = shared_rows
                    .into_iter()
                    .map(|c| FeishuConnectionSummaryDto {
                        webhook_path: format!("/api/v1/webhooks/feishu/personal/{}", c.id),
                        id: c.id,
                        mode: c.mode,
                        app_name: c.app_name,
                        feishu_tenant_key: c.feishu_tenant_key,
                        app_id: c.app_id,
                        status: c.status,
                    })
                    .collect();

                let recent_deliveries: Vec<OutboxDeliverySummaryDto> =
                    if let Some(ref b) = active_binding {
                        sqlx::query_as(
                            "SELECT id, notice_kind, state, attempts, last_error_code, created_at
                         FROM personal_bot_outbox
                         WHERE tenant_id = $1 AND binding_id = $2
                         ORDER BY created_at DESC
                         LIMIT 15",
                        )
                        .bind(&tid)
                        .bind(&b.binding_id)
                        .fetch_all(&mut **tx)
                        .await?
                    } else {
                        Vec::new()
                    };

                Ok(PersonalBotOverviewDto {
                    active_binding,
                    latest_attempt,
                    shared_connections,
                    recent_deliveries,
                })
            })
        })
        .await
    }

    /// 发起限时一次性个人机器人绑定尝试（要求先完成 Step-Up 近期身份验证，不存明文口令）。
    pub async fn create_bind_attempt(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        req: CreateBindAttemptRequest,
    ) -> Result<BindAttemptCreatedDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let membership = self.authz.authorize_tenant(actor, tenant_id).await?;
        if !matches!(req.mode.as_str(), "dedicated" | "tenant_shared") {
            return Err(AppError::BadRequest(
                "mode must be 'dedicated' or 'tenant_shared'".to_string(),
            ));
        }

        let now = self.clock.now();
        let expires_at = now + Duration::minutes(10);
        let challenge = format!("WBBIND-{}", generate_random_token(10).to_ascii_uppercase());
        let challenge_hash = sha256_hex(&challenge);
        let attempt_id = format!("pba_{}", ulid::Ulid::generate());

        let dedicated_secrets = if req.mode == "dedicated" {
            let app_id = req
                .app_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AppError::BadRequest("app_id is required for dedicated mode".to_string())
                })?;
            let app_secret = req
                .app_secret
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AppError::BadRequest("app_secret is required for dedicated mode".to_string())
                })?;
            let feishu_tenant_key = req
                .feishu_tenant_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AppError::BadRequest(
                        "feishu_tenant_key is required for dedicated mode".to_string(),
                    )
                })?;
            let verify_tok = req
                .verification_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AppError::BadRequest(
                        "verification_token is required for dedicated mode".to_string(),
                    )
                })?;
            let app_name = req
                .app_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(app_id)
                .to_string();
            let enc_secret = self.cipher.encrypt(app_secret)?;
            let enc_verify = self.cipher.encrypt(verify_tok)?;
            let enc_key = match req
                .encrypt_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(k) => Some(self.cipher.encrypt(k)?),
                None => None,
            };
            Some((
                app_name,
                feishu_tenant_key.to_string(),
                app_id.to_string(),
                enc_secret,
                enc_verify,
                enc_key,
            ))
        } else {
            None
        };

        let scope = TenantScope::tenant_only(membership.tenant_id.clone());
        let tid = membership.tenant_id;
        let uid = user.user_id.clone();
        let sid = user.session_id.clone();
        let mode = req.mode.clone();
        let requested_conn_id = req.connection_id.clone();
        let attempt_id_db = attempt_id.clone();
        let challenge_hash_db = challenge_hash.clone();

        let connection_id = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                // 校验当前会话已完成有效 Step-Up 再验证
                let has_step_up: Option<(String,)> = sqlx::query_as(
                    "SELECT id
                     FROM account_step_up_verifications
                     WHERE tenant_id = $1 AND user_id = $2 AND session_id = $3
                       AND purpose = $4 AND expires_at > $5
                     ORDER BY created_at DESC
                     LIMIT 1",
                )
                .bind(&tid)
                .bind(&uid)
                .bind(&sid)
                .bind(STEP_UP_PURPOSE_FEISHU_BIND)
                .bind(now)
                .fetch_optional(&mut **tx)
                .await?;

                if has_step_up.is_none() {
                    return Err(AppError::StepUpRequired(
                        "recent password re-authentication is required before binding personal feishu bot"
                            .to_string(),
                    ));
                }

                let conn_id = if mode == "tenant_shared" {
                    let cid = requested_conn_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            AppError::BadRequest(
                                "connection_id is required for tenant_shared mode".to_string(),
                            )
                        })?;
                    let exists: Option<(String,)> = sqlx::query_as(
                        "SELECT id
                         FROM personal_feishu_connections
                         WHERE workspace_tenant_id = $1 AND id = $2
                           AND mode = 'tenant_shared' AND status = 'active'",
                    )
                    .bind(&tid)
                    .bind(cid)
                    .fetch_optional(&mut **tx)
                    .await?;
                    if exists.is_none() {
                        return Err(AppError::NotFound);
                    }
                    cid.to_string()
                } else {
                    let (app_name, ft_key, app_id, enc_sec, enc_ver, enc_key) =
                        dedicated_secrets.expect("validated dedicated secrets");
                    let new_cid = format!("pfc_{}", ulid::Ulid::generate());
                    sqlx::query(
                        "INSERT INTO personal_feishu_connections
                            (id, workspace_tenant_id, feishu_tenant_key, app_id, mode, credential_ref,
                             status, app_name, app_secret_encrypted, verification_token_encrypted,
                             encrypt_key_encrypted, created_by)
                         VALUES ($1, $2, $3, $4, 'dedicated', $5, 'pending', $6, $7, $8, $9, $10)",
                    )
                    .bind(&new_cid)
                    .bind(&tid)
                    .bind(&ft_key)
                    .bind(&app_id)
                    .bind(format!("vault:feishu:{new_cid}"))
                    .bind(&app_name)
                    .bind(&enc_sec)
                    .bind(&enc_ver)
                    .bind(&enc_key)
                    .bind(&uid)
                    .execute(&mut **tx)
                    .await
                    .map_err(|e| match &e {
                        sqlx::Error::Database(db_err)
                            if db_err.code().as_deref() == Some("23505") =>
                        {
                            AppError::Conflict(
                                "this feishu app installation is already in use".to_string(),
                            )
                        }
                        _ => AppError::from(e),
                    })?;
                    new_cid
                };

                // 将该用户旧的未确认尝试标记为 cancelled（不破坏已生效的旧绑定）
                sqlx::query(
                    "UPDATE personal_bot_bind_attempts
                     SET state = 'cancelled'
                     WHERE tenant_id = $1 AND user_id = $2 AND state IN ('waiting_chat', 'verified')",
                )
                .bind(&tid)
                .bind(&uid)
                .execute(&mut **tx)
                .await?;

                sqlx::query(
                    "INSERT INTO personal_bot_bind_attempts
                        (id, tenant_id, user_id, session_id, mode, connection_id,
                         challenge_hash, state, expires_at, created_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, 'waiting_chat', $8, $9)",
                )
                .bind(&attempt_id_db)
                .bind(&tid)
                .bind(&uid)
                .bind(&sid)
                .bind(&mode)
                .bind(&conn_id)
                .bind(&challenge_hash_db)
                .bind(expires_at)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                Ok(conn_id)
            })
        })
        .await?;

        Ok(BindAttemptCreatedDto {
            webhook_path: format!("/api/v1/webhooks/feishu/personal/{connection_id}"),
            attempt_id,
            connection_id,
            mode: req.mode,
            state: "waiting_chat".to_string(),
            challenge,
            expires_at,
        })
    }

    pub async fn get_bind_attempt(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        attempt_id: &str,
    ) -> Result<BindAttemptStatusDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let membership = self.authz.authorize_tenant(actor, tenant_id).await?;
        let scope = TenantScope::tenant_only(membership.tenant_id.clone());
        let tid = membership.tenant_id;
        let uid = user.user_id.clone();
        let aid = attempt_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct Row {
                    id: String,
                    connection_id: String,
                    mode: String,
                    state: String,
                    feishu_open_id: Option<String>,
                    feishu_tenant_key: Option<String>,
                    expires_at: DateTime<Utc>,
                    verified_at: Option<DateTime<Utc>>,
                    confirmed_at: Option<DateTime<Utc>>,
                }
                let row: Option<Row> = sqlx::query_as(
                    "SELECT id, connection_id, mode, state, feishu_open_id, feishu_tenant_key,
                            expires_at, verified_at, confirmed_at
                     FROM personal_bot_bind_attempts
                     WHERE tenant_id = $1 AND user_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&uid)
                .bind(&aid)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(a) = row else {
                    return Err(AppError::NotFound);
                };
                Ok(BindAttemptStatusDto {
                    id: a.id,
                    connection_id: a.connection_id,
                    mode: a.mode,
                    state: a.state,
                    feishu_open_id_masked: a.feishu_open_id.as_deref().map(mask_open_id),
                    feishu_tenant_key: a.feishu_tenant_key,
                    expires_at: a.expires_at,
                    verified_at: a.verified_at,
                    confirmed_at: a.confirmed_at,
                })
            })
        })
        .await
    }

    /// 双端证明通过后原子生效（换绑自动递增 binding_version 并使旧绑定与旧卡片立即失效）。
    pub async fn confirm_bind_attempt(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        attempt_id: &str,
    ) -> Result<PersonalBotBindingDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let membership = self.authz.authorize_tenant(actor, tenant_id).await?;
        let now = self.clock.now();
        let scope = TenantScope::tenant_only(membership.tenant_id.clone());
        let tid = membership.tenant_id;
        let uid = user.user_id.clone();
        let aid = attempt_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct AttemptLockRow {
                    connection_id: String,
                    mode: String,
                    state: String,
                    feishu_open_id: Option<String>,
                    private_chat_id: Option<String>,
                    expires_at: DateTime<Utc>,
                }

                let attempt: Option<AttemptLockRow> = sqlx::query_as(
                    "SELECT connection_id, mode, state, feishu_open_id, private_chat_id, expires_at
                     FROM personal_bot_bind_attempts
                     WHERE tenant_id = $1 AND user_id = $2 AND id = $3
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&uid)
                .bind(&aid)
                .fetch_optional(&mut **tx)
                .await?;

                let Some(att) = attempt else {
                    return Err(AppError::NotFound);
                };
                if att.expires_at <= now {
                    return Err(AppError::Conflict(
                        "binding attempt has expired; please restart binding".to_string(),
                    ));
                }
                if att.state != "verified" {
                    return Err(AppError::Conflict(
                        "private chat challenge proof has not been verified yet".to_string(),
                    ));
                }
                let (Some(open_id), Some(chat_id)) = (att.feishu_open_id, att.private_chat_id)
                else {
                    return Err(AppError::Conflict(
                        "incomplete verified feishu identity".to_string(),
                    ));
                };

                // 读取旧绑定版本与偏好（换绑保留偏好、原子递增 binding_version）
                let old_row: Option<(String, i64, Value, String, String)> = sqlx::query_as(
                    "SELECT id, binding_version, preferences, mode, connection_id
                     FROM personal_feishu_bots
                     WHERE tenant_id = $1 AND user_id = $2 AND status = 'active'
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&uid)
                .fetch_optional(&mut **tx)
                .await?;

                let max_ver: (Option<i64>,) = sqlx::query_as(
                    "SELECT MAX(binding_version) FROM personal_feishu_bots WHERE tenant_id = $1 AND user_id = $2",
                )
                .bind(&tid)
                .bind(&uid)
                .fetch_one(&mut **tx)
                .await?;
                let next_ver = max_ver.0.unwrap_or(0) + 1;
                let inherited_prefs = old_row
                    .as_ref()
                    .map(|r| r.2.clone())
                    .unwrap_or_else(|| json!({"blocked":true,"failed":true,"completed":false,"milestones":false}));

                if let Some((old_id, _, _, old_mode, old_conn_id)) = old_row {
                    sqlx::query(
                        "UPDATE personal_feishu_bots
                         SET status = 'revoked', revoked_at = $3
                         WHERE tenant_id = $1 AND id = $2",
                    )
                    .bind(&tid)
                    .bind(&old_id)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;

                    sqlx::query(
                        "UPDATE personal_chatops_actions
                         SET outcome = 'expired'
                         WHERE tenant_id = $1 AND binding_id = $2 AND outcome = 'pending'",
                    )
                    .bind(&tid)
                    .bind(&old_id)
                    .execute(&mut **tx)
                    .await?;

                    sqlx::query(
                        "UPDATE personal_bot_outbox
                         SET state = 'skipped', last_error_code = 'BINDING_REPLACED', updated_at = $3
                         WHERE tenant_id = $1 AND binding_id = $2 AND state = 'pending'",
                    )
                    .bind(&tid)
                    .bind(&old_id)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;

                    if old_mode == "dedicated" && old_conn_id != att.connection_id {
                        sqlx::query(
                            "UPDATE personal_feishu_connections
                             SET status = 'revoked'
                             WHERE workspace_tenant_id = $1 AND id = $2",
                        )
                        .bind(&tid)
                        .bind(&old_conn_id)
                        .execute(&mut **tx)
                        .await?;
                    }
                }

                // 激活自建连接
                sqlx::query(
                    "UPDATE personal_feishu_connections
                     SET status = 'active'
                     WHERE workspace_tenant_id = $1 AND id = $2 AND status = 'pending'",
                )
                .bind(&tid)
                .bind(&att.connection_id)
                .execute(&mut **tx)
                .await?;

                let binding_id = format!("pfb_{}", ulid::Ulid::generate());
                sqlx::query(
                    "INSERT INTO personal_feishu_bots
                        (id, tenant_id, user_id, mode, connection_id, feishu_open_id, private_chat_id,
                         status, binding_version, config_version, preferences, activated_at, created_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, 'active', $8, 1, $9, $10, $10)",
                )
                .bind(&binding_id)
                .bind(&tid)
                .bind(&uid)
                .bind(&att.mode)
                .bind(&att.connection_id)
                .bind(&open_id)
                .bind(&chat_id)
                .bind(next_ver)
                .bind(&inherited_prefs)
                .bind(now)
                .execute(&mut **tx)
                .await
                .map_err(|e| match &e {
                    sqlx::Error::Database(db_err)
                        if db_err.code().as_deref() == Some("23505") =>
                    {
                        AppError::Conflict(
                            "this feishu identity is already bound to another workbench account"
                                .to_string(),
                        )
                    }
                    _ => AppError::from(e),
                })?;

                sqlx::query(
                    "UPDATE personal_bot_bind_attempts
                     SET state = 'confirmed', confirmed_at = $3
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&aid)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                let conn_meta: (String, String) = sqlx::query_as(
                    "SELECT app_name, app_id
                     FROM personal_feishu_connections
                     WHERE workspace_tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&att.connection_id)
                .fetch_one(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: None,
                        actor_id: &uid,
                        actor_type: "user",
                        action: "feishu_bot.bound",
                        target_type: "personal_feishu_bot",
                        target_id: &binding_id,
                        detail: json!({
                            "mode": att.mode,
                            "binding_version": next_ver,
                            "channel": "web"
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                let prefs: BotPreferences =
                    serde_json::from_value(inherited_prefs).unwrap_or_default();
                let etag = format_bot_etag(&binding_id, 1);
                Ok(PersonalBotBindingDto {
                    binding_id,
                    mode: att.mode,
                    connection_id: att.connection_id,
                    app_name: if conn_meta.0.is_empty() {
                        conn_meta.1.clone()
                    } else {
                        conn_meta.0
                    },
                    app_id: conn_meta.1,
                    feishu_open_id_masked: mask_open_id(&open_id),
                    status: "active".to_string(),
                    binding_version: next_ver,
                    config_version: 1,
                    etag,
                    preferences: prefs,
                    activated_at: Some(now),
                })
            })
        })
        .await
    }

    /// 更新通知偏好（携带 If-Match 校验 config_version，不递增 binding_version 以免失效在途卡片）。
    pub async fn update_preferences(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        if_match: &str,
        prefs: BotPreferences,
    ) -> Result<PersonalBotBindingDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let membership = self.authz.authorize_tenant(actor, tenant_id).await?;
        let (expected_id, expected_ver) = parse_bot_etag(if_match).ok_or_else(|| {
            AppError::PreconditionRequired("valid If-Match ETag required".to_string())
        })?;

        let scope = TenantScope::tenant_only(membership.tenant_id.clone());
        let tid = membership.tenant_id;
        let uid = user.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct PrefBotRow {
                    id: String,
                    mode: String,
                    connection_id: String,
                    feishu_open_id: Option<String>,
                    binding_version: i64,
                    config_version: i64,
                    activated_at: Option<DateTime<Utc>>,
                }

                let row: Option<PrefBotRow> = sqlx::query_as(
                    "SELECT id, mode, connection_id, feishu_open_id, binding_version, config_version, activated_at
                     FROM personal_feishu_bots
                     WHERE tenant_id = $1 AND user_id = $2 AND status = 'active'
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&uid)
                .fetch_optional(&mut **tx)
                .await?;

                let Some(PrefBotRow {
                    id,
                    mode,
                    connection_id: conn_id,
                    feishu_open_id: open_id,
                    binding_version: b_ver,
                    config_version: c_ver,
                    activated_at,
                }) = row
                else {
                    return Err(AppError::NotFound);
                };
                if id != expected_id || c_ver != expected_ver {
                    return Err(AppError::PreconditionFailed);
                }

                let next_c_ver = c_ver + 1;
                sqlx::query(
                    "UPDATE personal_feishu_bots
                     SET preferences = $3, config_version = $4
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&id)
                .bind(serde_json::to_value(&prefs).unwrap_or_else(|_| json!({})))
                .bind(next_c_ver)
                .execute(&mut **tx)
                .await?;

                let conn_meta: (String, String) = sqlx::query_as(
                    "SELECT app_name, app_id
                     FROM personal_feishu_connections
                     WHERE workspace_tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&conn_id)
                .fetch_one(&mut **tx)
                .await?;

                Ok(PersonalBotBindingDto {
                    etag: format_bot_etag(&id, next_c_ver),
                    binding_id: id,
                    mode,
                    connection_id: conn_id,
                    app_name: if conn_meta.0.is_empty() {
                        conn_meta.1.clone()
                    } else {
                        conn_meta.0
                    },
                    app_id: conn_meta.1,
                    feishu_open_id_masked: mask_open_id(open_id.as_deref().unwrap_or("")),
                    status: "active".to_string(),
                    binding_version: b_ver,
                    config_version: next_c_ver,
                    preferences: prefs,
                    activated_at,
                })
            })
        })
        .await
    }

    /// 解绑个人机器人：立即失效旧绑定、旧卡片动作与未发通知，绝不联动需求/用例飞书同步。
    pub async fn unbind_bot(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
        if_match: &str,
    ) -> Result<(), AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let membership = self.authz.authorize_tenant(actor, tenant_id).await?;
        let (expected_id, expected_ver) = parse_bot_etag(if_match).ok_or_else(|| {
            AppError::PreconditionRequired("valid If-Match ETag required".to_string())
        })?;

        let now = self.clock.now();
        let scope = TenantScope::tenant_only(membership.tenant_id.clone());
        let tid = membership.tenant_id;
        let uid = user.user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let row: Option<(String, String, String, i64)> = sqlx::query_as(
                    "SELECT id, mode, connection_id, config_version
                     FROM personal_feishu_bots
                     WHERE tenant_id = $1 AND user_id = $2 AND status = 'active'
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&uid)
                .fetch_optional(&mut **tx)
                .await?;

                let Some((id, mode, conn_id, c_ver)) = row else {
                    return Err(AppError::NotFound);
                };
                if id != expected_id || c_ver != expected_ver {
                    return Err(AppError::PreconditionFailed);
                }

                sqlx::query(
                    "UPDATE personal_feishu_bots
                     SET status = 'revoked', revoked_at = $3
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&id)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                sqlx::query(
                    "UPDATE personal_chatops_actions
                     SET outcome = 'expired'
                     WHERE tenant_id = $1 AND binding_id = $2 AND outcome = 'pending'",
                )
                .bind(&tid)
                .bind(&id)
                .execute(&mut **tx)
                .await?;

                sqlx::query(
                    "UPDATE personal_bot_outbox
                     SET state = 'skipped', last_error_code = 'BINDING_REVOKED', updated_at = $3
                     WHERE tenant_id = $1 AND binding_id = $2 AND state = 'pending'",
                )
                .bind(&tid)
                .bind(&id)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                if mode == "dedicated" {
                    sqlx::query(
                        "UPDATE personal_feishu_connections
                         SET status = 'revoked'
                         WHERE workspace_tenant_id = $1 AND id = $2",
                    )
                    .bind(&tid)
                    .bind(&conn_id)
                    .execute(&mut **tx)
                    .await?;
                }

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: None,
                        actor_id: &uid,
                        actor_type: "user",
                        action: "feishu_bot.unbound",
                        target_type: "personal_feishu_bot",
                        target_id: &id,
                        detail: json!({ "mode": mode }),
                        client_ip: None,
                    },
                )
                .await?;
                Ok(())
            })
        })
        .await
    }

    /// 发送仅含状态确认、不含业务数据的测试消息（投递失败不阻塞业务流，状态写入 outbox 可观测）。
    pub async fn send_test_message(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
    ) -> Result<TestDeliveryDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let membership = self.authz.authorize_tenant(actor, tenant_id).await?;
        let now = self.clock.now();
        let scope = TenantScope::tenant_only(membership.tenant_id.clone());
        let tid = membership.tenant_id.clone();
        let uid = user.user_id.clone();
        let delivery_id = format!("pbo_{}", ulid::Ulid::generate());
        let event_key = format!("test_ping:{delivery_id}");

        let (open_id, app_id, app_secret_enc) = run_in_tenant_tx(&self.pool, &scope, {
            let delivery_id = delivery_id.clone();
            let event_key = event_key.clone();
            move |tx| {
                Box::pin(async move {
                    #[derive(sqlx::FromRow)]
                    struct TestBotRow {
                        id: String,
                        binding_version: i64,
                        feishu_open_id: Option<String>,
                        app_id: String,
                        app_secret_encrypted: Option<String>,
                    }

                    let row: Option<TestBotRow> = sqlx::query_as(
                        "SELECT b.id, b.binding_version, b.feishu_open_id, c.app_id, c.app_secret_encrypted
                         FROM personal_feishu_bots b
                         JOIN personal_feishu_connections c
                           ON c.workspace_tenant_id = b.tenant_id AND c.id = b.connection_id
                         WHERE b.tenant_id = $1 AND b.user_id = $2 AND b.status = 'active'",
                    )
                    .bind(&tid)
                    .bind(&uid)
                    .fetch_optional(&mut **tx)
                    .await?;

                    let Some(TestBotRow {
                        id: binding_id,
                        binding_version: binding_ver,
                        feishu_open_id: Some(open_id),
                        app_id,
                        app_secret_encrypted: secret_enc,
                    }) = row
                    else {
                        return Err(AppError::Conflict(
                            "no active personal feishu bot binding found".to_string(),
                        ));
                    };

                    sqlx::query(
                        "INSERT INTO personal_bot_outbox
                            (id, tenant_id, binding_id, binding_version, event_key, notice_kind,
                             state, attempts, payload, created_at, updated_at)
                         VALUES ($1, $2, $3, $4, $5, 'test_ping', 'sending', 1, $6, $7, $7)",
                    )
                    .bind(&delivery_id)
                    .bind(&tid)
                    .bind(&binding_id)
                    .bind(binding_ver)
                    .bind(&event_key)
                    .bind(json!({"kind": "test_ping"}))
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;

                    Ok((open_id, app_id, secret_enc))
                })
            }
        })
        .await?;

        // 事务外尝试真实飞书发送（仅发送不含业务数据的测试探针）
        let (final_state, error_code, detail) = if let (Ok(Some(_)), Some(enc)) =
            (self.config.resolve_feishu_live(), app_secret_enc)
        {
            match self.cipher.decrypt(&enc) {
                Ok(app_secret) => {
                    let live_cfg = FeishuLiveConfig {
                        api_base: self.config.feishu_api_base.clone(),
                        app_id,
                        app_secret,
                        mindnote_template_token: None,
                    };
                    match send_feishu_p2p_text(
                        &live_cfg,
                        &open_id,
                        "AI Workbench 个人机器人测试消息：通道连接正常（本消息不含业务数据）。",
                    )
                    .await
                    {
                        Ok(_msg_id) => ("sent", None, "测试消息已通过真实飞书私聊送达".to_string()),
                        Err(code) => (
                            "failed",
                            Some(code.clone()),
                            format!("飞书通道返回错误归类：{code}（不影响 Web 待办正常使用）"),
                        ),
                    }
                }
                Err(_) => (
                    "failed",
                    Some("CREDENTIAL_DECRYPT_ERROR".to_string()),
                    "连接凭据状态异常，请回到工作台重新绑定".to_string(),
                ),
            }
        } else {
            (
                "sent",
                None,
                "本地离线模式已记录测试出箱投递（不含业务数据）".to_string(),
            )
        };

        let tid2 = membership.tenant_id;
        let did2 = delivery_id.clone();
        let state_str = final_state.to_string();
        let err_clone = error_code.clone();
        let done_at = self.clock.now();
        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "UPDATE personal_bot_outbox
                     SET state = $3, last_error_code = $4, updated_at = $5
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid2)
                .bind(&did2)
                .bind(&state_str)
                .bind(&err_clone)
                .bind(done_at)
                .execute(&mut **tx)
                .await?;
                Ok(())
            })
        })
        .await?;

        Ok(TestDeliveryDto {
            delivery_id,
            state: final_state.to_string(),
            detail,
        })
    }

    /// 飞书个人机器人统一事件/卡片回调入口（`POST /webhooks/feishu/personal/{connection_id}`）。
    /// - 严格通过服务端登记的 `connection_id` 定位租户，绝不信任未验签报文中的租户字段；
    /// - 校验签名 / Token、`feishu_tenant_key`、`app_id`，按 `(connection_id, event_key)` 入库去重；
    /// - 仅接受私聊绑定证明，拒绝群聊转发与机器人自身消息；
    /// - 每次 ChatOps 查询或卡片点击实时重验绑定版本、操作人 `open_id`、租户与项目权限。
    pub async fn handle_personal_webhook(
        &self,
        connection_id: &str,
        timestamp: Option<&str>,
        nonce: Option<&str>,
        signature: Option<&str>,
        raw_body: &str,
    ) -> Result<WebhookDispatchResultDto, AppError> {
        let parsed: Value = serde_json::from_str(raw_body)
            .map_err(|_| AppError::BadRequest("invalid feishu webhook json".to_string()))?;

        // 1. 经由窄 SECURITY DEFINER 函数定位服务端登记的租户（不信任请求体）
        let resolved: Option<(String, String, String)> = sqlx::query_as(
            "SELECT workspace_tenant_id, mode, status
             FROM public.feishu_resolve_connection_tenant($1)",
        )
        .bind(connection_id)
        .fetch_optional(&self.pool)
        .await?;

        let Some((tenant_id, conn_mode, conn_status)) = resolved else {
            return Err(AppError::NotFound);
        };
        if conn_status == "revoked" {
            return Err(AppError::ChatopsForbidden(
                "feishu connection has been revoked".to_string(),
            ));
        }

        let scope = TenantScope::tenant_only(tenant_id.clone());
        let tid = tenant_id.clone();
        let cid = connection_id.to_string();

        #[derive(sqlx::FromRow)]
        struct ConnSecrets {
            feishu_tenant_key: String,
            app_id: String,
            verification_token_encrypted: Option<String>,
            encrypt_key_encrypted: Option<String>,
        }

        let conn = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let row: Option<ConnSecrets> = sqlx::query_as(
                    "SELECT feishu_tenant_key, app_id, verification_token_encrypted, encrypt_key_encrypted
                     FROM personal_feishu_connections
                     WHERE workspace_tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&cid)
                .fetch_optional(&mut **tx)
                .await?;
                row.ok_or(AppError::NotFound)
            })
        })
        .await?;

        let expected_vtok = conn
            .verification_token_encrypted
            .as_deref()
            .and_then(|e| self.cipher.decrypt(e).ok());
        let expected_ekey = conn
            .encrypt_key_encrypted
            .as_deref()
            .and_then(|e| self.cipher.decrypt(e).ok());

        let payload_token = parsed
            .pointer("/header/token")
            .or_else(|| parsed.get("token"))
            .and_then(Value::as_str);

        if !verify_feishu_callback_authenticity(
            expected_vtok.as_deref(),
            expected_ekey.as_deref(),
            timestamp,
            nonce,
            signature,
            payload_token,
            raw_body,
        ) {
            return Err(AppError::ChatopsForbidden(
                "feishu callback signature or verification token invalid".to_string(),
            ));
        }

        // URL verification handshake
        if parsed.get("type").and_then(Value::as_str) == Some("url_verification") {
            let challenge = parsed
                .get("challenge")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            return Ok(WebhookDispatchResultDto {
                accepted: true,
                deduplicated: false,
                action: "url_verification".to_string(),
                reply_text: None,
                challenge: Some(challenge),
            });
        }

        // 校验飞书租户与 App ID 归属匹配服务端登记连接
        let header_tenant = parsed
            .pointer("/header/tenant_key")
            .or_else(|| parsed.get("tenant_key"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let header_app = parsed
            .pointer("/header/app_id")
            .or_else(|| parsed.get("app_id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if header_tenant != conn.feishu_tenant_key || header_app != conn.app_id {
            return Err(AppError::ChatopsForbidden(
                "feishu tenant_key or app_id does not match registered connection".to_string(),
            ));
        }

        let event_type = parsed
            .pointer("/header/event_type")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let event_id = parsed
            .pointer("/header/event_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("evt_{}", sha256_hex(raw_body)));

        // 入站持久化去重写入 personal_bot_inbox
        let tid_in = tenant_id.clone();
        let cid_in = connection_id.to_string();
        let mode_in = conn_mode.clone();
        let eid_in = event_id.clone();
        let norm_event = json!({ "event_type": event_type, "event_id": event_id });
        let inserted = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let res = sqlx::query(
                    "INSERT INTO personal_bot_inbox
                        (tenant_id, connection_id, connection_mode, event_key, normalized_event, state)
                     VALUES ($1, $2, $3, $4, $5, 'processing')
                     ON CONFLICT (tenant_id, connection_id, event_key) DO NOTHING",
                )
                .bind(&tid_in)
                .bind(&cid_in)
                .bind(&mode_in)
                .bind(&eid_in)
                .bind(&norm_event)
                .execute(&mut **tx)
                .await?;
                Ok(res.rows_affected() > 0)
            })
        })
        .await?;

        if !inserted {
            return Ok(WebhookDispatchResultDto {
                accepted: true,
                deduplicated: true,
                action: "deduplicated".to_string(),
                reply_text: None,
                challenge: None,
            });
        }

        let dispatch = match event_type {
            "im.message.receive_v1" => {
                self.dispatch_private_message(
                    &tenant_id,
                    connection_id,
                    &conn.feishu_tenant_key,
                    &parsed,
                )
                .await
            }
            "card.action.trigger" => {
                self.dispatch_card_action(&tenant_id, connection_id, &event_id, &parsed)
                    .await
            }
            _ => Ok(WebhookDispatchResultDto {
                accepted: true,
                deduplicated: false,
                action: "ignored_event_type".to_string(),
                reply_text: None,
                challenge: None,
            }),
        };

        let final_inbox_state = if dispatch.is_ok() { "done" } else { "failed" };
        let tid_fin = tenant_id.clone();
        let cid_fin = connection_id.to_string();
        let eid_fin = event_id.clone();
        let _ = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "UPDATE personal_bot_inbox
                     SET state = $4, attempts = attempts + 1
                     WHERE tenant_id = $1 AND connection_id = $2 AND event_key = $3",
                )
                .bind(&tid_fin)
                .bind(&cid_fin)
                .bind(&eid_fin)
                .bind(final_inbox_state)
                .execute(&mut **tx)
                .await?;
                Ok(())
            })
        })
        .await;

        dispatch
    }

    async fn dispatch_private_message(
        &self,
        tenant_id: &str,
        connection_id: &str,
        feishu_tenant_key: &str,
        parsed: &Value,
    ) -> Result<WebhookDispatchResultDto, AppError> {
        let chat_type = parsed
            .pointer("/event/message/chat_type")
            .and_then(Value::as_str)
            .unwrap_or("");
        let sender_type = parsed
            .pointer("/event/sender/sender_type")
            .and_then(Value::as_str)
            .unwrap_or("");
        let open_id = parsed
            .pointer("/event/sender/sender_id/open_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let chat_id = parsed
            .pointer("/event/message/chat_id")
            .and_then(Value::as_str)
            .unwrap_or("");

        // 10 专册 §2：严禁接受群聊转发或机器人自身消息作为个人绑定证明或私聊操作
        if chat_type != "p2p" || sender_type != "user" || open_id.is_empty() || chat_id.is_empty() {
            return Err(AppError::ChatopsForbidden(
                "personal feishu bot only accepts direct user private chat (p2p) messages"
                    .to_string(),
            ));
        }

        let raw_content = parsed
            .pointer("/event/message/content")
            .and_then(Value::as_str)
            .unwrap_or("");
        let text = serde_json::from_str::<Value>(raw_content)
            .ok()
            .and_then(|v| v.get("text").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| raw_content.to_string());

        let cmd = parse_bot_command(&text);
        let now = self.clock.now();
        let scope = TenantScope::tenant_only(tenant_id.to_string());

        match cmd {
            BotCommand::BindChallenge(challenge) => {
                let hash = sha256_hex(&challenge);
                let tid = tenant_id.to_string();
                let cid = connection_id.to_string();
                let oid = open_id.to_string();
                let chid = chat_id.to_string();
                let ft_key = feishu_tenant_key.to_string();

                let matched = run_in_tenant_tx(&self.pool, &scope, move |tx| {
                    Box::pin(async move {
                        let res = sqlx::query(
                            "UPDATE personal_bot_bind_attempts
                             SET state = 'verified',
                                 feishu_open_id = $4,
                                 private_chat_id = $5,
                                 feishu_tenant_key = $6,
                                 verified_at = $7
                             WHERE tenant_id = $1 AND connection_id = $2
                               AND challenge_hash = $3 AND state = 'waiting_chat'
                               AND expires_at > $7",
                        )
                        .bind(&tid)
                        .bind(&cid)
                        .bind(&hash)
                        .bind(&oid)
                        .bind(&chid)
                        .bind(&ft_key)
                        .bind(now)
                        .execute(&mut **tx)
                        .await?;
                        Ok(res.rows_affected() > 0)
                    })
                })
                .await?;

                if !matched {
                    return Err(AppError::ChatopsActionExpired);
                }

                Ok(WebhookDispatchResultDto {
                    accepted: true,
                    deduplicated: false,
                    action: "bind_challenge_verified".to_string(),
                    reply_text: Some(
                        "已核验私聊身份，请返回 AI Workbench 页面点击「确认绑定」完成生效。"
                            .to_string(),
                    ),
                    challenge: None,
                })
            }
            BotCommand::Help => Ok(WebhookDispatchResultDto {
                accepted: true,
                deduplicated: false,
                action: "help".to_string(),
                reply_text: Some(
                    "可用指令：`我的任务`、`进度 <任务编号>`、`帮助`。涉及生产变更、敏感输入或人工接管请返回工作台处理。"
                        .to_string(),
                ),
                challenge: None,
            }),
            BotCommand::DisallowedArbitrary => Ok(WebhookDispatchResultDto {
                accepted: true,
                deduplicated: false,
                action: "rejected_arbitrary_command".to_string(),
                reply_text: Some(
                    "自然语言不能直接执行任意命令、SQL、MCP 或生产变更；请使用 `我的任务` / `进度 <任务编号>` 或在工作台标准入口操作。"
                        .to_string(),
                ),
                challenge: None,
            }),
            BotCommand::MyTasks | BotCommand::Progress(_) => {
                // 实时校验绑定有效 + 账号活跃 + 租户成员资格未撤销
                let tid = tenant_id.to_string();
                let cid = connection_id.to_string();
                let oid = open_id.to_string();
                let mapped_user: Option<String> = run_in_tenant_tx(&self.pool, &scope, move |tx| {
                    Box::pin(async move {
                        let row: Option<(String,)> = sqlx::query_as(
                            "SELECT b.user_id
                             FROM personal_feishu_bots b
                             JOIN tenant_members tm
                               ON tm.tenant_id = b.tenant_id AND tm.user_id = b.user_id
                             JOIN users u
                               ON u.id = b.user_id AND u.status = 'active'
                             WHERE b.tenant_id = $1 AND b.connection_id = $2
                               AND b.feishu_open_id = $3 AND b.status = 'active'",
                        )
                        .bind(&tid)
                        .bind(&cid)
                        .bind(&oid)
                        .fetch_optional(&mut **tx)
                        .await?;
                        Ok(row.map(|(u,)| u))
                    })
                })
                .await?;

                let Some(user_id) = mapped_user else {
                    return Err(AppError::ChatopsForbidden(
                        "no active bound workbench account with valid tenant membership".to_string(),
                    ));
                };

                match cmd {
                    BotCommand::MyTasks => {
                        let runs = self.query_visible_runs_for_user(tenant_id, &user_id).await?;
                        let reply = if runs.is_empty() {
                            "当前您在授权项目下暂无可见运行任务。".to_string()
                        } else {
                            let lines: Vec<String> = runs
                                .iter()
                                .take(5)
                                .map(|r| format!("- {} ({}) 状态：{}", r.test_run_id, r.name, r.status))
                                .collect();
                            format!("您当前有权查看的最近任务：\n{}", lines.join("\n"))
                        };
                        Ok(WebhookDispatchResultDto {
                            accepted: true,
                            deduplicated: false,
                            action: "my_tasks".to_string(),
                            reply_text: Some(reply),
                            challenge: None,
                        })
                    }
                    BotCommand::Progress(target_run_id) => {
                        let run = self
                            .query_single_visible_run_for_user(tenant_id, &user_id, &target_run_id)
                            .await?;
                        match run {
                            Some(r) => {
                                let completed = r
                                    .summary_metrics
                                    .get("completed")
                                    .and_then(Value::as_i64)
                                    .unwrap_or(0);
                                let total = r
                                    .summary_metrics
                                    .get("total")
                                    .and_then(Value::as_i64)
                                    .unwrap_or(0);
                                Ok(WebhookDispatchResultDto {
                                    accepted: true,
                                    deduplicated: false,
                                    action: "progress".to_string(),
                                    reply_text: Some(format!(
                                        "任务 {}（{}）当前状态：{}，进度：{}/{}。",
                                        r.test_run_id, r.name, r.status, completed, total
                                    )),
                                    challenge: None,
                                })
                            }
                            None => Ok(WebhookDispatchResultDto {
                                accepted: true,
                                deduplicated: false,
                                action: "progress_not_found".to_string(),
                                reply_text: Some(
                                    "找不到或无权查看该任务（不泄露他人私有运行详情）。"
                                        .to_string(),
                                ),
                                challenge: None,
                            }),
                        }
                    }
                    _ => unreachable!(),
                }
            }
        }
    }

    async fn dispatch_card_action(
        &self,
        tenant_id: &str,
        connection_id: &str,
        callback_event_id: &str,
        parsed: &Value,
    ) -> Result<WebhookDispatchResultDto, AppError> {
        let operator_open_id = parsed
            .pointer("/event/operator/open_id")
            .or_else(|| parsed.pointer("/operator/open_id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let action_id = parsed
            .pointer("/event/action/value/action_id")
            .or_else(|| parsed.pointer("/action/value/action_id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let choice_id = parsed
            .pointer("/event/action/value/choice_id")
            .or_else(|| parsed.pointer("/action/value/choice_id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let arguments_hash = parsed
            .pointer("/event/action/value/arguments_hash")
            .or_else(|| parsed.pointer("/action/value/arguments_hash"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        if operator_open_id.is_empty() || action_id.is_empty() || choice_id.is_empty() {
            return Err(AppError::BadRequest(
                "card callback requires operator open_id, action_id, and choice_id".to_string(),
            ));
        }

        let now = self.clock.now();
        let scope = TenantScope::tenant_only(tenant_id.to_string());
        let tid = tenant_id.to_string();
        let cid = connection_id.to_string();
        let aid = action_id.to_string();
        let oid = operator_open_id.to_string();
        let ch_id = choice_id.to_string();
        let evt_id = callback_event_id.to_string();

        enum CardActionKindResult {
            Completed(WebhookDispatchResultDto),
            InvokeAgentApproval {
                project_id: String,
                run_id: String,
                approval_id: String,
                actor_user_id: String,
                binding_id: String,
                binding_version: i64,
            },
        }

        let kind_result = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct ActionCheckRow {
                    binding_id: String,
                    binding_version: i64,
                    actor_user_id: String,
                    intervention_id: Option<String>,
                    target_ref: String,
                    action_kind: String,
                    expected_version: i64,
                    outcome: String,
                    expires_at: DateTime<Utc>,
                    cur_binding_status: String,
                    cur_binding_version: i64,
                    cur_connection_id: String,
                    cur_open_id: Option<String>,
                }

                let row: Option<ActionCheckRow> = sqlx::query_as(
                    "SELECT a.binding_id, a.binding_version, a.actor_user_id, a.intervention_id,
                            a.target_ref, a.action_kind, a.expected_version, a.outcome, a.expires_at,
                            b.status AS cur_binding_status, b.binding_version AS cur_binding_version,
                            b.connection_id AS cur_connection_id, b.feishu_open_id AS cur_open_id
                     FROM personal_chatops_actions a
                     JOIN personal_feishu_bots b
                       ON b.tenant_id = a.tenant_id AND b.id = a.binding_id
                     WHERE a.tenant_id = $1 AND a.id = $2
                     FOR UPDATE OF a",
                )
                .bind(&tid)
                .bind(&aid)
                .fetch_optional(&mut **tx)
                .await?;

                let Some(act) = row else {
                    return Err(AppError::NotFound);
                };

                // 严格校验操作者身份（禁止转发给他人点击）、连接与绑定版本（解绑/换绑后旧卡片立废）
                if act.cur_connection_id != cid
                    || act.cur_binding_status != "active"
                    || act.cur_binding_version != act.binding_version
                    || act.cur_open_id.as_deref() != Some(oid.as_str())
                {
                    return Err(AppError::ChatopsForbidden(
                        "card operator, binding status, or binding version is no longer valid"
                            .to_string(),
                    ));
                }

                if act.expires_at <= now || act.outcome == "expired" {
                    return Err(AppError::ChatopsActionExpired);
                }

                // 实时复核成员仍在当前租户内（角色移除后旧卡片立即失效）
                let member_alive: Option<(String,)> = sqlx::query_as(
                    "SELECT tm.user_id
                     FROM tenant_members tm
                     JOIN users u ON u.id = tm.user_id AND u.status = 'active'
                     WHERE tm.tenant_id = $1 AND tm.user_id = $2",
                )
                .bind(&tid)
                .bind(&act.actor_user_id)
                .fetch_optional(&mut **tx)
                .await?;
                if member_alive.is_none() {
                    return Err(AppError::ChatopsForbidden(
                        "user membership has been revoked".to_string(),
                    ));
                }

                // 分支 A：Agent 高危/变更 MCP 工具审批卡片（单人审批 / 双人四眼审批）
                if act.action_kind == "agent_tool_approval" {
                    if act.outcome != "pending" {
                        return Err(AppError::InterventionChanged(
                            "该飞书审批卡片动作已被处理，请勿重复点击".to_string(),
                        ));
                    }
                    if !matches!(ch_id.as_str(), "approve" | "reject") {
                        return Err(AppError::BadRequest(
                            "approval card choice_id must be 'approve' or 'reject'".to_string(),
                        ));
                    }
                    let parts: Vec<&str> = act.target_ref.split(':').collect();
                    if parts.len() != 4 || parts[0] != "agent_approval" {
                        return Err(AppError::BadRequest(
                            "invalid agent_approval target_ref".to_string(),
                        ));
                    }
                    sqlx::query(
                        "UPDATE personal_chatops_actions
                         SET outcome = 'accepted', callback_event_id = COALESCE(callback_event_id, $3)
                         WHERE tenant_id = $1 AND id = $2 AND outcome = 'pending'",
                    )
                    .bind(&tid)
                    .bind(&aid)
                    .bind(&evt_id)
                    .execute(&mut **tx)
                    .await?;

                    return Ok(CardActionKindResult::InvokeAgentApproval {
                        project_id: parts[1].to_string(),
                        run_id: parts[2].to_string(),
                        approval_id: parts[3].to_string(),
                        actor_user_id: act.actor_user_id,
                        binding_id: act.binding_id,
                        binding_version: act.binding_version,
                    });
                }

                // 分支 B：原有测试运行人工介入卡片（run_interventions）
                let Some(intv_id) = act.intervention_id else {
                    return Err(AppError::BadRequest(
                        "chatops action missing intervention reference".to_string(),
                    ));
                };

                #[derive(sqlx::FromRow)]
                struct CardIntvRow {
                    project_id: Option<String>,
                    test_run_id: Option<String>,
                    allowed_choices: Value,
                    state: String,
                    version: i64,
                }

                let intv_row: Option<CardIntvRow> = sqlx::query_as(
                    "SELECT project_id, test_run_id, allowed_choices, state, version
                     FROM run_interventions
                     WHERE tenant_id = $1 AND id = $2
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&intv_id)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(CardIntvRow {
                    project_id: Some(pid),
                    test_run_id: Some(trun_id),
                    allowed_choices,
                    state,
                    version: ver,
                }) = intv_row
                else {
                    return Err(AppError::NotFound);
                };

                // 复核用户在目标项目仍有成员身份且可访问该运行
                let has_run_access: Option<(String,)> = sqlx::query_as(
                    "SELECT tr.id
                     FROM test_runs tr
                     JOIN project_members pm
                       ON pm.tenant_id = tr.tenant_id AND pm.project_id = tr.project_id AND pm.user_id = $3
                     WHERE tr.tenant_id = $1 AND tr.project_id = $2 AND tr.id = $4
                       AND (tr.visibility_scope = 'project' OR tr.owner_user_id = $3)",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&act.actor_user_id)
                .bind(&trun_id)
                .fetch_optional(&mut **tx)
                .await?;
                if has_run_access.is_none() {
                    return Err(AppError::ChatopsForbidden(
                        "user no longer has project or run permission".to_string(),
                    ));
                }

                if state != "open" || ver != act.expected_version {
                    sqlx::query(
                        "UPDATE personal_chatops_actions
                         SET outcome = 'rejected', callback_event_id = COALESCE(callback_event_id, $3)
                         WHERE tenant_id = $1 AND id = $2",
                    )
                    .bind(&tid)
                    .bind(&aid)
                    .bind(&evt_id)
                    .execute(&mut **tx)
                    .await?;
                    return Err(AppError::InterventionChanged(
                        "intervention was already handled on another channel".to_string(),
                    ));
                }

                // 校验选择值严格在允许的选项契约内
                let choice_valid = allowed_choices
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .any(|item| item.get("choice_id").and_then(Value::as_str) == Some(ch_id.as_str()))
                    })
                    .unwrap_or(false);
                if !choice_valid {
                    return Err(AppError::BadRequest(
                        "choice_id is not in allowed_choices contract".to_string(),
                    ));
                }

                sqlx::query(
                    "UPDATE run_interventions
                     SET state = 'resolved',
                         version = version + 1,
                         resolved_choice_id = $3,
                         resolved_by = $4,
                         resolved_channel = 'feishu_personal',
                         resolved_at = $5
                     WHERE tenant_id = $1 AND id = $2 AND state = 'open' AND version = $6",
                )
                .bind(&tid)
                .bind(&intv_id)
                .bind(&ch_id)
                .bind(&act.actor_user_id)
                .bind(now)
                .bind(ver)
                .execute(&mut **tx)
                .await?;

                sqlx::query(
                    "UPDATE personal_chatops_actions
                     SET outcome = 'applied', callback_event_id = $3
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&aid)
                .bind(&evt_id)
                .execute(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: &act.actor_user_id,
                        actor_type: "user",
                        action: "run.intervention.resolved",
                        target_type: "run_intervention",
                        target_id: &intv_id,
                        detail: json!({
                            "choice_id": ch_id,
                            "channel": "feishu_personal",
                            "binding_id": act.binding_id,
                            "binding_version": act.binding_version
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(CardActionKindResult::Completed(WebhookDispatchResultDto {
                    accepted: true,
                    deduplicated: false,
                    action: "card_intervention_resolved".to_string(),
                    reply_text: Some(format!("已通过个人飞书机器人处理待办（选项：{ch_id}）。")),
                    challenge: None,
                }))
            })
        })
        .await?;

        match kind_result {
            CardActionKindResult::Completed(dto) => Ok(dto),
            CardActionKindResult::InvokeAgentApproval {
                project_id,
                run_id,
                approval_id,
                actor_user_id,
                binding_id,
                binding_version,
            } => {
                let Some(handler) = self.approval_handler.get().cloned() else {
                    return Err(AppError::Internal(anyhow::anyhow!(
                        "agent approval handler not registered"
                    )));
                };
                let note = format!(
                    "通过个人飞书机器人交互卡片审批（binding={binding_id} v{binding_version}）"
                );
                let decision_res = handler
                    .decide_from_feishu_card(
                        tenant_id,
                        &project_id,
                        &run_id,
                        &approval_id,
                        &actor_user_id,
                        choice_id,
                        &arguments_hash,
                        &note,
                    )
                    .await;

                let final_outcome = if decision_res.is_ok() {
                    "applied"
                } else {
                    "rejected"
                };
                let scope_fin = TenantScope::tenant_only(tenant_id.to_string());
                let tid_fin = tenant_id.to_string();
                let aid_fin = action_id.to_string();
                let _ = run_in_tenant_tx(&self.pool, &scope_fin, move |tx| {
                    Box::pin(async move {
                        sqlx::query(
                            "UPDATE personal_chatops_actions
                             SET outcome = $3
                             WHERE tenant_id = $1 AND id = $2",
                        )
                        .bind(&tid_fin)
                        .bind(&aid_fin)
                        .bind(final_outcome)
                        .execute(&mut **tx)
                        .await?;
                        Ok(())
                    })
                })
                .await;

                match decision_res {
                    Ok(summary) => Ok(WebhookDispatchResultDto {
                        accepted: true,
                        deduplicated: false,
                        action: format!("card_agent_approval_{}", summary.approval_status),
                        reply_text: Some(summary.reply_message),
                        challenge: None,
                    }),
                    Err(err) => Err(err),
                }
            }
        }
    }

    /// `device_agent`（真机/PC 自动化实测）完成后自动推送测试报告总结到操作者个人飞书交互卡片。
    /// - 严格校验成员仍在当前租户与项目内，且绑定处于 active；
    /// - 遵守个人通知偏好（`test_reports` 开关）；
    /// - 短事务写入 `personal_bot_outbox` 后在事务外调用飞书 OpenAPI，绝不阻塞或影响主任务状态。
    #[allow(clippy::too_many_arguments)]
    pub async fn notify_device_agent_run_finished(
        &self,
        tenant_id: &str,
        project_id: &str,
        owner_user_id: &str,
        run_id: &str,
        report_title: &str,
        acceptance_outcome: &str,
        verdict: &str,
        mode: &str,
        device_label: &str,
        executor_label: &str,
        total_steps: usize,
        passed_steps: usize,
        failed_steps: usize,
        total_duration_ms: i64,
        dossier_sha256: Option<&str>,
    ) -> Value {
        let scope = TenantScope::tenant_only(tenant_id.to_string());
        let tid = tenant_id.to_string();
        let pid = project_id.to_string();
        let uid = owner_user_id.to_string();
        let rid = run_id.to_string();
        let now = self.clock.now();

        #[derive(sqlx::FromRow)]
        struct TargetBindingRow {
            binding_id: String,
            binding_version: i64,
            feishu_open_id: Option<String>,
            preferences: Value,
            app_id: String,
            app_secret_encrypted: Option<String>,
        }

        let target_res = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let row: Option<TargetBindingRow> = sqlx::query_as(
                    "SELECT b.id AS binding_id, b.binding_version, b.feishu_open_id,
                            b.preferences, c.app_id, c.app_secret_encrypted
                     FROM personal_feishu_bots b
                     JOIN personal_feishu_connections c
                       ON c.workspace_tenant_id = b.tenant_id AND c.id = b.connection_id AND c.status = 'active'
                     JOIN tenant_members tm
                       ON tm.tenant_id = b.tenant_id AND tm.user_id = b.user_id
                     JOIN project_members pm
                       ON pm.tenant_id = b.tenant_id AND pm.project_id = $3 AND pm.user_id = b.user_id
                     JOIN users u ON u.id = b.user_id AND u.status = 'active'
                     WHERE b.tenant_id = $1 AND b.user_id = $2 AND b.status = 'active'
                     LIMIT 1",
                )
                .bind(&tid)
                .bind(&uid)
                .bind(&pid)
                .fetch_optional(&mut **tx)
                .await?;

                let Some(row) = row else {
                    return Ok(None);
                };

                let prefs: BotPreferences =
                    serde_json::from_value(row.preferences.clone()).unwrap_or_default();
                if !prefs.test_reports {
                    return Ok(Some((row, None, true)));
                }

                let outbox_id = format!("pbo_{}", ulid::Ulid::generate());
                let event_key = format!("dar_finish:{rid}");
                sqlx::query(
                    "INSERT INTO personal_bot_outbox
                        (id, tenant_id, binding_id, binding_version, event_key, notice_kind,
                         run_id, device_run_id, state, attempts, next_attempt_at)
                     VALUES ($1, $2, $3, $4, $5, 'device_agent_report', NULL, $6, 'sending', 1, $7)
                     ON CONFLICT (tenant_id, binding_id, binding_version, event_key, notice_kind) DO NOTHING",
                )
                .bind(&outbox_id)
                .bind(&tid)
                .bind(&row.binding_id)
                .bind(row.binding_version)
                .bind(&event_key)
                .bind(&rid)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                Ok(Some((row, Some(outbox_id), false)))
            })
        })
        .await;

        let Ok(Some((binding, outbox_id_opt, skipped_by_pref))) = target_res else {
            return json!({
                "state": "skipped",
                "reason": "no_active_feishu_binding"
            });
        };
        if skipped_by_pref {
            return json!({
                "state": "skipped",
                "reason": "disabled_by_user_preference"
            });
        }
        let Some(outbox_id) = outbox_id_opt else {
            return json!({ "state": "skipped", "reason": "duplicate" });
        };

        let header_template = match acceptance_outcome {
            "passed" => "green",
            "failed" => "red",
            _ => "grey",
        };
        let status_label = match acceptance_outcome {
            "passed" => "验收通过",
            "failed" => "验收未通过",
            _ => "未判定，查看报告或核对动作结果",
        };
        let mode_label = if mode == "realtime_stream" {
            "Skydive 实时流 + 混合控件树"
        } else {
            "图片 + 原生控件树"
        };
        let safe_verdict = redact_memory_secrets(verdict)
            .0
            .chars()
            .take(360)
            .collect::<String>();
        let sha_short = dossier_sha256
            .map(|s| s.chars().take(16).collect::<String>())
            .unwrap_or_else(|| "已生成".to_string());
        let duration_sec = format!("{:.1}s", (total_duration_ms as f64) / 1000.0);

        let card_json = json!({
            "config": { "wide_screen_mode": true },
            "header": {
                "template": header_template,
                "title": {
                    "tag": "plain_text",
                    "content": format!("自动化实测报告 · {status_label}")
                }
            },
            "elements": [
                {
                    "tag": "div",
                    "fields": [
                        {
                            "is_short": true,
                            "text": { "tag": "lark_md", "content": format!("**用例 / 任务**\n{report_title}") }
                        },
                        {
                            "is_short": true,
                            "text": { "tag": "lark_md", "content": format!("**执行人**\n{executor_label}") }
                        },
                        {
                            "is_short": true,
                            "text": { "tag": "lark_md", "content": format!("**目标设备**\n{device_label}") }
                        },
                        {
                            "is_short": true,
                            "text": { "tag": "lark_md", "content": format!("**执行模式**\n{mode_label}") }
                        },
                        {
                            "is_short": true,
                            "text": { "tag": "lark_md", "content": format!("**步数统计**\n共 {total_steps} 步（通过 {passed_steps} / 失败 {failed_steps}）") }
                        },
                        {
                            "is_short": true,
                            "text": { "tag": "lark_md", "content": format!("**耗时 / 档案摘要**\n{duration_sec} · `{sha_short}`") }
                        }
                    ]
                },
                { "tag": "hr" },
                {
                    "tag": "div",
                    "text": {
                        "tag": "lark_md",
                        "content": format!("**实测结论摘要**\n{safe_verdict}")
                    }
                },
                {
                    "tag": "note",
                    "elements": [
                        {
                            "tag": "plain_text",
                            "content": format!("Run ID: {run_id} · 含每步接口入参/出参、执行人及前后截图的完整档案已归档至工作台「测试运行与报告」")
                        }
                    ]
                }
            ]
        });

        let (state_final, msg_id_opt, err_code_opt) = self
            .deliver_feishu_card_to_binding(
                &binding.app_id,
                binding.app_secret_encrypted.as_deref(),
                binding.feishu_open_id.as_deref(),
                &card_json,
                "dar_card",
            )
            .await;

        self.update_outbox_delivery(
            tenant_id,
            &outbox_id,
            state_final,
            msg_id_opt.as_deref(),
            err_code_opt.as_deref(),
        )
        .await;

        json!({
            "state": state_final,
            "binding_id": binding.binding_id,
            "message_id": msg_id_opt,
            "error_code": err_code_opt,
            "dispatched_at": self.clock.now().to_rfc3339()
        })
    }

    /// `agent_ops` 高危/变更 MCP 工具审批挂起时，向有权审批且已绑定个人飞书机器人的项目成员推送交互式审批卡片。
    /// - `visibility_scope == 'private'` 时严格仅推送给 `owner_user_id`（绝不向其他项目成员泄露私有运行）；
    /// - `visibility_scope == 'project'` 时推送给所有尚未签批的活跃项目成员；
    /// - 每位接收人生成独立一次性 `personal_chatops_actions`（绑定 `binding_version`、`open_id` 与参数哈希 `arguments_hash`）。
    #[allow(clippy::too_many_arguments)]
    pub async fn notify_agent_tool_approval_pending(
        &self,
        tenant_id: &str,
        project_id: &str,
        run_id: &str,
        approval_id: &str,
        agent_name: &str,
        owner_user_id: &str,
        visibility_scope: &str,
        mcp_server_name: &str,
        tool_name: &str,
        policy: &str,
        required_approvals: i32,
        approved_count: usize,
        already_voted_user_ids: &[String],
        arguments_json: &Value,
        arguments_hash: &str,
    ) -> Value {
        let scope = TenantScope::tenant_only(tenant_id.to_string());
        let tid = tenant_id.to_string();
        let pid = project_id.to_string();
        let rid = run_id.to_string();
        let apid = approval_id.to_string();
        let owner_uid = owner_user_id.to_string();
        let is_private = visibility_scope == "private";
        let voted = already_voted_user_ids.to_vec();
        let now = self.clock.now();
        let expires_at = now + Duration::minutes(30);
        let target_ref = format!("agent_approval:{project_id}:{run_id}:{approval_id}");

        #[derive(sqlx::FromRow)]
        struct EligibleRecipientRow {
            user_id: String,
            binding_id: String,
            binding_version: i64,
            feishu_open_id: Option<String>,
            preferences: Value,
            app_id: String,
            app_secret_encrypted: Option<String>,
        }

        struct PreparedDispatch {
            user_id: String,
            binding_id: String,
            chatops_action_id: String,
            outbox_id: String,
            app_id: String,
            app_secret_encrypted: Option<String>,
            feishu_open_id: Option<String>,
        }

        let prepared_res: Result<Vec<PreparedDispatch>, AppError> =
            run_in_tenant_tx(&self.pool, &scope, move |tx| {
                Box::pin(async move {
                    let rows: Vec<EligibleRecipientRow> = if is_private {
                        sqlx::query_as(
                            "SELECT b.user_id, b.id AS binding_id, b.binding_version, b.feishu_open_id,
                                    b.preferences, c.app_id, c.app_secret_encrypted
                             FROM personal_feishu_bots b
                             JOIN personal_feishu_connections c
                               ON c.workspace_tenant_id = b.tenant_id AND c.id = b.connection_id AND c.status = 'active'
                             JOIN tenant_members tm
                               ON tm.tenant_id = b.tenant_id AND tm.user_id = b.user_id
                             JOIN project_members pm
                               ON pm.tenant_id = b.tenant_id AND pm.project_id = $2 AND pm.user_id = b.user_id
                             JOIN users u ON u.id = b.user_id AND u.status = 'active'
                             WHERE b.tenant_id = $1 AND b.user_id = $3 AND b.status = 'active'",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .bind(&owner_uid)
                        .fetch_all(&mut **tx)
                        .await?
                    } else {
                        sqlx::query_as(
                            "SELECT b.user_id, b.id AS binding_id, b.binding_version, b.feishu_open_id,
                                    b.preferences, c.app_id, c.app_secret_encrypted
                             FROM personal_feishu_bots b
                             JOIN personal_feishu_connections c
                               ON c.workspace_tenant_id = b.tenant_id AND c.id = b.connection_id AND c.status = 'active'
                             JOIN tenant_members tm
                               ON tm.tenant_id = b.tenant_id AND tm.user_id = b.user_id
                             JOIN project_members pm
                               ON pm.tenant_id = b.tenant_id AND pm.project_id = $2 AND pm.user_id = b.user_id
                             JOIN users u ON u.id = b.user_id AND u.status = 'active'
                             WHERE b.tenant_id = $1 AND b.status = 'active'",
                        )
                        .bind(&tid)
                        .bind(&pid)
                        .fetch_all(&mut **tx)
                        .await?
                    };

                    let mut out = Vec::new();
                    for r in rows {
                        if voted.iter().any(|v| v == &r.user_id) {
                            continue;
                        }
                        let prefs: BotPreferences =
                            serde_json::from_value(r.preferences.clone()).unwrap_or_default();
                        if !prefs.approvals {
                            continue;
                        }

                        let outbox_id = format!("pbo_{}", ulid::Ulid::generate());
                        let event_key = format!("agt_appr:{apid}:{}:v{approved_count}", r.user_id);
                        let inserted = sqlx::query(
                            "INSERT INTO personal_bot_outbox
                                (id, tenant_id, binding_id, binding_version, event_key, notice_kind,
                                 run_id, state, attempts, next_attempt_at)
                             VALUES ($1, $2, $3, $4, $5, 'agent_tool_approval', $6, 'sending', 1, $7)
                             ON CONFLICT (tenant_id, binding_id, binding_version, event_key, notice_kind) DO NOTHING",
                        )
                        .bind(&outbox_id)
                        .bind(&tid)
                        .bind(&r.binding_id)
                        .bind(r.binding_version)
                        .bind(&event_key)
                        .bind(&rid)
                        .bind(now)
                        .execute(&mut **tx)
                        .await?;
                        if inserted.rows_affected() == 0 {
                            continue;
                        }

                        let act_id = format!("act_{}", ulid::Ulid::generate());
                        sqlx::query(
                            "INSERT INTO personal_chatops_actions
                                (id, tenant_id, binding_id, binding_version, actor_user_id,
                                 intervention_id, target_ref, expected_version, action_kind,
                                 outcome, expires_at)
                             VALUES ($1, $2, $3, $4, $5, NULL, $6, $7, 'agent_tool_approval', 'pending', $8)",
                        )
                        .bind(&act_id)
                        .bind(&tid)
                        .bind(&r.binding_id)
                        .bind(r.binding_version)
                        .bind(&r.user_id)
                        .bind(&target_ref)
                        .bind(approved_count as i64)
                        .bind(expires_at)
                        .execute(&mut **tx)
                        .await?;

                        out.push(PreparedDispatch {
                            user_id: r.user_id,
                            binding_id: r.binding_id,
                            chatops_action_id: act_id,
                            outbox_id,
                            app_id: r.app_id,
                            app_secret_encrypted: r.app_secret_encrypted,
                            feishu_open_id: r.feishu_open_id,
                        });
                    }
                    Ok(out)
                })
            })
            .await;

        let Ok(prepared) = prepared_res else {
            return json!({ "dispatched_count": 0, "delivered_count": 0, "recipients": [] });
        };

        let is_four_eyes = policy == "critical_four_eyes" || required_approvals >= 2;
        let header_title = if is_four_eyes {
            format!("高危 MCP 工具四眼审批（{approved_count}/{required_approvals}）")
        } else {
            format!("变更 MCP 工具单人审批（{approved_count}/{required_approvals}）")
        };
        let safe_args = redact_memory_secrets(
            &serde_json::to_string_pretty(arguments_json).unwrap_or_else(|_| "{}".to_string()),
        )
        .0
        .chars()
        .take(360)
        .collect::<String>();
        let hash_short: String = arguments_hash.chars().take(16).collect();
        let private_hint = if is_four_eyes && is_private {
            "\n> ⚠️ 当前运行为**仅本人私有**，四眼审批要求第 2 位项目成员复核；请在工作台将该运行切换为「项目共享」后自动通知第二位复核人。"
        } else {
            ""
        };

        let mut delivered_count = 0usize;
        let mut recipient_records = Vec::new();
        for item in &prepared {
            let card_json = json!({
                "config": { "wide_screen_mode": true },
                "header": {
                    "template": if is_four_eyes { "red" } else { "orange" },
                    "title": {
                        "tag": "plain_text",
                        "content": header_title
                    }
                },
                "elements": [
                    {
                        "tag": "div",
                        "fields": [
                            {
                                "is_short": true,
                                "text": { "tag": "lark_md", "content": format!("**Agent 智能体**\n{agent_name}") }
                            },
                            {
                                "is_short": true,
                                "text": { "tag": "lark_md", "content": format!("**受控 MCP 工具**\n`{mcp_server_name}.{tool_name}`") }
                            },
                            {
                                "is_short": true,
                                "text": { "tag": "lark_md", "content": format!("**安全策略**\n{}", if is_four_eyes { "高危需双人复核 (Four-Eyes)" } else { "变更需单人确认" }) }
                            },
                            {
                                "is_short": true,
                                "text": { "tag": "lark_md", "content": format!("**参数防篡改哈希**\n`sha256:{hash_short}`") }
                            }
                        ]
                    },
                    {
                        "tag": "div",
                        "text": {
                            "tag": "lark_md",
                            "content": format!("**调用入参（已脱敏）**\n```json\n{safe_args}\n```{private_hint}")
                        }
                    },
                    { "tag": "hr" },
                    {
                        "tag": "action",
                        "actions": [
                            {
                                "tag": "button",
                                "type": "primary",
                                "text": { "tag": "plain_text", "content": "同意执行" },
                                "value": {
                                    "action_id": item.chatops_action_id,
                                    "choice_id": "approve",
                                    "arguments_hash": arguments_hash
                                }
                            },
                            {
                                "tag": "button",
                                "type": "danger",
                                "text": { "tag": "plain_text", "content": "拒绝调用" },
                                "value": {
                                    "action_id": item.chatops_action_id,
                                    "choice_id": "reject",
                                    "arguments_hash": arguments_hash
                                }
                            }
                        ]
                    },
                    {
                        "tag": "note",
                        "elements": [
                            {
                                "tag": "plain_text",
                                "content": format!("Run ID: {run_id} · Approval ID: {approval_id} · 仅限本人点击，30 分钟内有效，参数变更旧审批自动失效")
                            }
                        ]
                    }
                ]
            });

            let (state_final, msg_id_opt, err_code_opt) = self
                .deliver_feishu_card_to_binding(
                    &item.app_id,
                    item.app_secret_encrypted.as_deref(),
                    item.feishu_open_id.as_deref(),
                    &card_json,
                    "appr_card",
                )
                .await;

            self.update_outbox_delivery(
                tenant_id,
                &item.outbox_id,
                state_final,
                msg_id_opt.as_deref(),
                err_code_opt.as_deref(),
            )
            .await;

            if state_final == "sent" {
                delivered_count += 1;
            }
            recipient_records.push(json!({
                "user_id": item.user_id,
                "binding_id": item.binding_id,
                "chatops_action_id": item.chatops_action_id,
                "state": state_final,
                "message_id": msg_id_opt,
                "error_code": err_code_opt
            }));
        }

        json!({
            "dispatched_count": prepared.len(),
            "delivered_count": delivered_count,
            "recipients": recipient_records
        })
    }

    async fn deliver_feishu_card_to_binding(
        &self,
        app_id: &str,
        app_secret_encrypted: Option<&str>,
        feishu_open_id: Option<&str>,
        card_json: &Value,
        stub_prefix: &str,
    ) -> (&'static str, Option<String>, Option<String>) {
        let Some(open_id) = feishu_open_id.filter(|s| !s.trim().is_empty()) else {
            return ("skipped", None, Some("MISSING_OPEN_ID".to_string()));
        };
        let Some(enc) = app_secret_encrypted.filter(|s| !s.trim().is_empty()) else {
            return ("failed", None, Some("MISSING_APP_SECRET".to_string()));
        };
        let Ok(app_secret) = self.cipher.decrypt(enc) else {
            return ("failed", None, Some("SECRET_DECRYPT_FAILED".to_string()));
        };
        if self.config.feishu_connector_mode == crate::config::ConnectorMode::Stub
            || app_id.starts_with("cli_stub")
            || app_secret.starts_with("sec_stub")
        {
            return (
                "sent",
                Some(format!("{stub_prefix}_stub_{}", ulid::Ulid::generate())),
                None,
            );
        }
        let live_cfg = FeishuLiveConfig {
            api_base: self.config.feishu_api_base.clone(),
            app_id: app_id.to_string(),
            app_secret,
            mindnote_template_token: None,
        };
        match send_feishu_p2p_card(&live_cfg, open_id, card_json).await {
            Ok(msg_id) => ("sent", Some(msg_id), None),
            Err(code) => ("failed", None, Some(code)),
        }
    }

    async fn update_outbox_delivery(
        &self,
        tenant_id: &str,
        outbox_id: &str,
        state: &str,
        message_id: Option<&str>,
        error_code: Option<&str>,
    ) {
        let scope = TenantScope::tenant_only(tenant_id.to_string());
        let tid = tenant_id.to_string();
        let oid = outbox_id.to_string();
        let st = state.to_string();
        let mid = message_id.map(str::to_string);
        let err = error_code.map(str::to_string);
        let _ = run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "UPDATE personal_bot_outbox
                     SET state = $3, message_id = $4, last_error_code = $5
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(&tid)
                .bind(&oid)
                .bind(&st)
                .bind(&mid)
                .bind(&err)
                .execute(&mut **tx)
                .await?;
                Ok(())
            })
        })
        .await;
    }

    /// `GET /api/v1/runs/me`：按当前用户有权访问的项目与私有归属过滤本人任务（绝不暴露他人私有运行）。
    pub async fn list_my_runs(
        &self,
        actor: &ActorContext,
        tenant_id: &str,
    ) -> Result<Vec<MyRunItemDto>, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let membership = self.authz.authorize_tenant(actor, tenant_id).await?;
        self.query_visible_runs_for_user(&membership.tenant_id, &user.user_id)
            .await
    }

    /// 创建运行待处理事项并在同一事务写入个人飞书通知出箱与卡片动作引用（仅通知有权且绑定的指派人）。
    pub async fn create_intervention(
        &self,
        actor: &ActorContext,
        project_id: &str,
        test_run_id: &str,
        req: CreateInterventionRequest,
    ) -> Result<RunInterventionDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRun)?;

        if req.occurrence_key.trim().is_empty()
            || req.reason_code.trim().is_empty()
            || req.allowed_choices.is_empty()
        {
            return Err(AppError::BadRequest(
                "occurrence_key, reason_code, and non-empty allowed_choices are required"
                    .to_string(),
            ));
        }

        let choices_json = json!(req
            .allowed_choices
            .iter()
            .map(|c| json!({ "choice_id": c.choice_id, "label": c.label }))
            .collect::<Vec<_>>());
        let now = self.clock.now();
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let trun_id = test_run_id.to_string();
        let occ = req.occurrence_key.trim().to_string();
        let reason_code = req.reason_code.trim().to_string();
        let summary = req.prompt_summary.trim().to_string();
        let explicit_assignee = req.assignee_user_id.clone();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let run_row: Option<(Option<String>, String)> = sqlx::query_as(
                    "SELECT owner_user_id, visibility_scope
                     FROM test_runs
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&trun_id)
                .fetch_optional(&mut **tx)
                .await?;

                let Some((owner_id, vis)) = run_row else {
                    return Err(AppError::NotFound);
                };
                if vis == "private" && owner_id.as_deref() != Some(uid.as_str()) {
                    return Err(AppError::NotFound);
                }

                // 决定指派人：私有运行仅允许指派给本人；共享运行校验指派人具备项目成员身份
                let assignee = explicit_assignee.or(owner_id);
                if let Some(ref target_uid) = assignee {
                    if vis == "private" && target_uid != &uid {
                        return Err(AppError::Forbidden(
                            "cannot assign private run intervention to another user".to_string(),
                        ));
                    }
                    let is_member: Option<(String,)> = sqlx::query_as(
                        "SELECT user_id FROM project_members
                         WHERE tenant_id = $1 AND project_id = $2 AND user_id = $3",
                    )
                    .bind(&tid)
                    .bind(&pid)
                    .bind(target_uid)
                    .fetch_optional(&mut **tx)
                    .await?;
                    if is_member.is_none() {
                        return Err(AppError::Forbidden(
                            "assignee is not a member of target project".to_string(),
                        ));
                    }
                }

                let intv_id = format!("intv_{}", ulid::Ulid::generate());
                sqlx::query(
                    "INSERT INTO run_interventions
                        (id, tenant_id, project_id, test_run_id, occurrence_key, assignee_user_id,
                         reason_code, prompt_summary, allowed_choices, state, version, created_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'open', 1, $10)",
                )
                .bind(&intv_id)
                .bind(&tid)
                .bind(&pid)
                .bind(&trun_id)
                .bind(&occ)
                .bind(&assignee)
                .bind(&reason_code)
                .bind(&summary)
                .bind(&choices_json)
                .bind(now)
                .execute(&mut **tx)
                .await?;

                // 同事务写入通知出箱与卡片动作引用（仅对有效绑定且开启阻塞提醒的指派人）
                let mut chatops_action_id = None;
                if let Some(ref target_uid) = assignee {
                    let bot_row: Option<(String, i64, Value)> = sqlx::query_as(
                        "SELECT id, binding_version, preferences
                         FROM personal_feishu_bots
                         WHERE tenant_id = $1 AND user_id = $2 AND status = 'active'",
                    )
                    .bind(&tid)
                    .bind(target_uid)
                    .fetch_optional(&mut **tx)
                    .await?;

                    if let Some((binding_id, binding_ver, prefs_val)) = bot_row {
                        let prefs: BotPreferences =
                            serde_json::from_value(prefs_val).unwrap_or_default();
                        if prefs.blocked {
                            let act_id = format!("pca_{}", ulid::Ulid::generate());
                            let expires_at = now + Duration::hours(2);
                            sqlx::query(
                                "INSERT INTO personal_chatops_actions
                                    (id, tenant_id, binding_id, binding_version, actor_user_id,
                                     intervention_id, target_ref, expected_version, action_kind,
                                     outcome, expires_at, created_at)
                                 VALUES ($1, $2, $3, $4, $5, $6, $7, 1, 'resolve_intervention',
                                         'pending', $8, $9)",
                            )
                            .bind(&act_id)
                            .bind(&tid)
                            .bind(&binding_id)
                            .bind(binding_ver)
                            .bind(target_uid)
                            .bind(&intv_id)
                            .bind(&trun_id)
                            .bind(expires_at)
                            .bind(now)
                            .execute(&mut **tx)
                            .await?;

                            sqlx::query(
                                "INSERT INTO personal_bot_outbox
                                    (id, tenant_id, binding_id, binding_version, event_key,
                                     notice_kind, intervention_id, state, attempts, payload,
                                     created_at, updated_at)
                                 VALUES ($1, $2, $3, $4, $5, 'blocked', $6, 'pending', 0, $7, $8, $8)
                                 ON CONFLICT (tenant_id, binding_id, binding_version, event_key, notice_kind)
                                 DO NOTHING",
                            )
                            .bind(format!("pbo_{}", ulid::Ulid::generate()))
                            .bind(&tid)
                            .bind(&binding_id)
                            .bind(binding_ver)
                            .bind(format!("intv:{intv_id}"))
                            .bind(&intv_id)
                            .bind(json!({
                                "intervention_id": intv_id,
                                "action_id": act_id,
                                "reason_code": reason_code
                            }))
                            .bind(now)
                            .execute(&mut **tx)
                            .await?;

                            chatops_action_id = Some(act_id);
                        }
                    }
                }

                Ok(RunInterventionDto {
                    etag: format_intervention_etag(&intv_id, 1),
                    id: intv_id,
                    project_id: pid,
                    test_run_id: trun_id,
                    occurrence_key: occ,
                    assignee_user_id: assignee,
                    reason_code,
                    prompt_summary: summary,
                    allowed_choices: choices_json,
                    state: "open".to_string(),
                    version: 1,
                    resolved_choice_id: None,
                    resolved_channel: None,
                    created_at: now,
                    resolved_at: None,
                    chatops_action_id,
                })
            })
        })
        .await
    }

    pub async fn list_interventions(
        &self,
        actor: &ActorContext,
        project_id: &str,
        test_run_id: &str,
    ) -> Result<Vec<RunInterventionDto>, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRead)?;

        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let trun_id = test_run_id.to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let run_vis: Option<(Option<String>, String)> = sqlx::query_as(
                    "SELECT owner_user_id, visibility_scope
                     FROM test_runs
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&trun_id)
                .fetch_optional(&mut **tx)
                .await?;
                let Some((owner_id, vis)) = run_vis else {
                    return Err(AppError::NotFound);
                };
                if vis == "private" && owner_id.as_deref() != Some(uid.as_str()) {
                    return Err(AppError::NotFound);
                }

                #[derive(sqlx::FromRow)]
                struct Row {
                    id: String,
                    project_id: String,
                    test_run_id: String,
                    occurrence_key: String,
                    assignee_user_id: Option<String>,
                    reason_code: String,
                    prompt_summary: String,
                    allowed_choices: Value,
                    state: String,
                    version: i64,
                    resolved_choice_id: Option<String>,
                    resolved_channel: Option<String>,
                    created_at: DateTime<Utc>,
                    resolved_at: Option<DateTime<Utc>>,
                }
                let rows: Vec<Row> = sqlx::query_as(
                    "SELECT id, project_id, test_run_id, occurrence_key, assignee_user_id,
                            reason_code, prompt_summary, allowed_choices, state, version,
                            resolved_choice_id, resolved_channel, created_at, resolved_at
                     FROM run_interventions
                     WHERE tenant_id = $1 AND project_id = $2 AND test_run_id = $3
                     ORDER BY created_at DESC",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&trun_id)
                .fetch_all(&mut **tx)
                .await?;

                Ok(rows
                    .into_iter()
                    .map(|r| RunInterventionDto {
                        etag: format_intervention_etag(&r.id, r.version),
                        id: r.id,
                        project_id: r.project_id,
                        test_run_id: r.test_run_id,
                        occurrence_key: r.occurrence_key,
                        assignee_user_id: r.assignee_user_id,
                        reason_code: r.reason_code,
                        prompt_summary: r.prompt_summary,
                        allowed_choices: r.allowed_choices,
                        state: r.state,
                        version: r.version,
                        resolved_choice_id: r.resolved_choice_id,
                        resolved_channel: r.resolved_channel,
                        created_at: r.created_at,
                        resolved_at: r.resolved_at,
                        chatops_action_id: None,
                    })
                    .collect())
            })
        })
        .await
    }

    /// Web/桌面入口处理运行待办（与飞书卡片共用原子认领与版本锁，任一端处理后另一端返回 409 INTERVENTION_CHANGED）。
    pub async fn resolve_intervention_via_web(
        &self,
        actor: &ActorContext,
        project_id: &str,
        test_run_id: &str,
        intervention_id: &str,
        if_match: &str,
        choice_id: &str,
    ) -> Result<RunInterventionDto, AppError> {
        let user = actor
            .as_user()
            .ok_or_else(|| AppError::Forbidden("user identity required".to_string()))?;
        let authz = self.authz.authorize_project(actor, project_id).await?;
        authz.require_action(PermissionKey::TestRun)?;

        let (expected_id, expected_ver) = parse_intervention_etag(if_match).ok_or_else(|| {
            AppError::PreconditionRequired("valid If-Match ETag required".to_string())
        })?;
        if expected_id != intervention_id {
            return Err(AppError::PreconditionFailed);
        }

        let now = self.clock.now();
        let scope = TenantScope::with_project(authz.tenant_id.clone(), authz.project_id.clone());
        let tid = authz.tenant_id;
        let pid = authz.project_id;
        let uid = user.user_id.clone();
        let trun_id = test_run_id.to_string();
        let iid = intervention_id.to_string();
        let ch = choice_id.trim().to_string();

        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                let run_vis: Option<(Option<String>, String)> = sqlx::query_as(
                    "SELECT owner_user_id, visibility_scope
                     FROM test_runs
                     WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&trun_id)
                .fetch_optional(&mut **tx)
                .await?;
                let Some((owner_id, vis)) = run_vis else {
                    return Err(AppError::NotFound);
                };
                if vis == "private" && owner_id.as_deref() != Some(uid.as_str()) {
                    return Err(AppError::NotFound);
                }

                #[derive(sqlx::FromRow)]
                struct Row {
                    occurrence_key: String,
                    assignee_user_id: Option<String>,
                    reason_code: String,
                    prompt_summary: String,
                    allowed_choices: Value,
                    state: String,
                    version: i64,
                    created_at: DateTime<Utc>,
                }
                let row: Option<Row> = sqlx::query_as(
                    "SELECT occurrence_key, assignee_user_id, reason_code, prompt_summary,
                            allowed_choices, state, version, created_at
                     FROM run_interventions
                     WHERE tenant_id = $1 AND project_id = $2 AND test_run_id = $3 AND id = $4
                     FOR UPDATE",
                )
                .bind(&tid)
                .bind(&pid)
                .bind(&trun_id)
                .bind(&iid)
                .fetch_optional(&mut **tx)
                .await?;

                let Some(intv) = row else {
                    return Err(AppError::NotFound);
                };
                if intv.state != "open" || intv.version != expected_ver {
                    return Err(AppError::InterventionChanged(
                        "intervention state or version has already changed".to_string(),
                    ));
                }

                let choice_valid = intv
                    .allowed_choices
                    .as_array()
                    .map(|arr| {
                        arr.iter().any(|item| {
                            item.get("choice_id").and_then(Value::as_str) == Some(ch.as_str())
                        })
                    })
                    .unwrap_or(false);
                if !choice_valid {
                    return Err(AppError::BadRequest(
                        "choice_id is not in allowed_choices".to_string(),
                    ));
                }

                let next_ver = intv.version + 1;
                sqlx::query(
                    "UPDATE run_interventions
                     SET state = 'resolved',
                         version = $3,
                         resolved_choice_id = $4,
                         resolved_by = $5,
                         resolved_channel = 'web',
                         resolved_at = $6
                     WHERE tenant_id = $1 AND id = $2 AND state = 'open' AND version = $7",
                )
                .bind(&tid)
                .bind(&iid)
                .bind(next_ver)
                .bind(&ch)
                .bind(&uid)
                .bind(now)
                .bind(expected_ver)
                .execute(&mut **tx)
                .await?;

                sqlx::query(
                    "UPDATE personal_chatops_actions
                     SET outcome = 'expired'
                     WHERE tenant_id = $1 AND intervention_id = $2 AND outcome = 'pending'",
                )
                .bind(&tid)
                .bind(&iid)
                .execute(&mut **tx)
                .await?;

                append_audit_log(
                    tx,
                    NewAuditEntry {
                        tenant_id: &tid,
                        project_id: Some(&pid),
                        actor_id: &uid,
                        actor_type: "user",
                        action: "run.intervention.resolved",
                        target_type: "run_intervention",
                        target_id: &iid,
                        detail: json!({
                            "choice_id": ch,
                            "channel": "web"
                        }),
                        client_ip: None,
                    },
                )
                .await?;

                Ok(RunInterventionDto {
                    etag: format_intervention_etag(&iid, next_ver),
                    id: iid,
                    project_id: pid,
                    test_run_id: trun_id,
                    occurrence_key: intv.occurrence_key,
                    assignee_user_id: intv.assignee_user_id,
                    reason_code: intv.reason_code,
                    prompt_summary: intv.prompt_summary,
                    allowed_choices: intv.allowed_choices,
                    state: "resolved".to_string(),
                    version: next_ver,
                    resolved_choice_id: Some(ch),
                    resolved_channel: Some("web".to_string()),
                    created_at: intv.created_at,
                    resolved_at: Some(now),
                    chatops_action_id: None,
                })
            })
        })
        .await
    }

    async fn query_visible_runs_for_user(
        &self,
        tenant_id: &str,
        user_id: &str,
    ) -> Result<Vec<MyRunItemDto>, AppError> {
        let scope = TenantScope::tenant_only(tenant_id.to_string());
        let tid = tenant_id.to_string();
        let uid = user_id.to_string();
        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct Row {
                    id: String,
                    project_id: String,
                    name: String,
                    visibility_scope: String,
                    status: String,
                    summary_metrics: Value,
                    created_at: DateTime<Utc>,
                }
                let rows: Vec<Row> = sqlx::query_as(
                    "SELECT * FROM (
                        SELECT tr.id, tr.project_id, tr.name, tr.visibility_scope, tr.status,
                               tr.summary_metrics, tr.created_at
                        FROM test_runs tr
                        JOIN project_members pm
                          ON pm.tenant_id = tr.tenant_id
                         AND pm.project_id = tr.project_id
                         AND pm.user_id = $2
                        WHERE tr.tenant_id = $1
                          AND (tr.visibility_scope = 'project' OR tr.owner_user_id = $2)
                        UNION ALL
                        SELECT dar.id, dar.project_id,
                               COALESCE(dar.test_case_title, left(dar.goal, 60)) AS name,
                               dar.visibility_scope, dar.status,
                               jsonb_build_object(
                                   'mode', dar.mode,
                                   'agent_name', dar.agent_name,
                                   'verdict', dar.verdict
                               ) AS summary_metrics,
                               dar.created_at
                        FROM device_agent_runs dar
                        JOIN project_members pm
                          ON pm.tenant_id = dar.tenant_id
                         AND pm.project_id = dar.project_id
                         AND pm.user_id = $2
                        WHERE dar.tenant_id = $1
                          AND (dar.visibility_scope = 'project' OR dar.owner_user_id = $2)
                     ) combined
                     ORDER BY created_at DESC
                     LIMIT 30",
                )
                .bind(&tid)
                .bind(&uid)
                .fetch_all(&mut **tx)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| MyRunItemDto {
                        test_run_id: r.id,
                        project_id: r.project_id,
                        name: r.name,
                        visibility_scope: r.visibility_scope,
                        status: r.status,
                        summary_metrics: r.summary_metrics,
                        created_at: r.created_at,
                    })
                    .collect())
            })
        })
        .await
    }

    async fn query_single_visible_run_for_user(
        &self,
        tenant_id: &str,
        user_id: &str,
        run_id: &str,
    ) -> Result<Option<MyRunItemDto>, AppError> {
        let scope = TenantScope::tenant_only(tenant_id.to_string());
        let tid = tenant_id.to_string();
        let uid = user_id.to_string();
        let rid = run_id.to_string();
        run_in_tenant_tx(&self.pool, &scope, move |tx| {
            Box::pin(async move {
                #[derive(sqlx::FromRow)]
                struct Row {
                    id: String,
                    project_id: String,
                    name: String,
                    visibility_scope: String,
                    status: String,
                    summary_metrics: Value,
                    created_at: DateTime<Utc>,
                }
                let row: Option<Row> = sqlx::query_as(
                    "SELECT * FROM (
                        SELECT tr.id, tr.project_id, tr.name, tr.visibility_scope, tr.status,
                               tr.summary_metrics, tr.created_at
                        FROM test_runs tr
                        JOIN project_members pm
                          ON pm.tenant_id = tr.tenant_id
                         AND pm.project_id = tr.project_id
                         AND pm.user_id = $2
                        WHERE tr.tenant_id = $1 AND tr.id = $3
                          AND (tr.visibility_scope = 'project' OR tr.owner_user_id = $2)
                        UNION ALL
                        SELECT dar.id, dar.project_id,
                               COALESCE(dar.test_case_title, left(dar.goal, 60)) AS name,
                               dar.visibility_scope, dar.status,
                               jsonb_build_object(
                                   'mode', dar.mode,
                                   'agent_name', dar.agent_name,
                                   'verdict', dar.verdict
                               ) AS summary_metrics,
                               dar.created_at
                        FROM device_agent_runs dar
                        JOIN project_members pm
                          ON pm.tenant_id = dar.tenant_id
                         AND pm.project_id = dar.project_id
                         AND pm.user_id = $2
                        WHERE dar.tenant_id = $1 AND dar.id = $3
                          AND (dar.visibility_scope = 'project' OR dar.owner_user_id = $2)
                     ) combined
                     LIMIT 1",
                )
                .bind(&tid)
                .bind(&uid)
                .bind(&rid)
                .fetch_optional(&mut **tx)
                .await?;
                Ok(row.map(|r| MyRunItemDto {
                    test_run_id: r.id,
                    project_id: r.project_id,
                    name: r.name,
                    visibility_scope: r.visibility_scope,
                    status: r.status,
                    summary_metrics: r.summary_metrics,
                    created_at: r.created_at,
                }))
            })
        })
        .await
    }
}

fn mask_open_id(raw: &str) -> String {
    if raw.len() <= 8 {
        return "***".to_string();
    }
    format!("{}***{}", &raw[..4], &raw[raw.len() - 4..])
}

async fn detect_feishu_tenant_key(auth: &FeishuAuthClient) -> Option<String> {
    let token = auth.tenant_access_token().await.ok()?;
    let url = format!("{}/open-apis/im/v1/chats?page_size=5", auth.api_base());
    let resp = auth.http().get(&url).bearer_auth(&token).send().await.ok()?;
    let body: Value = resp.json().await.ok()?;
    body.pointer("/data/items/0/tenant_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

async fn send_feishu_p2p_text(
    cfg: &FeishuLiveConfig,
    open_id: &str,
    text: &str,
) -> Result<String, String> {
    let auth = FeishuAuthClient::new(cfg).map_err(|_| "FEISHU_CLIENT_INIT_ERROR".to_string())?;
    let token = auth
        .tenant_access_token()
        .await
        .map_err(|_| "FEISHU_AUTH_FAILED".to_string())?;
    let url = format!(
        "{}/open-apis/im/v1/messages?receive_id_type=open_id",
        auth.api_base()
    );
    let content = serde_json::to_string(&json!({ "text": text })).unwrap_or_default();
    let resp = auth
        .http()
        .post(&url)
        .bearer_auth(&token)
        .json(&json!({
            "receive_id": open_id,
            "msg_type": "text",
            "content": content
        }))
        .send()
        .await
        .map_err(|_| "FEISHU_NETWORK_ERROR".to_string())?;

    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|_| "FEISHU_INVALID_RESPONSE".to_string())?;
    let code = body.get("code").and_then(Value::as_i64).unwrap_or(-1);
    if !status.is_success() || code != 0 {
        warn!(
            http_status = status.as_u16(),
            feishu_code = code,
            "feishu im send rejected"
        );
        return Err(format!("FEISHU_IM_CODE_{code}"));
    }
    Ok(body
        .pointer("/data/message_id")
        .and_then(Value::as_str)
        .unwrap_or("msg_ok")
        .to_string())
}

async fn send_feishu_p2p_card(
    cfg: &FeishuLiveConfig,
    open_id: &str,
    card_json: &Value,
) -> Result<String, String> {
    let auth = FeishuAuthClient::new(cfg).map_err(|_| "FEISHU_CLIENT_INIT_ERROR".to_string())?;
    let token = auth
        .tenant_access_token()
        .await
        .map_err(|_| "FEISHU_AUTH_FAILED".to_string())?;
    let url = format!(
        "{}/open-apis/im/v1/messages?receive_id_type=open_id",
        auth.api_base()
    );
    let content = serde_json::to_string(card_json).unwrap_or_else(|_| "{}".to_string());
    let resp = auth
        .http()
        .post(&url)
        .bearer_auth(&token)
        .json(&json!({
            "receive_id": open_id,
            "msg_type": "interactive",
            "content": content
        }))
        .send()
        .await
        .map_err(|_| "FEISHU_NETWORK_ERROR".to_string())?;

    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|_| "FEISHU_INVALID_RESPONSE".to_string())?;
    let code = body.get("code").and_then(Value::as_i64).unwrap_or(-1);
    if !status.is_success() || code != 0 {
        warn!(
            http_status = status.as_u16(),
            feishu_code = code,
            "feishu interactive card send rejected"
        );
        return Err(format!("FEISHU_CARD_CODE_{code}"));
    }
    Ok(body
        .pointer("/data/message_id")
        .and_then(Value::as_str)
        .unwrap_or("card_ok")
        .to_string())
}
