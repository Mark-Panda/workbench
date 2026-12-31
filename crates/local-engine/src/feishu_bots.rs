use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tokio::sync::{broadcast, watch, RwLock};
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

use crate::crypto::SecretCipher;
use crate::error::{EngineError, EngineResult};
use crate::EngineEvent;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuBotConnStatusDto {
    pub bot_id: String,
    pub state: String, // "stopped" | "connecting" | "connected" | "error"
    pub endpoint_host: Option<String>,
    pub last_connected_at: Option<String>,
    pub last_event_at: Option<String>,
    pub events_received: u64,
    pub last_error: Option<String>,
}

impl FeishuBotConnStatusDto {
    pub fn stopped(bot_id: &str) -> Self {
        Self {
            bot_id: bot_id.to_string(),
            state: "stopped".to_string(),
            endpoint_host: None,
            last_connected_at: None,
            last_event_at: None,
            events_received: 0,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuBotDto {
    pub id: String,
    pub name: String,
    pub description: String,
    pub app_id: String,
    pub app_secret_present: bool,
    pub api_base: String,
    pub bot_name: Option<String>,
    pub bot_open_id: Option<String>,
    /// 主动通知默认接收对象（个人 open_id 或群 chat_id；首次收到该用户飞书消息时自动捕获，亦可手动配置）
    #[serde(default)]
    pub notify_receive_id: Option<String>,
    #[serde(default = "default_notify_receive_id_type")]
    pub notify_receive_id_type: String,
    pub enabled: bool,
    /// 当前唯一绑定的 Agent 信息（1-to-1 强约束）
    pub bound_agent_id: Option<String>,
    pub bound_agent_name: Option<String>,
    pub bound_agent_category: Option<String>,
    pub connection: FeishuBotConnStatusDto,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertFeishuBotRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub app_id: String,
    /// 只写不读，更新时留空表示保留原密钥
    #[serde(default)]
    pub app_secret: Option<String>,
    #[serde(default = "default_feishu_api_base")]
    pub api_base: String,
    /// 可选：主动任务通知接收 ID（open_id 如 ou_xxx 或 chat_id 如 oc_xxx）
    #[serde(default)]
    pub notify_receive_id: Option<String>,
    /// 可选：接收 ID 类型（open_id / chat_id / user_id / email），留空自动按前缀推断
    #[serde(default)]
    pub notify_receive_id_type: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_notify_receive_id_type() -> String {
    "open_id".to_string()
}

fn normalize_notify_target(
    raw_id: Option<&str>,
    raw_type: Option<&str>,
) -> (Option<String>, String) {
    let cleaned_id = raw_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let normalized_type = match raw_type.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("chat_id") => "chat_id".to_string(),
        Some("open_id") => "open_id".to_string(),
        Some("user_id") => "user_id".to_string(),
        Some("email") => "email".to_string(),
        _ => {
            if let Some(ref id) = cleaned_id {
                if id.starts_with("oc_") {
                    "chat_id".to_string()
                } else if id.contains('@') {
                    "email".to_string()
                } else {
                    "open_id".to_string()
                }
            } else {
                "open_id".to_string()
            }
        }
    };
    (cleaned_id, normalized_type)
}

fn default_feishu_api_base() -> String {
    "https://open.feishu.cn".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuBotProbeResultDto {
    pub ok: bool,
    pub auth_ok: bool,
    pub ws_endpoint_ok: bool,
    pub bot_name: Option<String>,
    pub bot_open_id: Option<String>,
    pub ping_interval_secs: Option<u64>,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct FeishuIncomingMessage {
    pub bot_id: String,
    pub event_id: String,
    pub message_id: String,
    pub chat_id: String,
    pub chat_type: String,
    pub sender_open_id: Option<String>,
    pub text: String,
}

/// 飞书机器人收件分发器：将某个飞书机器人收到的消息路由给该机器人唯一绑定的 Agent。
#[async_trait]
pub trait FeishuAgentDispatcher: Send + Sync {
    async fn handle_feishu_message(&self, msg: FeishuIncomingMessage) -> String;
}

#[derive(Debug, Clone)]
pub struct ResolvedFeishuCredentials {
    pub bot_id: String,
    pub app_id: String,
    pub app_secret: String,
    pub api_base: String,
}

#[derive(sqlx::FromRow)]
struct BotJoinRow {
    id: String,
    name: String,
    description: String,
    app_id: String,
    app_secret_enc: String,
    api_base: String,
    bot_name: Option<String>,
    bot_open_id: Option<String>,
    notify_receive_id: Option<String>,
    notify_receive_id_type: String,
    enabled: i64,
    bound_agent_id: Option<String>,
    bound_agent_name: Option<String>,
    bound_agent_category: Option<String>,
    created_at: String,
    updated_at: String,
}

#[derive(Clone)]
pub struct FeishuBotService {
    pool: SqlitePool,
    cipher: SecretCipher,
    http: reqwest::Client,
    events: broadcast::Sender<EngineEvent>,
    statuses: Arc<RwLock<HashMap<String, FeishuBotConnStatusDto>>>,
    workers: Arc<RwLock<HashMap<String, watch::Sender<bool>>>>,
    dispatcher: Arc<OnceLock<Arc<dyn FeishuAgentDispatcher>>>,
}

impl FeishuBotService {
    pub fn new(
        pool: SqlitePool,
        cipher: SecretCipher,
        events: broadcast::Sender<EngineEvent>,
    ) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(25))
            .build()
            .expect("build feishu http client");
        Self {
            pool,
            cipher,
            http,
            events,
            statuses: Arc::new(RwLock::new(HashMap::new())),
            workers: Arc::new(RwLock::new(HashMap::new())),
            dispatcher: Arc::new(OnceLock::new()),
        }
    }

    pub fn set_dispatcher(&self, dispatcher: Arc<dyn FeishuAgentDispatcher>) {
        let _ = self.dispatcher.set(dispatcher);
    }

    pub async fn list_bots(&self) -> EngineResult<Vec<FeishuBotDto>> {
        let rows: Vec<BotJoinRow> = sqlx::query_as(
            "SELECT fb.id, fb.name, fb.description, fb.app_id, fb.app_secret_enc, fb.api_base,
                    fb.bot_name, fb.bot_open_id, fb.notify_receive_id, fb.notify_receive_id_type,
                    fb.enabled,
                    a.id AS bound_agent_id, a.name AS bound_agent_name, a.category AS bound_agent_category,
                    fb.created_at, fb.updated_at
             FROM feishu_bots fb
             LEFT JOIN agents a ON a.feishu_bot_id = fb.id
             ORDER BY fb.updated_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;

        let status_map = self.statuses.read().await;
        Ok(rows
            .into_iter()
            .map(|r| {
                let conn = status_map
                    .get(&r.id)
                    .cloned()
                    .unwrap_or_else(|| FeishuBotConnStatusDto::stopped(&r.id));
                FeishuBotDto {
                    id: r.id,
                    name: r.name,
                    description: r.description,
                    app_id: r.app_id,
                    app_secret_present: !r.app_secret_enc.is_empty(),
                    api_base: r.api_base,
                    bot_name: r.bot_name,
                    bot_open_id: r.bot_open_id,
                    notify_receive_id: r.notify_receive_id,
                    notify_receive_id_type: r.notify_receive_id_type,
                    enabled: r.enabled != 0,
                    bound_agent_id: r.bound_agent_id,
                    bound_agent_name: r.bound_agent_name,
                    bound_agent_category: r.bound_agent_category,
                    connection: conn,
                    created_at: r.created_at,
                    updated_at: r.updated_at,
                }
            })
            .collect())
    }

    pub async fn get_bot(&self, id: &str) -> EngineResult<FeishuBotDto> {
        let bots = self.list_bots().await?;
        bots.into_iter()
            .find(|b| b.id == id)
            .ok_or_else(|| EngineError::NotFound("未找到指定的飞书机器人".to_string()))
    }

    pub async fn create_bot(&self, req: UpsertFeishuBotRequest) -> EngineResult<FeishuBotDto> {
        validate_bot_req(&req, true)?;
        let secret = req
            .app_secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| EngineError::BadRequest("新建飞书机器人时必须填写 App Secret".to_string()))?;
        let secret_enc = self
            .cipher
            .encrypt(secret)
            .map_err(|e| EngineError::Internal(e.to_string()))?;

        let id = format!("fbot_{}", ulid::Ulid::generate());
        let now = Utc::now().to_rfc3339();
        let api_base = normalize_api_base(&req.api_base)?;
        let (notify_receive_id, notify_receive_id_type) = normalize_notify_target(
            req.notify_receive_id.as_deref(),
            req.notify_receive_id_type.as_deref(),
        );

        sqlx::query(
            "INSERT INTO feishu_bots
             (id, name, description, app_id, app_secret_enc, api_base, bot_name, bot_open_id,
              notify_receive_id, notify_receive_id_type, enabled, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, NULL, NULL, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(req.name.trim())
        .bind(req.description.trim())
        .bind(req.app_id.trim())
        .bind(&secret_enc)
        .bind(&api_base)
        .bind(&notify_receive_id)
        .bind(&notify_receive_id_type)
        .bind(if req.enabled { 1 } else { 0 })
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await
        .map_err(map_unique_bot_err)?;

        if req.enabled {
            let _ = self.start_bot_connection(&id).await;
        }
        self.get_bot(&id).await
    }

    pub async fn update_bot(
        &self,
        id: &str,
        req: UpsertFeishuBotRequest,
    ) -> EngineResult<FeishuBotDto> {
        validate_bot_req(&req, false)?;
        let existing_enc: Option<String> =
            sqlx::query_scalar("SELECT app_secret_enc FROM feishu_bots WHERE id = ?")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        let Some(old_enc) = existing_enc else {
            return Err(EngineError::NotFound("未找到指定的飞书机器人".to_string()));
        };

        let next_enc = match req.app_secret.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(new_secret) => self
                .cipher
                .encrypt(new_secret)
                .map_err(|e| EngineError::Internal(e.to_string()))?,
            None => old_enc,
        };
        let api_base = normalize_api_base(&req.api_base)?;
        let now = Utc::now().to_rfc3339();
        let (notify_receive_id, notify_receive_id_type) = normalize_notify_target(
            req.notify_receive_id.as_deref(),
            req.notify_receive_id_type.as_deref(),
        );

        sqlx::query(
            "UPDATE feishu_bots
             SET name = ?, description = ?, app_id = ?, app_secret_enc = ?, api_base = ?,
                 notify_receive_id = ?, notify_receive_id_type = ?, enabled = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(req.name.trim())
        .bind(req.description.trim())
        .bind(req.app_id.trim())
        .bind(&next_enc)
        .bind(&api_base)
        .bind(&notify_receive_id)
        .bind(&notify_receive_id_type)
        .bind(if req.enabled { 1 } else { 0 })
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await
        .map_err(map_unique_bot_err)?;

        if req.enabled {
            let _ = self.restart_bot_connection(id).await;
        } else {
            self.stop_bot_connection(id).await;
        }
        self.get_bot(id).await
    }

    pub async fn delete_bot(&self, id: &str) -> EngineResult<()> {
        self.stop_bot_connection(id).await;
        let res = sqlx::query("DELETE FROM feishu_bots WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(EngineError::NotFound("未找到指定的飞书机器人".to_string()));
        }
        self.statuses.write().await.remove(id);
        Ok(())
    }

    /// 从飞书机器人管理侧绑定或解绑 Agent，双向严格执行 1-to-1 唯一约束：
    /// - 一个飞书机器人只能被一个 Agent 绑定；
    /// - 每个 Agent 最多只能绑定一个飞书机器人。
    pub async fn bind_bot_to_agent(
        &self,
        bot_id: &str,
        agent_id: Option<&str>,
    ) -> EngineResult<FeishuBotDto> {
        let bot = self.get_bot(bot_id).await?;
        let target_agent = agent_id.map(str::trim).filter(|s| !s.is_empty());
        let now = Utc::now().to_rfc3339();

        let mut tx = self.pool.begin().await?;
        match target_agent {
            None => {
                // 解绑当前机器人
                sqlx::query("UPDATE agents SET feishu_bot_id = NULL, updated_at = ? WHERE feishu_bot_id = ?")
                    .bind(&now)
                    .bind(bot_id)
                    .execute(&mut *tx)
                    .await?;
            }
            Some(aid) => {
                // 检查机器人是否已被其他 Agent 绑定
                if let Some(ref cur_aid) = bot.bound_agent_id {
                    if cur_aid != aid {
                        let holder = bot.bound_agent_name.as_deref().unwrap_or(cur_aid);
                        return Err(EngineError::Conflict(format!(
                            "飞书机器人「{}」已被 Agent「{holder}」绑定，请先解绑后再绑定其他 Agent",
                            bot.name
                        )));
                    }
                }
                // 检查目标 Agent 是否存在以及是否已绑定其他机器人
                let agent_row: Option<(String, Option<String>)> =
                    sqlx::query_as("SELECT name, feishu_bot_id FROM agents WHERE id = ?")
                        .bind(aid)
                        .fetch_optional(&mut *tx)
                        .await?;
                let Some((agent_name, existing_bot_id)) = agent_row else {
                    return Err(EngineError::NotFound("指定的 Agent 不存在".to_string()));
                };
                if let Some(ref other_bot_id) = existing_bot_id {
                    if other_bot_id != bot_id {
                        let other_bot_name: Option<String> =
                            sqlx::query_scalar("SELECT name FROM feishu_bots WHERE id = ?")
                                .bind(other_bot_id)
                                .fetch_optional(&mut *tx)
                                .await?;
                        return Err(EngineError::Conflict(format!(
                            "Agent「{agent_name}」已绑定飞书机器人「{}」，每个 Agent 最多只能绑定一个飞书机器人，请先解绑",
                            other_bot_name.as_deref().unwrap_or(other_bot_id)
                        )));
                    }
                }
                sqlx::query("UPDATE agents SET feishu_bot_id = ?, updated_at = ? WHERE id = ?")
                    .bind(bot_id)
                    .bind(&now)
                    .bind(aid)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| {
                        if e.to_string().contains("UNIQUE constraint failed") {
                            EngineError::Conflict("绑定冲突：该飞书机器人已被其他 Agent 占用".to_string())
                        } else {
                            EngineError::Database(e)
                        }
                    })?;
            }
        }
        tx.commit().await?;
        let _ = self.events.send(EngineEvent::DataChanged {
            domain: "feishu_bots".to_string(),
        });
        self.get_bot(bot_id).await
    }

    pub async fn resolve_credentials(&self, bot_id: &str) -> EngineResult<ResolvedFeishuCredentials> {
        let row: Option<(String, String, String)> = sqlx::query_as(
            "SELECT app_id, app_secret_enc, api_base FROM feishu_bots WHERE id = ?",
        )
        .bind(bot_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some((app_id, enc, api_base)) = row else {
            return Err(EngineError::NotFound("未找到指定的飞书机器人".to_string()));
        };
        let app_secret = self
            .cipher
            .decrypt(&enc)
            .map_err(|_| EngineError::Internal("无法解密飞书 App Secret，请重新保存".to_string()))?;
        Ok(ResolvedFeishuCredentials {
            bot_id: bot_id.to_string(),
            app_id,
            app_secret,
            api_base,
        })
    }

    pub async fn resolve_any_credentials(&self) -> EngineResult<Option<ResolvedFeishuCredentials>> {
        let id: Option<String> = sqlx::query_scalar(
            "SELECT id FROM feishu_bots ORDER BY enabled DESC, updated_at DESC LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        match id {
            Some(bid) => Ok(Some(self.resolve_credentials(&bid).await?)),
            None => Ok(None),
        }
    }

    /// 探测飞书机器人 AppID / AppSecret 鉴权、机器人身份以及官方 WebSocket 长连接入口。
    pub async fn probe_bot(&self, bot_id: &str) -> EngineResult<FeishuBotProbeResultDto> {
        let creds = self.resolve_credentials(bot_id).await?;
        let token = match self.fetch_tenant_access_token(&creds).await {
            Ok(t) => t,
            Err(err) => {
                return Ok(FeishuBotProbeResultDto {
                    ok: false,
                    auth_ok: false,
                    ws_endpoint_ok: false,
                    bot_name: None,
                    bot_open_id: None,
                    ping_interval_secs: None,
                    detail: err,
                });
            }
        };

        let (bot_name, bot_open_id) = match self.fetch_bot_info(&creds, &token).await {
            Ok((bn, oid)) => {
                let _ = sqlx::query(
                    "UPDATE feishu_bots SET bot_name = ?, bot_open_id = ?, updated_at = ? WHERE id = ?",
                )
                .bind(&bn)
                .bind(&oid)
                .bind(Utc::now().to_rfc3339())
                .bind(bot_id)
                .execute(&self.pool)
                .await;
                (bn, oid)
            }
            Err(_) => (None, None),
        };

        let (ws_ok, ping_secs, ws_msg) = match self.probe_ws_endpoint(&creds).await {
            Ok((_url, ping)) => (
                true,
                Some(ping),
                format!("官方 WebSocket 长连接入口就绪（心跳 {ping}s，本地客户端直连，无需公网域名）"),
            ),
            Err(err) => (false, None, err),
        };

        Ok(FeishuBotProbeResultDto {
            ok: ws_ok,
            auth_ok: true,
            ws_endpoint_ok: ws_ok,
            bot_name,
            bot_open_id,
            ping_interval_secs: ping_secs,
            detail: ws_msg,
        })
    }

    /// 启动所有已启用的飞书机器人 WebSocket 长连接。
    pub async fn sync_all_connections(&self) {
        if let Ok(bots) = self.list_bots().await {
            for bot in bots {
                if bot.enabled {
                    let _ = self.start_bot_connection(&bot.id).await;
                } else {
                    self.stop_bot_connection(&bot.id).await;
                }
            }
        }
    }

    pub async fn restart_bot_connection(&self, bot_id: &str) -> EngineResult<()> {
        self.stop_bot_connection(bot_id).await;
        self.start_bot_connection(bot_id).await
    }

    pub async fn stop_bot_connection(&self, bot_id: &str) {
        if let Some(tx) = self.workers.write().await.remove(bot_id) {
            let _ = tx.send(true);
        }
        self.update_status(bot_id, |st| {
            st.state = "stopped".to_string();
        })
        .await;
    }

    pub async fn start_bot_connection(&self, bot_id: &str) -> EngineResult<()> {
        let creds = self.resolve_credentials(bot_id).await?;
        self.stop_bot_connection(bot_id).await;

        let (stop_tx, stop_rx) = watch::channel(false);
        self.workers
            .write()
            .await
            .insert(bot_id.to_string(), stop_tx);
        self.update_status(bot_id, |st| {
            st.state = "connecting".to_string();
            st.last_error = None;
        })
        .await;

        let svc = self.clone();
        let bid = bot_id.to_string();
        tokio::spawn(async move {
            svc.run_bot_ws_supervisor(bid, creds, stop_rx).await;
        });
        Ok(())
    }

    async fn run_bot_ws_supervisor(
        self,
        bot_id: String,
        creds: ResolvedFeishuCredentials,
        mut stop_rx: watch::Receiver<bool>,
    ) {
        loop {
            if *stop_rx.borrow() {
                break;
            }
            match self.run_single_ws_session(&bot_id, &creds, &mut stop_rx).await {
                Ok(()) => {
                    if *stop_rx.borrow() {
                        break;
                    }
                    warn!(bot_id = %bot_id, "feishu ws session closed; reconnecting in 5s");
                }
                Err(err) => {
                    warn!(bot_id = %bot_id, error = %err, "feishu ws session error; reconnecting in 10s");
                    self.update_status(&bot_id, |st| {
                        st.state = "error".to_string();
                        st.last_error = Some(err.clone());
                    })
                    .await;
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(10)) => {}
                        _ = stop_rx.changed() => { break; }
                    }
                    continue;
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                _ = stop_rx.changed() => { break; }
            }
        }
        self.update_status(&bot_id, |st| {
            st.state = "stopped".to_string();
        })
        .await;
    }

    async fn run_single_ws_session(
        &self,
        bot_id: &str,
        creds: &ResolvedFeishuCredentials,
        stop_rx: &mut watch::Receiver<bool>,
    ) -> Result<(), String> {
        let (ws_url, ping_secs) = self.probe_ws_endpoint(creds).await?;
        let host = ws_url
            .split("://")
            .nth(1)
            .and_then(|s| s.split('/').next())
            .unwrap_or("msg-frontier.feishu.cn")
            .to_string();
        let service_id: i32 = ws_url
            .split('?')
            .nth(1)
            .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("service_id=")))
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(0);

        let (ws_stream, _) = tokio_tungstenite::connect_async(&ws_url)
            .await
            .map_err(|e| format!("飞书 WebSocket 握手失败: {e}"))?;
        let (mut sink, mut stream) = ws_stream.split();

        self.update_status(bot_id, |st| {
            st.state = "connected".to_string();
            st.endpoint_host = Some(host.clone());
            st.last_connected_at = Some(Utc::now().to_rfc3339());
            st.last_error = None;
        })
        .await;
        info!(bot_id = %bot_id, host = %host, "feishu bot ws connected");

        let mut ping_interval = tokio::time::interval(Duration::from_secs(ping_secs));
        ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        let _ = sink.close().await;
                        break;
                    }
                }
                _ = ping_interval.tick() => {
                    let ping = Pbbp2Frame {
                        seq_id: 0,
                        log_id: 0,
                        service: service_id,
                        method: 0,
                        headers: vec![("type".to_string(), "ping".to_string())],
                        payload_encoding: String::new(),
                        payload_type: String::new(),
                        payload: Vec::new(),
                    };
                    if sink.send(Message::Binary(ping.encode().into())).await.is_err() {
                        break;
                    }
                }
                next_msg = stream.next() => {
                    let Some(Ok(msg)) = next_msg else { break; };
                    match msg {
                        Message::Binary(bytes) => {
                            let Some(frame) = Pbbp2Frame::decode(&bytes) else { continue; };
                            if frame.method == 0 {
                                debug!(bot_id = %bot_id, "feishu ws control frame");
                                continue;
                            }
                            if frame.method == 1 {
                                let msg_type = frame.header("type").unwrap_or("");
                                if msg_type == "event" {
                                    let raw = String::from_utf8_lossy(&frame.payload).to_string();
                                    if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
                                        self.update_status(bot_id, |st| {
                                            st.events_received = st.events_received.saturating_add(1);
                                            st.last_event_at = Some(Utc::now().to_rfc3339());
                                        }).await;
                                        let svc = self.clone();
                                        let creds_c = creds.clone();
                                        tokio::spawn(async move {
                                            svc.process_feishu_event(&creds_c, &parsed).await;
                                        });
                                    }
                                }
                                // 3 秒内回包 ACK 防止飞书重投
                                let ack = Pbbp2Frame {
                                    seq_id: frame.seq_id,
                                    log_id: frame.log_id,
                                    service: frame.service,
                                    method: 1,
                                    headers: frame.headers,
                                    payload_encoding: frame.payload_encoding,
                                    payload_type: frame.payload_type,
                                    payload: json!({ "code": 200 }).to_string().into_bytes(),
                                };
                                if sink.send(Message::Binary(ack.encode().into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                        Message::Ping(p) => {
                            let _ = sink.send(Message::Pong(p)).await;
                        }
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
            }
        }
        Ok(())
    }

    async fn process_feishu_event(&self, creds: &ResolvedFeishuCredentials, parsed: &Value) {
        let event_type = parsed
            .pointer("/header/event_type")
            .and_then(Value::as_str)
            .unwrap_or("");
        if event_type != "im.message.receive_v1" {
            return;
        }
        let event_id = parsed
            .pointer("/header/event_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("evt_{}", ulid::Ulid::generate()));

        // 入站事件严格去重
        let inserted = sqlx::query(
            "INSERT OR IGNORE INTO feishu_inbox_events (bot_id, event_id, received_at) VALUES (?, ?, ?)",
        )
        .bind(&creds.bot_id)
        .bind(&event_id)
        .bind(Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await
        .map(|r| r.rows_affected() > 0)
        .unwrap_or(false);
        if !inserted {
            return;
        }

        // 忽略机器人自身发出的消息，防止循环回复
        if parsed
            .pointer("/event/sender/sender_type")
            .and_then(Value::as_str)
            == Some("app")
        {
            return;
        }

        let Some(message_id) = parsed
            .pointer("/event/message/message_id")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            return;
        };
        let chat_id = parsed
            .pointer("/event/message/chat_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let chat_type = parsed
            .pointer("/event/message/chat_type")
            .and_then(Value::as_str)
            .unwrap_or("p2p")
            .to_string();
        let sender_open_id = parsed
            .pointer("/event/sender/sender_id/open_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        let raw_content = parsed
            .pointer("/event/message/content")
            .and_then(Value::as_str)
            .unwrap_or("");
        let text = extract_clean_feishu_text(raw_content);
        if text.is_empty() {
            return;
        }

        // 若该机器人尚未设置默认主动通知接收对象，自动记住当前对话用户（优先个人 open_id，群聊可后续手动调整）
        if let Some((auto_id, auto_type)) = sender_open_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|oid| (oid.to_string(), "open_id".to_string()))
            .or_else(|| {
                (!chat_id.trim().is_empty()).then(|| (chat_id.clone(), "chat_id".to_string()))
            })
        {
            if let Ok(res) = sqlx::query(
                "UPDATE feishu_bots
                 SET notify_receive_id = ?, notify_receive_id_type = ?, updated_at = ?
                 WHERE id = ? AND (notify_receive_id IS NULL OR TRIM(notify_receive_id) = '')",
            )
            .bind(&auto_id)
            .bind(&auto_type)
            .bind(Utc::now().to_rfc3339())
            .bind(&creds.bot_id)
            .execute(&self.pool)
            .await
            {
                if res.rows_affected() > 0 {
                    info!(
                        bot_id = %creds.bot_id,
                        receive_id_type = %auto_type,
                        "captured default feishu notification target from incoming user message"
                    );
                    let _ = self.events.send(EngineEvent::DataChanged {
                        domain: "feishu_bots".to_string(),
                    });
                }
            }
        }

        let reply_text = if let Some(dispatcher) = self.dispatcher.get() {
            dispatcher
                .handle_feishu_message(FeishuIncomingMessage {
                    bot_id: creds.bot_id.clone(),
                    event_id,
                    message_id: message_id.clone(),
                    chat_id: chat_id.clone(),
                    chat_type,
                    sender_open_id,
                    text,
                })
                .await
        } else {
            "客户端 Agent 分发器尚未就绪，请稍后重试。".to_string()
        };

        if let Err(err) = self.reply_feishu_message(creds, &message_id, &reply_text).await {
            warn!(bot_id = %creds.bot_id, error = %err, "failed to reply to feishu message");
        }
    }

    pub async fn fetch_tenant_access_token(
        &self,
        creds: &ResolvedFeishuCredentials,
    ) -> Result<String, String> {
        let url = format!(
            "{}/open-apis/auth/v3/tenant_access_token/internal",
            creds.api_base.trim_end_matches('/')
        );
        let resp = self
            .http
            .post(&url)
            .json(&json!({
                "app_id": creds.app_id,
                "app_secret": creds.app_secret,
            }))
            .send()
            .await
            .map_err(|e| format!("飞书鉴权网络请求失败: {e}"))?;
        let body: Value = resp
            .json()
            .await
            .map_err(|_| "飞书鉴权返回无效 JSON".to_string())?;
        let code = body.get("code").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 {
            let msg = body.get("msg").and_then(Value::as_str).unwrap_or("鉴权失败");
            return Err(format!("飞书鉴权失败 (code {code}): {msg}"));
        }
        body.get("tenant_access_token")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| "飞书未返回 tenant_access_token".to_string())
    }

    async fn fetch_bot_info(
        &self,
        creds: &ResolvedFeishuCredentials,
        token: &str,
    ) -> Result<(Option<String>, Option<String>), String> {
        let url = format!(
            "{}/open-apis/bot/v3/info",
            creds.api_base.trim_end_matches('/')
        );
        let resp = self
            .http
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let body: Value = resp.json().await.map_err(|e| e.to_string())?;
        let bot_name = body
            .pointer("/bot/app_name")
            .and_then(Value::as_str)
            .map(str::to_string);
        let bot_open_id = body
            .pointer("/bot/open_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        Ok((bot_name, bot_open_id))
    }

    async fn probe_ws_endpoint(
        &self,
        creds: &ResolvedFeishuCredentials,
    ) -> Result<(String, u64), String> {
        let url = format!(
            "{}/callback/ws/endpoint",
            creds.api_base.trim_end_matches('/')
        );
        let resp = self
            .http
            .post(&url)
            .header("locale", "zh")
            .json(&json!({
                "AppID": creds.app_id,
                "AppSecret": creds.app_secret,
            }))
            .send()
            .await
            .map_err(|e| format!("飞书长连接入口网络异常: {e}"))?;
        let body: Value = resp
            .json()
            .await
            .map_err(|_| "飞书长连接入口返回无效 JSON".to_string())?;
        let code = body.get("code").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 {
            let msg = body.get("msg").and_then(Value::as_str).unwrap_or("未开启长连接");
            return Err(format!("飞书长连接入口拒绝 (code {code}): {msg}"));
        }
        let ws_url = body
            .pointer("/data/URL")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| "飞书长连接响应缺少 URL".to_string())?;
        let ping_secs = body
            .pointer("/data/ClientConfig/PingInterval")
            .and_then(Value::as_u64)
            .unwrap_or(90)
            .clamp(15, 180);
        Ok((ws_url, ping_secs))
    }

    pub async fn reply_feishu_message(
        &self,
        creds: &ResolvedFeishuCredentials,
        message_id: &str,
        text: &str,
    ) -> Result<(), String> {
        let token = self.fetch_tenant_access_token(creds).await?;
        let url = format!(
            "{}/open-apis/im/v1/messages/{message_id}/reply",
            creds.api_base.trim_end_matches('/')
        );
        let clipped: String = text.chars().take(4000).collect();
        let content = json!({ "text": clipped }).to_string();
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&token)
            .json(&json!({
                "msg_type": "text",
                "content": content
            }))
            .send()
            .await
            .map_err(|e| format!("飞书回复请求失败: {e}"))?;
        let body: Value = resp.json().await.map_err(|e| e.to_string())?;
        let code = body.get("code").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 {
            return Err(format!(
                "飞书回复失败 (code {code}): {}",
                body.get("msg").and_then(Value::as_str).unwrap_or("")
            ));
        }
        Ok(())
    }

    /// 主动通过飞书应用机器人向指定 `receive_id`（open_id / chat_id / user_id / email）推送文本消息。
    pub async fn send_proactive_text_to_target(
        &self,
        creds: &ResolvedFeishuCredentials,
        receive_id: &str,
        receive_id_type: &str,
        text: &str,
    ) -> Result<(), String> {
        let target = receive_id.trim();
        if target.is_empty() {
            return Err("未配置通知接收对象 ID（open_id 或 chat_id）".to_string());
        }
        let token = self.fetch_tenant_access_token(creds).await?;
        let mut url = url::Url::parse(&format!(
            "{}/open-apis/im/v1/messages",
            creds.api_base.trim_end_matches('/')
        ))
        .map_err(|_| "飞书 API Base 无效".to_string())?;
        let id_type = match receive_id_type.trim() {
            "chat_id" | "open_id" | "user_id" | "email" => receive_id_type.trim(),
            _ => {
                if target.starts_with("oc_") {
                    "chat_id"
                } else {
                    "open_id"
                }
            }
        };
        url.query_pairs_mut().append_pair("receive_id_type", id_type);

        let clipped: String = text.chars().take(3800).collect();
        let content = json!({ "text": clipped }).to_string();
        let resp = self
            .http
            .post(url)
            .bearer_auth(&token)
            .json(&json!({
                "receive_id": target,
                "msg_type": "text",
                "content": content,
            }))
            .send()
            .await
            .map_err(|e| format!("飞书主动通知网络请求失败: {e}"))?;
        let body: Value = resp.json().await.map_err(|e| e.to_string())?;
        let code = body.get("code").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 {
            return Err(format!(
                "飞书主动推送失败 (code {code}): {}",
                body.get("msg").and_then(Value::as_str).unwrap_or("")
            ));
        }
        Ok(())
    }

    /// 手动向机器人配置的默认通知目标发送一条测试消息，用于验证主动通知链路。
    pub async fn send_test_notification(&self, bot_id: &str) -> EngineResult<String> {
        let bot = self.get_bot(bot_id).await?;
        let Some(target) = bot
            .notify_receive_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Err(EngineError::BadRequest(
                "该机器人尚未配置默认通知接收目标：请先在飞书里给机器人发一条消息（将自动捕获你的 open_id），或点击「编辑」手动填入 open_id / 群 chat_id".to_string(),
            ));
        };
        let creds = self.resolve_credentials(bot_id).await?;
        let agent_info = bot
            .bound_agent_name
            .as_deref()
            .unwrap_or("尚未绑定 Agent");
        let text = format!(
            "[AI Workbench · 通知测试]\n机器人：{}\n绑定 Agent：{}\n状态：主动任务通知链路正常，后续对应 Agent 任务完成或失败时将自动推送结果到这里。",
            bot.name, agent_info
        );
        self.send_proactive_text_to_target(&creds, target, &bot.notify_receive_id_type, &text)
            .await
            .map_err(EngineError::Unavailable)?;
        Ok(format!(
            "已向 {} ({}) 成功发送测试通知消息。",
            target, bot.notify_receive_id_type
        ))
    }

    /// 在 Agent 关联任务到达终态（完成/失败/中止）时，异步非阻塞地通过其绑定的飞书机器人推送通知。
    /// 若 Agent 未绑定机器人、机器人已停用或尚未捕获通知接收对象，则静默跳过并记录日志，绝不阻塞主流程。
    pub fn notify_agent_task_outcome(
        &self,
        agent_id: Option<&str>,
        fallback_category: &str,
        task_title: impl Into<String>,
        succeeded: bool,
        summary: impl Into<String>,
    ) {
        let svc = self.clone();
        let agent_id_owned = agent_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let category_owned = fallback_category.trim().to_string();
        let title = task_title.into();
        let summary_text = summary.into();

        tokio::spawn(async move {
            svc.dispatch_agent_task_notification(
                agent_id_owned.as_deref(),
                &category_owned,
                &title,
                succeeded,
                &summary_text,
            )
            .await;
        });
    }

    pub async fn dispatch_agent_task_notification(
        &self,
        agent_id: Option<&str>,
        fallback_category: &str,
        task_title: &str,
        succeeded: bool,
        summary: &str,
    ) -> bool {
        // 1. 解析任务所属 Agent 及其唯一绑定的飞书机器人
        let agent_row: Option<(String, String, Option<String>)> = if let Some(aid) = agent_id {
            sqlx::query_as("SELECT id, name, feishu_bot_id FROM agents WHERE id = ?")
                .bind(aid)
                .fetch_optional(&self.pool)
                .await
                .ok()
                .flatten()
        } else {
            sqlx::query_as(
                "SELECT id, name, feishu_bot_id
                 FROM agents
                 WHERE category = ? AND enabled = 1 AND feishu_bot_id IS NOT NULL
                 ORDER BY updated_at DESC
                 LIMIT 1",
            )
            .bind(fallback_category)
            .fetch_optional(&self.pool)
            .await
            .ok()
            .flatten()
        };

        let Some((resolved_agent_id, agent_name, Some(bot_id))) = agent_row else {
            debug!(
                agent_id = ?agent_id,
                fallback_category,
                "skip feishu task notification: agent has no bound feishu bot"
            );
            return false;
        };

        // 2. 读取机器人配置与默认通知接收对象
        let bot_row: Option<(String, i64, Option<String>, String)> = sqlx::query_as(
            "SELECT name, enabled, notify_receive_id, notify_receive_id_type
             FROM feishu_bots WHERE id = ?",
        )
        .bind(&bot_id)
        .fetch_optional(&self.pool)
        .await
        .ok()
        .flatten();
        let Some((bot_name, enabled, notify_receive_id, notify_receive_id_type)) = bot_row else {
            return false;
        };
        if enabled == 0 {
            debug!(bot_id = %bot_id, "skip feishu task notification: bound bot is disabled");
            return false;
        }
        let Some(target_id) = notify_receive_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            warn!(
                bot_id = %bot_id,
                bot_name = %bot_name,
                agent_id = %resolved_agent_id,
                "bound feishu bot has no notify_receive_id yet; send one message to the bot in Feishu or configure receive_id in Bot settings"
            );
            return false;
        };

        let creds = match self.resolve_credentials(&bot_id).await {
            Ok(c) => c,
            Err(err) => {
                warn!(bot_id = %bot_id, error = %err, "failed to resolve credentials for feishu notification");
                return false;
            }
        };

        let status_badge = if succeeded { "任务已完成" } else { "任务执行失败" };
        let clean_summary: String = summary.trim().chars().take(1200).collect();
        let message = format!(
            "[AI Workbench · {status_badge}]\n任务：{task_title}\nAgent：{agent_name}\n结果：{status_badge}\n详情：{clean_summary}"
        );

        match self
            .send_proactive_text_to_target(&creds, target_id, &notify_receive_id_type, &message)
            .await
        {
            Ok(()) => {
                info!(
                    bot_id = %bot_id,
                    agent_id = %resolved_agent_id,
                    succeeded,
                    "sent proactive feishu task outcome notification"
                );
                true
            }
            Err(err) => {
                warn!(
                    bot_id = %bot_id,
                    agent_id = %resolved_agent_id,
                    error = %err,
                    "failed to send proactive feishu task outcome notification"
                );
                false
            }
        }
    }

    /// 使用指定或任一已配置飞书机器人凭据读取飞书 Docx / Wiki / 思维笔记（Mindnote）正文，供需求拆分与测试账号导入使用；
    /// 若未配置飞书应用或机器人无该个人文档权限，自动回退本机已授权的 `lark-cli docs +fetch --as user`。
    pub async fn fetch_feishu_doc_content(
        &self,
        doc_url_or_token: &str,
        preferred_bot_id: Option<&str>,
    ) -> EngineResult<(String, String)> {
        match self
            .fetch_feishu_doc_content_via_bot(doc_url_or_token, preferred_bot_id)
            .await
        {
            Ok((title, raw)) => {
                // 飞书 OpenAPI raw_content 会抹掉 Markdown 标题层级与表格管道符；
                // 若本机已安装/登录 lark-cli，则优先升级为保真 Markdown 以便表格与章节解析。
                let lacks_md_structure = !raw.contains("\n|") && !raw.contains("\n# ");
                if lacks_md_structure {
                    if let Ok(cli_res) = fetch_feishu_doc_via_lark_cli(doc_url_or_token).await {
                        return Ok(cli_res);
                    }
                }
                Ok((title, raw))
            }
            Err(bot_err) => {
                if let Ok(cli_res) = fetch_feishu_doc_via_lark_cli(doc_url_or_token).await {
                    return Ok(cli_res);
                }
                Err(bot_err)
            }
        }
    }

    async fn fetch_feishu_doc_content_via_bot(
        &self,
        doc_url_or_token: &str,
        preferred_bot_id: Option<&str>,
    ) -> EngineResult<(String, String)> {
        let creds = match preferred_bot_id {
            Some(bid) => self.resolve_credentials(bid).await?,
            None => self
                .resolve_any_credentials()
                .await?
                .ok_or_else(|| {
                    EngineError::BadRequest(
                        "读取飞书文档需要先在「飞书机器人管理」配置至少一个飞书应用（AppID/AppSecret）".to_string(),
                    )
                })?,
        };
        let token = self
            .fetch_tenant_access_token(&creds)
            .await
            .map_err(EngineError::Unavailable)?;

        let (kind, raw_token) = parse_feishu_doc_input(doc_url_or_token)?;
        let (obj_type, doc_token) = if kind == "wiki" {
            let mut url = url::Url::parse(&format!(
                "{}/open-apis/wiki/v2/spaces/get_node",
                creds.api_base.trim_end_matches('/')
            ))
            .map_err(|_| EngineError::BadRequest("飞书 API Base 无效".to_string()))?;
            url.query_pairs_mut().append_pair("token", raw_token.as_str());
            let resp = self
                .http
                .get(url)
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e| EngineError::Unavailable(format!("读取飞书知识库节点失败: {e}")))?;
            let val: Value = resp
                .json()
                .await
                .map_err(|_| EngineError::Unavailable("飞书知识库返回无效 JSON".to_string()))?;
            if val.get("code").and_then(Value::as_i64) != Some(0) {
                let code = val.get("code").and_then(Value::as_i64).unwrap_or(-1);
                if code == 99991672 {
                    return Err(EngineError::Unavailable(
                        "飞书拒绝了应用身份（99991672），请在飞书开放平台为应用身份开通 wiki:wiki:readonly 权限".to_string(),
                    ));
                }
                return Err(EngineError::Unavailable(format!(
                    "飞书知识库节点读取失败 (code {code})"
                )));
            }
            let obj_tok = val
                .pointer("/data/node/obj_token")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| EngineError::Unavailable("飞书知识库节点未返回文档标识".to_string()))?;
            let otype = val
                .pointer("/data/node/obj_type")
                .and_then(Value::as_str)
                .unwrap_or("docx")
                .to_string();
            (otype, obj_tok)
        } else {
            (kind.to_string(), raw_token)
        };

        if obj_type == "mindnote" {
            return self
                .fetch_feishu_mindnote_content(&creds, &token, &doc_token)
                .await;
        }

        let meta_url = format!(
            "{}/open-apis/docx/v1/documents/{doc_token}",
            creds.api_base.trim_end_matches('/')
        );
        let meta_val: Value = self
            .http
            .get(&meta_url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| EngineError::Unavailable(format!("读取飞书文档元数据失败: {e}")))?
            .json()
            .await
            .unwrap_or(Value::Null);
        let title = meta_val
            .pointer("/data/document/title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("飞书需求文档")
            .to_string();

        let raw_url = format!(
            "{}/open-apis/docx/v1/documents/{doc_token}/raw_content",
            creds.api_base.trim_end_matches('/')
        );
        let raw_val: Value = self
            .http
            .get(&raw_url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| EngineError::Unavailable(format!("读取飞书文档正文失败: {e}")))?
            .json()
            .await
            .map_err(|_| EngineError::Unavailable("飞书文档正文返回无效 JSON".to_string()))?;
        if raw_val.get("code").and_then(Value::as_i64) != Some(0) {
            return Err(EngineError::Unavailable(format!(
                "读取飞书文档正文被拒绝 (code {:?})，请确认应用已开通 docx:document:readonly 权限",
                raw_val.get("code")
            )));
        }
        let content = raw_val
            .pointer("/data/content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if content.is_empty() {
            return Err(EngineError::BadRequest("飞书文档正文为空".to_string()));
        }
        Ok((title, content))
    }

    async fn fetch_feishu_mindnote_content(
        &self,
        creds: &ResolvedFeishuCredentials,
        token: &str,
        mindnote_token: &str,
    ) -> EngineResult<(String, String)> {
        let url = format!(
            "{}/open-apis/mindnote/v1/mindnotes/{mindnote_token}/nodes",
            creds.api_base.trim_end_matches('/')
        );
        let resp = self
            .http
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| EngineError::Unavailable(format!("读取飞书思维笔记失败: {e}")))?;
        let val: Value = resp
            .json()
            .await
            .map_err(|_| EngineError::Unavailable("飞书思维笔记返回无效 JSON".to_string()))?;
        if val.get("code").and_then(Value::as_i64) != Some(0) {
            return Err(EngineError::Unavailable(format!(
                "飞书思维笔记读取失败 (code {:?})",
                val.get("code")
            )));
        }
        let nodes = val
            .pointer("/data/nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut title = format!("飞书思维导图 ({mindnote_token})");
        let mut lines = Vec::new();
        for (idx, node) in nodes.iter().enumerate() {
            let text = extract_mindnote_texts(node.get("texts"));
            let note = extract_mindnote_texts(node.get("notes"));
            if idx == 0 && !text.is_empty() {
                title = text.clone();
            } else if !text.is_empty() {
                if note.is_empty() {
                    lines.push(format!("- {text}"));
                } else {
                    lines.push(format!("- {text}（备注：{note}）"));
                }
            }
        }
        let content = if lines.is_empty() {
            format!("# {title}")
        } else {
            format!("# {title}\n{}", lines.join("\n"))
        };
        Ok((title, content))
    }

    /// 在飞书云文档中创建包含 PlantUML 原生白板思维导图的新文档并返回可打开链接。
    pub async fn publish_feishu_whiteboard_mindmap(
        &self,
        preferred_bot_id: Option<&str>,
        title: &str,
        plantuml_mindmap: &str,
    ) -> EngineResult<String> {
        let creds = match preferred_bot_id {
            Some(bid) => self.resolve_credentials(bid).await?,
            None => self.resolve_any_credentials().await?.ok_or_else(|| {
                EngineError::BadRequest(
                    "发布飞书思维导图需要先在「飞书机器人管理」配置至少一个飞书应用".to_string(),
                )
            })?,
        };
        let token = self
            .fetch_tenant_access_token(&creds)
            .await
            .map_err(EngineError::Unavailable)?;
        let api_base = creds.api_base.trim_end_matches('/');

        let doc_resp = self
            .http
            .post(format!("{api_base}/open-apis/docx/v1/documents"))
            .bearer_auth(&token)
            .json(&json!({ "title": format!("{title} - 测试用例思维导图") }))
            .send()
            .await
            .map_err(|e| EngineError::Unavailable(format!("创建飞书导图文档失败: {e}")))?;
        let doc_json: Value = doc_resp
            .json()
            .await
            .map_err(|_| EngineError::Unavailable("创建飞书文档返回无效 JSON".to_string()))?;
        if doc_json.get("code").and_then(Value::as_i64) != Some(0) {
            return Err(EngineError::Unavailable(format!(
                "飞书创建文档被拒绝 (code {:?})，请确认应用已开通 docx:document 写权限",
                doc_json.get("code")
            )));
        }
        let doc_id = doc_json
            .pointer("/data/document/document_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| EngineError::Unavailable("飞书创建文档未返回 document_id".to_string()))?
            .to_string();

        // 开启租户内可编辑分享
        let _ = self
            .http
            .patch(format!(
                "{api_base}/open-apis/drive/v2/permissions/{doc_id}/public?type=docx"
            ))
            .bearer_auth(&token)
            .json(&json!({
                "link_share_entity": "tenant_editable",
                "external_access_entity": "closed"
            }))
            .send()
            .await;

        // 插入白板块（block_type = 43）并写入 PlantUML 思维导图
        let blk_resp = self
            .http
            .post(format!(
                "{api_base}/open-apis/docx/v1/documents/{doc_id}/blocks/{doc_id}/children"
            ))
            .bearer_auth(&token)
            .json(&json!({
                "children": [{ "block_type": 43, "board": {} }],
                "index": 0
            }))
            .send()
            .await;
        if let Ok(resp) = blk_resp {
            if let Ok(blk_json) = resp.json::<Value>().await {
                if let Some(wb_token) = blk_json
                    .pointer("/data/children/0/board/token")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let _ = self
                        .http
                        .post(format!(
                            "{api_base}/open-apis/board/v1/whiteboards/{wb_token}/nodes/plantuml"
                        ))
                        .bearer_auth(&token)
                        .json(&json!({
                            "plant_uml_code": plantuml_mindmap,
                            "style_type": 1,
                            "syntax_type": 1
                        }))
                        .send()
                        .await;
                }
            }
        }

        Ok(format!("https://my.feishu.cn/docx/{doc_id}"))
    }

    /// 将 Markdown 测试数据造数账本创建为新飞书云文档，或向已有飞书云文档追加最新造数记录快照。
    /// 返回 `(doc_token, doc_url)`。若机器人无文档写权限且本机已登录 `lark-cli`，自动回退用户态 `lark-cli`。
    pub async fn publish_feishu_markdown_docx(
        &self,
        preferred_bot_id: Option<&str>,
        existing_doc_token: Option<&str>,
        title: &str,
        markdown: &str,
    ) -> EngineResult<(String, String)> {
        match self
            .publish_feishu_markdown_docx_via_bot(
                preferred_bot_id,
                existing_doc_token,
                title,
                markdown,
            )
            .await
        {
            Ok(res) => Ok(res),
            Err(bot_err) => {
                if let Ok(cli_res) =
                    publish_feishu_markdown_via_lark_cli(existing_doc_token, title, markdown).await
                {
                    return Ok(cli_res);
                }
                Err(bot_err)
            }
        }
    }

    async fn publish_feishu_markdown_docx_via_bot(
        &self,
        preferred_bot_id: Option<&str>,
        existing_doc_token: Option<&str>,
        title: &str,
        markdown: &str,
    ) -> EngineResult<(String, String)> {
        let creds = match preferred_bot_id {
            Some(bid) => self.resolve_credentials(bid).await?,
            None => self.resolve_any_credentials().await?.ok_or_else(|| {
                EngineError::BadRequest(
                    "同步飞书文档需要先在「飞书机器人管理」配置至少一个飞书应用（或在本机登录 lark-cli）".to_string(),
                )
            })?,
        };
        let token = self
            .fetch_tenant_access_token(&creds)
            .await
            .map_err(EngineError::Unavailable)?;
        let api_base = creds.api_base.trim_end_matches('/');

        let doc_id = if let Some(existing) = existing_doc_token
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let (_, parsed) = parse_feishu_doc_input(existing)?;
            parsed
        } else {
            let doc_resp = self
                .http
                .post(format!("{api_base}/open-apis/docx/v1/documents"))
                .bearer_auth(&token)
                .json(&json!({ "title": title }))
                .send()
                .await
                .map_err(|e| EngineError::Unavailable(format!("创建飞书测试数据文档失败: {e}")))?;
            let doc_json: Value = doc_resp
                .json()
                .await
                .map_err(|_| EngineError::Unavailable("创建飞书文档返回无效 JSON".to_string()))?;
            if doc_json.get("code").and_then(Value::as_i64) != Some(0) {
                return Err(EngineError::Unavailable(format!(
                    "飞书创建文档被拒绝 (code {:?})，请确认应用已开通 docx:document 写权限",
                    doc_json.get("code")
                )));
            }
            let new_id = doc_json
                .pointer("/data/document/document_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    EngineError::Unavailable("飞书创建文档未返回 document_id".to_string())
                })?
                .to_string();

            let _ = self
                .http
                .patch(format!(
                    "{api_base}/open-apis/drive/v2/permissions/{new_id}/public?type=docx"
                ))
                .bearer_auth(&token)
                .json(&json!({
                    "link_share_entity": "tenant_editable",
                    "external_access_entity": "closed"
                }))
                .send()
                .await;
            new_id
        };

        let blocks = markdown_to_feishu_docx_blocks(markdown);
        for chunk in blocks.chunks(40) {
            let resp = self
                .http
                .post(format!(
                    "{api_base}/open-apis/docx/v1/documents/{doc_id}/blocks/{doc_id}/children"
                ))
                .bearer_auth(&token)
                .json(&json!({
                    "children": chunk,
                    "index": -1
                }))
                .send()
                .await
                .map_err(|e| EngineError::Unavailable(format!("写入飞书文档内容块失败: {e}")))?;
            let body: Value = resp.json().await.unwrap_or(Value::Null);
            if body.get("code").and_then(Value::as_i64) != Some(0) {
                return Err(EngineError::Unavailable(format!(
                    "写入飞书文档内容块被拒绝 (code {:?}): {}",
                    body.get("code"),
                    body.get("msg").and_then(Value::as_str).unwrap_or("")
                )));
            }
        }

        Ok((doc_id.clone(), format!("https://my.feishu.cn/docx/{doc_id}")))
    }

    /// 将测试用例写入或更新至飞书多维表格（Bitable），返回 `(record_id, feishu_record_url)`。
    pub async fn upsert_feishu_bitable_record(
        &self,
        preferred_bot_id: Option<&str>,
        app_token: &str,
        table_id: &str,
        existing_record_id: Option<&str>,
        fields: Value,
    ) -> EngineResult<(String, String)> {
        let app_tok = app_token.trim();
        let tbl_id = table_id.trim();
        if app_tok.is_empty() || tbl_id.is_empty() {
            return Err(EngineError::BadRequest(
                "飞书多维表格 App Token 与 Table ID 不能为空".to_string(),
            ));
        }
        let creds = match preferred_bot_id {
            Some(bid) => self.resolve_credentials(bid).await?,
            None => self.resolve_any_credentials().await?.ok_or_else(|| {
                EngineError::BadRequest(
                    "同步飞书多维表格需要先在「飞书机器人管理」配置至少一个飞书应用".to_string(),
                )
            })?,
        };
        let token = self
            .fetch_tenant_access_token(&creds)
            .await
            .map_err(EngineError::Unavailable)?;
        let api_base = creds.api_base.trim_end_matches('/');

        let resp = if let Some(rec_id) = existing_record_id.filter(|s| !s.trim().is_empty()) {
            self.http
                .put(format!(
                    "{api_base}/open-apis/bitable/v1/apps/{app_tok}/tables/{tbl_id}/records/{rec_id}"
                ))
                .bearer_auth(&token)
                .json(&json!({ "fields": fields }))
                .send()
                .await
        } else {
            self.http
                .post(format!(
                    "{api_base}/open-apis/bitable/v1/apps/{app_tok}/tables/{tbl_id}/records"
                ))
                .bearer_auth(&token)
                .json(&json!({ "fields": fields }))
                .send()
                .await
        }
        .map_err(|e| EngineError::Unavailable(format!("飞书多维表格写入请求失败: {e}")))?;

        let body: Value = resp
            .json()
            .await
            .map_err(|_| EngineError::Unavailable("飞书多维表格返回无效 JSON".to_string()))?;
        let code = body.get("code").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 {
            let msg = body.get("msg").and_then(Value::as_str).unwrap_or("写入被拒绝");
            return Err(EngineError::Unavailable(format!(
                "飞书多维表格同步失败 (code {code}): {msg}"
            )));
        }
        let record_id = body
            .pointer("/data/record/record_id")
            .and_then(Value::as_str)
            .or(existing_record_id)
            .unwrap_or("")
            .to_string();
        let record_url = format!("https://feishu.cn/base/{app_tok}?table={tbl_id}&record={record_id}");
        Ok((record_id, record_url))
    }

    async fn update_status(&self, bot_id: &str, f: impl FnOnce(&mut FeishuBotConnStatusDto)) {
        let snapshot = {
            let mut map = self.statuses.write().await;
            let entry = map
                .entry(bot_id.to_string())
                .or_insert_with(|| FeishuBotConnStatusDto::stopped(bot_id));
            f(entry);
            entry.clone()
        };
        let _ = self.events.send(EngineEvent::FeishuBotStatus { status: snapshot });
    }
}

fn validate_bot_req(req: &UpsertFeishuBotRequest, is_create: bool) -> EngineResult<()> {
    if req.name.trim().is_empty() {
        return Err(EngineError::BadRequest("机器人名称不能为空".to_string()));
    }
    if req.app_id.trim().is_empty() {
        return Err(EngineError::BadRequest("飞书 App ID 不能为空".to_string()));
    }
    if is_create && req.app_secret.as_deref().map(str::trim).unwrap_or("").is_empty() {
        return Err(EngineError::BadRequest("飞书 App Secret 不能为空".to_string()));
    }
    Ok(())
}

fn normalize_api_base(raw: &str) -> EngineResult<String> {
    let trimmed = raw.trim();
    let base = if trimmed.is_empty() {
        "https://open.feishu.cn"
    } else {
        trimmed
    };
    if !(base.starts_with("https://") || base.starts_with("http://")) {
        return Err(EngineError::BadRequest(
            "飞书 API Base 必须以 https:// 或 http:// 开头".to_string(),
        ));
    }
    Ok(base.trim_end_matches('/').to_string())
}

fn map_unique_bot_err(err: sqlx::Error) -> EngineError {
    let msg = err.to_string();
    if msg.contains("feishu_bots.app_id") {
        EngineError::Conflict("该飞书 App ID 已存在，请勿重复添加".to_string())
    } else if msg.contains("UNIQUE constraint failed") {
        EngineError::Conflict("同名飞书机器人已存在，请更换名称".to_string())
    } else {
        EngineError::Database(err)
    }
}

fn extract_clean_feishu_text(raw_content: &str) -> String {
    let text = serde_json::from_str::<Value>(raw_content)
        .ok()
        .and_then(|v| v.get("text").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| raw_content.to_string());
    // 清理群聊中的 `@_user_1` 占位符
    let mut out = String::with_capacity(text.len());
    for token in text.split_whitespace() {
        if token.starts_with("@_user_") || token.starts_with("@_all") {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(token);
    }
    out.trim().to_string()
}

fn parse_feishu_doc_input(raw: &str) -> EngineResult<(&'static str, String)> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(EngineError::BadRequest("飞书文档链接或 Token 不能为空".to_string()));
    }
    if let Some(tok) = s.strip_prefix("wiki:") {
        let t = tok.trim();
        if !t.is_empty() {
            return Ok(("wiki", t.to_string()));
        }
    }
    if let Some(tok) = s.strip_prefix("mindnote:") {
        let t = tok.trim();
        if !t.is_empty() {
            return Ok(("mindnote", t.to_string()));
        }
    }
    if let Some(idx) = s.find("/mindnotes/") {
        let rest = &s[idx + 11..];
        let tok = rest.split(['?', '#', '/']).next().unwrap_or("").trim();
        if !tok.is_empty() {
            return Ok(("mindnote", tok.to_string()));
        }
    }
    if let Some(idx) = s.find("/wiki/") {
        let rest = &s[idx + 6..];
        let tok = rest.split(['?', '#', '/']).next().unwrap_or("").trim();
        if !tok.is_empty() {
            return Ok(("wiki", tok.to_string()));
        }
    }
    if let Some(idx) = s.find("/docx/") {
        let rest = &s[idx + 6..];
        let tok = rest.split(['?', '#', '/']).next().unwrap_or("").trim();
        if !tok.is_empty() {
            return Ok(("docx", tok.to_string()));
        }
    }
    Ok(("docx", s.to_string()))
}

fn extract_mindnote_texts(val: Option<&Value>) -> String {
    let Some(arr) = val.and_then(Value::as_array) else {
        return String::new();
    };
    arr.iter()
        .filter_map(|item| {
            item.get("text")
                .and_then(Value::as_str)
                .or_else(|| item.get("content").and_then(Value::as_str))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("")
}

/// 飞书官方长连接 `pbbp2.Frame` 轻量二进制编解码器（零外部 protoc 依赖）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pbbp2Frame {
    pub seq_id: u64,
    pub log_id: u64,
    pub service: i32,
    pub method: i32,
    pub headers: Vec<(String, String)>,
    pub payload_encoding: String,
    pub payload_type: String,
    pub payload: Vec<u8>,
}

impl Pbbp2Frame {
    pub fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(64 + self.payload.len());
        if self.seq_id != 0 {
            write_varint(&mut buf, 1 << 3);
            write_varint(&mut buf, self.seq_id);
        }
        if self.log_id != 0 {
            write_varint(&mut buf, 2 << 3);
            write_varint(&mut buf, self.log_id);
        }
        if self.service != 0 {
            write_varint(&mut buf, 3 << 3);
            write_varint(&mut buf, self.service as u64);
        }
        if self.method != 0 {
            write_varint(&mut buf, 4 << 3);
            write_varint(&mut buf, self.method as u64);
        }
        for (k, v) in &self.headers {
            let mut sub = Vec::with_capacity(k.len() + v.len() + 8);
            if !k.is_empty() {
                write_bytes(&mut sub, 1, k.as_bytes());
            }
            if !v.is_empty() {
                write_bytes(&mut sub, 2, v.as_bytes());
            }
            write_bytes(&mut buf, 5, &sub);
        }
        if !self.payload_encoding.is_empty() {
            write_bytes(&mut buf, 6, self.payload_encoding.as_bytes());
        }
        if !self.payload_type.is_empty() {
            write_bytes(&mut buf, 7, self.payload_type.as_bytes());
        }
        if !self.payload.is_empty() {
            write_bytes(&mut buf, 8, &self.payload);
        }
        buf
    }

    pub fn decode(mut data: &[u8]) -> Option<Self> {
        let mut frame = Self::default();
        while !data.is_empty() {
            let tag = read_varint(&mut data)?;
            let field_num = tag >> 3;
            let wire_type = tag & 0x7;
            match (field_num, wire_type) {
                (1, 0) => frame.seq_id = read_varint(&mut data)?,
                (2, 0) => frame.log_id = read_varint(&mut data)?,
                (3, 0) => frame.service = read_varint(&mut data)? as i32,
                (4, 0) => frame.method = read_varint(&mut data)? as i32,
                (5, 2) => {
                    let sub = read_len_delimited(&mut data)?;
                    if let Some(kv) = decode_header(sub) {
                        frame.headers.push(kv);
                    }
                }
                (6, 2) => {
                    let b = read_len_delimited(&mut data)?;
                    frame.payload_encoding = String::from_utf8_lossy(b).into_owned();
                }
                (7, 2) => {
                    let b = read_len_delimited(&mut data)?;
                    frame.payload_type = String::from_utf8_lossy(b).into_owned();
                }
                (8, 2) => {
                    let b = read_len_delimited(&mut data)?;
                    frame.payload = b.to_vec();
                }
                (_, 0) => {
                    let _ = read_varint(&mut data)?;
                }
                (_, 1) => {
                    if data.len() < 8 {
                        return None;
                    }
                    data = &data[8..];
                }
                (_, 2) => {
                    let _ = read_len_delimited(&mut data)?;
                }
                (_, 5) => {
                    if data.len() < 4 {
                        return None;
                    }
                    data = &data[4..];
                }
                _ => return None,
            }
        }
        Some(frame)
    }
}

fn decode_header(mut data: &[u8]) -> Option<(String, String)> {
    let mut k = String::new();
    let mut v = String::new();
    while !data.is_empty() {
        let tag = read_varint(&mut data)?;
        let field_num = tag >> 3;
        let wire_type = tag & 0x7;
        match (field_num, wire_type) {
            (1, 2) => {
                let b = read_len_delimited(&mut data)?;
                k = String::from_utf8_lossy(b).into_owned();
            }
            (2, 2) => {
                let b = read_len_delimited(&mut data)?;
                v = String::from_utf8_lossy(b).into_owned();
            }
            (_, 0) => {
                let _ = read_varint(&mut data)?;
            }
            (_, 2) => {
                let _ = read_len_delimited(&mut data)?;
            }
            _ => return None,
        }
    }
    Some((k, v))
}

fn write_varint(buf: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut byte = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        buf.push(byte);
        if v == 0 {
            break;
        }
    }
}

fn write_bytes(buf: &mut Vec<u8>, field_num: u64, bytes: &[u8]) {
    write_varint(buf, (field_num << 3) | 2);
    write_varint(buf, bytes.len() as u64);
    buf.extend_from_slice(bytes);
}

fn read_varint(data: &mut &[u8]) -> Option<u64> {
    let mut result = 0u64;
    let mut shift = 0u32;
    for _ in 0..10 {
        let (&b, rest) = data.split_first()?;
        *data = rest;
        result |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Some(result);
        }
        shift += 7;
    }
    None
}

fn read_len_delimited<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = read_varint(data)? as usize;
    if data.len() < len {
        return None;
    }
    let (head, tail) = data.split_at(len);
    *data = tail;
    Some(head)
}

fn markdown_to_feishu_docx_blocks(markdown: &str) -> Vec<Value> {
    let mut blocks = Vec::new();
    for raw_line in markdown.lines() {
        let line = raw_line.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        let make_el = |text: &str| {
            json!([{ "text_run": { "content": text.chars().take(1800).collect::<String>() } }])
        };
        if let Some(rest) = line.strip_prefix("### ") {
            blocks.push(json!({ "block_type": 5, "heading3": { "elements": make_el(rest.trim()) } }));
        } else if let Some(rest) = line.strip_prefix("## ") {
            blocks.push(json!({ "block_type": 4, "heading2": { "elements": make_el(rest.trim()) } }));
        } else if let Some(rest) = line.strip_prefix("# ") {
            blocks.push(json!({ "block_type": 3, "heading1": { "elements": make_el(rest.trim()) } }));
        } else if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            blocks.push(json!({ "block_type": 12, "bullet": { "elements": make_el(rest.trim()) } }));
        } else {
            blocks.push(json!({ "block_type": 2, "text": { "elements": make_el(line) } }));
        }
    }
    if blocks.is_empty() {
        blocks.push(json!({
            "block_type": 2,
            "text": { "elements": [{ "text_run": { "content": "（空内容）" } }] }
        }));
    }
    blocks
}

async fn fetch_feishu_doc_via_lark_cli(doc_url_or_token: &str) -> Result<(String, String), String> {
    let bin = edge_runtime::discovery::resolve_tool_binary("lark-cli", None, &[])
        .ok_or_else(|| "lark-cli not found".to_string())?;
    let out = tokio::process::Command::new(bin)
        .env("LARK_CLI_NO_PROXY_WARN", "1")
        .args([
            "docs",
            "+fetch",
            "--as",
            "user",
            "--doc",
            doc_url_or_token.trim(),
            "--doc-format",
            "markdown",
        ])
        .output()
        .await
        .map_err(|e| format!("spawn lark-cli failed: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let body: Value =
        serde_json::from_slice(&out.stdout).map_err(|e| format!("invalid lark-cli json: {e}"))?;
    if body.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(body.to_string());
    }
    let raw_content = body
        .pointer("/data/document/content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut title = "飞书云文档".to_string();
    let content = if let Some(rest) = raw_content.strip_prefix("<title>") {
        if let Some((t, body_md)) = rest.split_once("</title>") {
            if !t.trim().is_empty() {
                title = t.trim().to_string();
            }
            body_md.trim().to_string()
        } else {
            raw_content
        }
    } else {
        raw_content
    };
    if content.trim().is_empty() {
        return Err("empty document content".to_string());
    }
    Ok((title, content))
}

async fn publish_feishu_markdown_via_lark_cli(
    existing_doc_token: Option<&str>,
    title: &str,
    markdown: &str,
) -> Result<(String, String), String> {
    use tokio::io::AsyncWriteExt;
    let bin = edge_runtime::discovery::resolve_tool_binary("lark-cli", None, &[])
        .ok_or_else(|| "lark-cli not found".to_string())?;
    let mut cmd = tokio::process::Command::new(bin);
    cmd.env("LARK_CLI_NO_PROXY_WARN", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let Some(existing) = existing_doc_token
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        cmd.args([
            "docs",
            "+update",
            "--as",
            "user",
            "--doc",
            existing,
            "--command",
            "append",
            "--doc-format",
            "markdown",
            "--content",
            "-",
        ]);
    } else {
        cmd.args([
            "docs",
            "+create",
            "--as",
            "user",
            "--doc-format",
            "markdown",
            "--title",
            title,
            "--content",
            "-",
        ]);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("spawn lark-cli failed: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(markdown.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }
    let out = child
        .wait_with_output()
        .await
        .map_err(|e| format!("wait lark-cli failed: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return Err(if !stderr.is_empty() { stderr } else { stdout });
    }
    let body: Value =
        serde_json::from_slice(&out.stdout).map_err(|e| format!("invalid lark-cli json: {e}"))?;
    if body.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(body.to_string());
    }
    let doc_id = body
        .pointer("/data/document/document_id")
        .or_else(|| body.pointer("/data/document_id"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| existing_doc_token.map(|s| s.trim().to_string()))
        .ok_or_else(|| "lark-cli did not return document_id".to_string())?;
    let doc_url = body
        .pointer("/data/document/url")
        .or_else(|| body.pointer("/data/doc_url"))
        .or_else(|| body.pointer("/data/url"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("https://my.feishu.cn/docx/{doc_id}"));
    Ok((doc_id, doc_url))
}
