use futures_util::StreamExt;
use redis::aio::ConnectionManager;
use redis::{AsyncCommands, Value as RedisValue};
use shared_protocol::{AuthzRevocationEvent, ProgressEventDto, ResyncReason, TunnelControlEvent};
use tokio::sync::broadcast;
use tracing::{debug, warn};

#[derive(Debug, Clone)]
pub struct RunStreamFrame {
    pub tenant_id: String,
    pub project_id: String,
    pub run_id: String,
    pub cursor: String,
    pub payload: ProgressEventDto,
}

#[derive(Debug, Clone)]
pub enum StreamReplayResult {
    /// 找到游标起点，返回其后的增量帧（按单调 `projection_version` 排序）。
    Replay(Vec<(String, ProgressEventDto)>),
    /// 游标丢失、Redis 已被清空重建或存在断档，通知客户端重拉 `live-matrix` 快照。
    Resync(ResyncReason),
}

/// 权限撤销与实时进度扇出总线。
/// PostgreSQL 为权限与状态真相；Redis 仅负责跨节点通知与流缓冲，丢失/重建时安全回退。
#[derive(Clone)]
pub struct EventBus {
    redis_url: String,
    redis_conn: Option<ConnectionManager>,
    revocation_tx: broadcast::Sender<AuthzRevocationEvent>,
    progress_tx: broadcast::Sender<RunStreamFrame>,
    tunnel_tx: broadcast::Sender<TunnelControlEvent>,
}

impl EventBus {
    pub async fn connect(redis_url: &str) -> Self {
        let redis_conn = match redis::Client::open(redis_url) {
            Ok(client) => match ConnectionManager::new(client).await {
                Ok(cm) => Some(cm),
                Err(err) => {
                    warn!(error = %err, "redis connection manager unavailable; continuing with local broadcast only");
                    None
                }
            },
            Err(err) => {
                warn!(error = %err, "invalid redis url; continuing with local broadcast only");
                None
            }
        };

        let (revocation_tx, _) = broadcast::channel(256);
        let (progress_tx, _) = broadcast::channel(512);
        let (tunnel_tx, _) = broadcast::channel(256);

        let bus = Self {
            redis_url: redis_url.to_string(),
            redis_conn,
            revocation_tx,
            progress_tx,
            tunnel_tx,
        };
        bus.spawn_redis_pubsub_listeners();
        bus
    }

    pub fn subscribe_revocations(&self) -> broadcast::Receiver<AuthzRevocationEvent> {
        self.revocation_tx.subscribe()
    }

    pub fn subscribe_progress(&self) -> broadcast::Receiver<RunStreamFrame> {
        self.progress_tx.subscribe()
    }

    pub fn subscribe_tunnel_control(&self) -> broadcast::Receiver<TunnelControlEvent> {
        self.tunnel_tx.subscribe()
    }

    pub async fn publish_tunnel_control(&self, event: TunnelControlEvent) {
        let _ = self.tunnel_tx.send(event.clone());
        if let Some(mut conn) = self.redis_conn.clone() {
            let channel = format!("t:{}:tunnel:control", event.tenant_id);
            if let Ok(payload) = serde_json::to_string(&event) {
                let res: redis::RedisResult<i64> = conn.publish(channel, payload).await;
                if let Err(err) = res {
                    warn!(error = %err, "failed to publish tunnel control event to redis");
                }
            }
        }
    }

    /// 03 §1.1：刷新边缘节点在 Redis 中的活跃路由表（TTL 30s），不作为权威授权真相。
    pub async fn mark_edge_agent_online(&self, tenant_id: &str, agent_id: &str, endpoint: &str) {
        if let Some(mut conn) = self.redis_conn.clone() {
            let key = format!("t:{tenant_id}:edge:online:{agent_id}");
            let _: redis::RedisResult<()> = conn.set_ex(&key, endpoint, 30).await;
        }
    }

    pub async fn clear_edge_agent_online(&self, tenant_id: &str, agent_id: &str) {
        if let Some(mut conn) = self.redis_conn.clone() {
            let key = format!("t:{tenant_id}:edge:online:{agent_id}");
            let _: redis::RedisResult<i64> = conn.del(&key).await;
        }
    }

    pub async fn is_edge_agent_online(&self, tenant_id: &str, agent_id: &str) -> bool {
        if let Some(mut conn) = self.redis_conn.clone() {
            let key = format!("t:{tenant_id}:edge:online:{agent_id}");
            let val: redis::RedisResult<Option<String>> = conn.get(&key).await;
            return matches!(val, Ok(Some(_)));
        }
        false
    }

    pub async fn publish_revocation(&self, event: AuthzRevocationEvent) {
        let _ = self.revocation_tx.send(event.clone());
        if let Some(mut conn) = self.redis_conn.clone() {
            let channel = format!("t:{}:authz:revoked", event.tenant_id);
            if let Ok(payload) = serde_json::to_string(&event) {
                let res: redis::RedisResult<i64> = conn.publish(channel, payload).await;
                if let Err(err) = res {
                    warn!(error = %err, "failed to publish revocation event to redis");
                }
            }
        }
    }

    /// 将当前快照对应的流锚点写入 Redis Stream（Redis 重建后首次 `live-matrix` 调用时恢复流锚点）。
    pub async fn ensure_stream_anchor(
        &self,
        tenant_id: &str,
        run_id: &str,
        cursor: &str,
        payload: &ProgressEventDto,
    ) {
        let Some(mut conn) = self.redis_conn.clone() else {
            return;
        };
        let stream_key = format!("t:{tenant_id}:stream:ui:{run_id}");
        let entries = self.read_all_stream_entries(&mut conn, &stream_key).await;
        if entries.iter().any(|(c, _)| c == cursor) {
            return;
        }
        if let Ok(json) = serde_json::to_string(payload) {
            let _: redis::RedisResult<String> = redis::cmd("XADD")
                .arg(&stream_key)
                .arg("MAXLEN")
                .arg("~")
                .arg(2000)
                .arg("*")
                .arg("cursor")
                .arg(cursor)
                .arg("payload")
                .arg(json)
                .query_async(&mut conn)
                .await;
            let _: redis::RedisResult<bool> = conn.expire(&stream_key, 7200).await;
        }
    }

    pub async fn publish_run_progress(&self, frame: RunStreamFrame) {
        if let Some(mut conn) = self.redis_conn.clone() {
            let stream_key = format!("t:{}:stream:ui:{}", frame.tenant_id, frame.run_id);
            if let Ok(json) = serde_json::to_string(&frame.payload) {
                let res: redis::RedisResult<String> = redis::cmd("XADD")
                    .arg(&stream_key)
                    .arg("MAXLEN")
                    .arg("~")
                    .arg(2000)
                    .arg("*")
                    .arg("cursor")
                    .arg(&frame.cursor)
                    .arg("payload")
                    .arg(json)
                    .query_async(&mut conn)
                    .await;
                if let Err(err) = res {
                    warn!(error = %err, "failed to append progress event to redis stream");
                } else {
                    let _: redis::RedisResult<bool> = conn.expire(&stream_key, 7200).await;
                }
            }
            // 跨角色扇出：async-worker 发布的进度经 Redis Pub/Sub 推送给各 api-orchestrator 节点的活跃 SSE
            let pub_channel = format!("t:{}:progress:ui", frame.tenant_id);
            if let Ok(wire) = serde_json::to_string(&WireProgressFrame {
                tenant_id: &frame.tenant_id,
                project_id: &frame.project_id,
                run_id: &frame.run_id,
                cursor: &frame.cursor,
                payload: &frame.payload,
            }) {
                let _: redis::RedisResult<i64> = conn.publish(pub_channel, wire).await;
            }
        }
        let _ = self.progress_tx.send(frame);
    }

    /// 删除指定运行的 Redis Stream 缓存（供测试模拟 Redis 清空/重建场景）。
    pub async fn delete_run_stream(&self, tenant_id: &str, run_id: &str) {
        if let Some(mut conn) = self.redis_conn.clone() {
            let stream_key = format!("t:{tenant_id}:stream:ui:{run_id}");
            let _: redis::RedisResult<i64> = conn.del(&stream_key).await;
        }
    }

    /// 基于客户端 `Last-Event-ID` / `cursor` 检查 Redis Stream 是否连续可续订。
    /// 若 Redis 状态已丢失/被裁剪导致找不到该游标，返回 `ResyncRequired` 要求客户端重拉快照。
    pub async fn replay_stream_after(
        &self,
        tenant_id: &str,
        run_id: &str,
        cursor: &str,
        cursor_projection_version: i64,
        db_projection_version: i64,
    ) -> StreamReplayResult {
        let Some(mut conn) = self.redis_conn.clone() else {
            return if cursor_projection_version == db_projection_version {
                StreamReplayResult::Replay(Vec::new())
            } else {
                StreamReplayResult::Resync(ResyncReason::ProjectionRebuilt)
            };
        };

        let stream_key = format!("t:{tenant_id}:stream:ui:{run_id}");
        let entries = self.read_all_stream_entries(&mut conn, &stream_key).await;

        if entries.is_empty() {
            // Redis Stream 已被清空/重建，无法确认续订连续性 -> 要求重取快照与新游标
            return StreamReplayResult::Resync(ResyncReason::ProjectionRebuilt);
        }

        if let Some(idx) = entries.iter().position(|(c, _)| c == cursor) {
            let mut replay = Vec::new();
            let mut last_pv = cursor_projection_version;
            for (c, dto) in entries.into_iter().skip(idx + 1) {
                // 忽略重复或旧版本帧，保证单调不重复累计
                if dto.run.projection_version > last_pv {
                    last_pv = dto.run.projection_version;
                    replay.push((c, dto));
                }
            }
            if last_pv < db_projection_version {
                return StreamReplayResult::Resync(ResyncReason::StreamGap);
            }
            StreamReplayResult::Replay(replay)
        } else {
            // 游标在流中已不存在（被裁剪或断档）
            let reason = if cursor_projection_version < db_projection_version {
                ResyncReason::StreamGap
            } else {
                ResyncReason::CursorExpired
            };
            StreamReplayResult::Resync(reason)
        }
    }

    async fn read_all_stream_entries(
        &self,
        conn: &mut ConnectionManager,
        stream_key: &str,
    ) -> Vec<(String, ProgressEventDto)> {
        let raw: redis::RedisResult<RedisValue> = redis::cmd("XRANGE")
            .arg(stream_key)
            .arg("-")
            .arg("+")
            .query_async(conn)
            .await;

        let Ok(RedisValue::Array(items)) = raw else {
            return Vec::new();
        };

        let mut out = Vec::with_capacity(items.len());
        for entry in items {
            let RedisValue::Array(parts) = entry else {
                continue;
            };
            if parts.len() < 2 {
                continue;
            }
            let RedisValue::Array(fields) = &parts[1] else {
                continue;
            };
            let mut cursor_val: Option<String> = None;
            let mut payload_val: Option<String> = None;
            let mut iter = fields.iter();
            while let (Some(k), Some(v)) = (iter.next(), iter.next()) {
                let key = redis_value_to_string(k);
                let val = redis_value_to_string(v);
                if let (Some(k_str), Some(v_str)) = (key, val) {
                    if k_str == "cursor" {
                        cursor_val = Some(v_str);
                    } else if k_str == "payload" {
                        payload_val = Some(v_str);
                    }
                }
            }
            if let (Some(c), Some(p)) = (cursor_val, payload_val) {
                if let Ok(dto) = serde_json::from_str::<ProgressEventDto>(&p) {
                    out.push((c, dto));
                }
            }
        }
        out
    }

    pub async fn ping_redis(&self) -> bool {
        if let Some(mut conn) = self.redis_conn.clone() {
            let res: redis::RedisResult<String> = redis::cmd("PING").query_async(&mut conn).await;
            return matches!(res, Ok(s) if s == "PONG");
        }
        false
    }

    fn spawn_redis_pubsub_listeners(&self) {
        let url = self.redis_url.clone();
        let rev_tx = self.revocation_tx.clone();
        let prog_tx = self.progress_tx.clone();
        let tun_tx = self.tunnel_tx.clone();
        tokio::spawn(async move {
            let Ok(client) = redis::Client::open(url) else {
                return;
            };
            let Ok(mut pubsub) = client.get_async_pubsub().await else {
                return;
            };
            if let Err(err) = pubsub
                .psubscribe(&["t:*:authz:revoked", "t:*:progress:ui", "t:*:tunnel:control"])
                .await
            {
                warn!(error = %err, "failed to psubscribe redis event channels");
                return;
            }
            let mut stream = pubsub.on_message();
            while let Some(msg) = stream.next().await {
                let channel = msg.get_channel_name();
                let Ok(payload) = msg.get_payload::<String>() else {
                    continue;
                };
                if channel.ends_with(":authz:revoked") {
                    if let Ok(event) = serde_json::from_str::<AuthzRevocationEvent>(&payload) {
                        debug!(
                            tenant_id = %event.tenant_id,
                            rev = event.authz_revision,
                            "received redis revocation"
                        );
                        let _ = rev_tx.send(event);
                    }
                } else if channel.ends_with(":progress:ui") {
                    if let Ok(wire) = serde_json::from_str::<OwnedWireProgressFrame>(&payload) {
                        let _ = prog_tx.send(RunStreamFrame {
                            tenant_id: wire.tenant_id,
                            project_id: wire.project_id,
                            run_id: wire.run_id,
                            cursor: wire.cursor,
                            payload: wire.payload,
                        });
                    }
                } else if channel.ends_with(":tunnel:control") {
                    if let Ok(event) = serde_json::from_str::<TunnelControlEvent>(&payload) {
                        let _ = tun_tx.send(event);
                    }
                }
            }
        });
    }
}

#[derive(serde::Serialize)]
struct WireProgressFrame<'a> {
    tenant_id: &'a str,
    project_id: &'a str,
    run_id: &'a str,
    cursor: &'a str,
    payload: &'a ProgressEventDto,
}

#[derive(serde::Deserialize)]
struct OwnedWireProgressFrame {
    tenant_id: String,
    project_id: String,
    run_id: String,
    cursor: String,
    payload: ProgressEventDto,
}

fn redis_value_to_string(v: &RedisValue) -> Option<String> {
    match v {
        RedisValue::BulkString(b) => String::from_utf8(b.clone()).ok(),
        RedisValue::SimpleString(s) => Some(s.clone()),
        _ => None,
    }
}
