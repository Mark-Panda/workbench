use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

use crate::config::FeishuLiveConfig;
use crate::modules::feishu_bot::service::PersonalFeishuBotService;

#[derive(Debug, Clone, Default, Serialize)]
pub struct FeishuLongConnStatusDto {
    pub enabled: bool,
    pub connected: bool,
    pub connection_id: Option<String>,
    pub app_id: Option<String>,
    pub bot_name: Option<String>,
    pub bot_open_id: Option<String>,
    pub endpoint_host: Option<String>,
    pub last_connected_at: Option<DateTime<Utc>>,
    pub last_event_at: Option<DateTime<Utc>>,
    pub events_received: u64,
    pub last_error: Option<String>,
}

/// 飞书官方长连接 `pbbp2.Frame` 二进制协议结构（无需外部 protoc，零额外依赖）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pbbp2Frame {
    pub seq_id: u64,
    pub log_id: u64,
    pub service: i32,
    pub method: i32, // 0 = CONTROL, 1 = DATA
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

#[derive(Debug, Deserialize)]
struct WsEndpointResp {
    code: i64,
    #[serde(default)]
    msg: String,
    data: Option<WsEndpointData>,
}

#[derive(Debug, Deserialize)]
struct WsEndpointData {
    #[serde(rename = "URL")]
    url: String,
    #[serde(rename = "ClientConfig")]
    client_config: Option<WsClientConfig>,
}

#[derive(Debug, Deserialize)]
struct WsClientConfig {
    #[serde(rename = "PingInterval", default = "default_ping_interval")]
    ping_interval: u64,
}

fn default_ping_interval() -> u64 {
    90
}

/// 探测飞书官方长连接入口（不建立长连接，仅验证 AppID/AppSecret 是否已开启飞书长连接事件订阅）。
pub async fn probe_ws_endpoint(cfg: &FeishuLiveConfig) -> Result<(String, u64), String> {
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| "http client init failed".to_string())?;
    let endpoint_url = format!("{}/callback/ws/endpoint", cfg.api_base.trim_end_matches('/'));
    let resp = http
        .post(&endpoint_url)
        .header("locale", "zh")
        .json(&json!({
            "AppID": cfg.app_id,
            "AppSecret": cfg.app_secret,
        }))
        .send()
        .await
        .map_err(|e| format!("feishu ws endpoint network error: {e}"))?;
    let body: WsEndpointResp = resp
        .json()
        .await
        .map_err(|_| "feishu ws endpoint returned invalid json".to_string())?;
    if body.code != 0 {
        return Err(format!("feishu ws endpoint rejected (code {}: {})", body.code, body.msg));
    }
    let data = body
        .data
        .ok_or_else(|| "feishu ws endpoint missing data".to_string())?;
    let ping_secs = data
        .client_config
        .map(|c| c.ping_interval.clamp(15, 180))
        .unwrap_or(90);
    Ok((data.url, ping_secs))
}

/// 在 `api-orchestrator` 后台常驻运行飞书官方 WebSocket 长连接客户端：
/// - 无需公网域名/ngrok，即可在本地实时接收飞书私聊绑定口令与指令（`WBBIND-...`、`我的任务`、`进度`、`帮助`）；
/// - 自动将事件交给 `PersonalFeishuBotService::handle_longconn_event` 鉴权去重并向飞书私聊回发消息。
pub fn spawn_feishu_longconn_supervisor(service: PersonalFeishuBotService) {
    tokio::spawn(async move {
        loop {
            let Some((conn_id, live_cfg, bot_name, bot_open_id)) =
                service.resolve_longconn_target().await
            else {
                service.set_longconn_idle().await;
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
            };

            match run_single_ws_session(&service, &conn_id, &live_cfg, bot_name, bot_open_id).await {
                Ok(()) => {
                    warn!(connection_id = %conn_id, "feishu long-connection closed cleanly; reconnecting in 5s");
                }
                Err(err) => {
                    warn!(connection_id = %conn_id, error = %err, "feishu long-connection interrupted; reconnecting in 10s");
                    service.set_longconn_error(&conn_id, &live_cfg.app_id, err).await;
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    continue;
                }
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
}

async fn run_single_ws_session(
    service: &PersonalFeishuBotService,
    connection_id: &str,
    cfg: &FeishuLiveConfig,
    bot_name: Option<String>,
    bot_open_id: Option<String>,
) -> Result<(), String> {
    let (ws_url, ping_secs) = probe_ws_endpoint(cfg).await?;
    let host = ws_url
        .split("://")
        .nth(1)
        .and_then(|s| s.split('/').next())
        .unwrap_or("msg-frontier.feishu.cn")
        .to_string();

    // 从 ws_url 提取 service_id（飞书 Ping 帧必须携带相同的 service_id）
    let service_id: i32 = ws_url
        .split('?')
        .nth(1)
        .and_then(|q| {
            q.split('&')
                .find_map(|pair| pair.strip_prefix("service_id="))
        })
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or(0);

    let (ws_stream, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .map_err(|e| format!("feishu wss connect failed: {e}"))?;
    let (mut sink, mut stream) = ws_stream.split();

    service
        .set_longconn_connected(
            connection_id,
            &cfg.app_id,
            bot_name.clone(),
            bot_open_id.clone(),
            &host,
        )
        .await;
    info!(
        connection_id = %connection_id,
        host = %host,
        ping_secs,
        "feishu official websocket long-connection established"
    );

    let mut ping_interval = tokio::time::interval(Duration::from_secs(ping_secs));
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = ping_interval.tick() => {
                let ping = Pbbp2Frame {
                    seq_id: 0,
                    log_id: 0,
                    service: service_id,
                    method: 0, // CONTROL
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
                let Some(Ok(msg)) = next_msg else {
                    break;
                };
                match msg {
                    Message::Binary(bytes) => {
                        let Some(frame) = Pbbp2Frame::decode(&bytes) else {
                            continue;
                        };
                        if frame.method == 0 {
                            debug!(msg_type = ?frame.header("type"), "received feishu ws control frame");
                            continue;
                        }
                        if frame.method == 1 {
                            let msg_type = frame.header("type").unwrap_or("");
                            let raw_json = String::from_utf8_lossy(&frame.payload).to_string();
                            debug!(msg_type, bytes = frame.payload.len(), "received feishu ws data frame");

                            if msg_type == "event" || msg_type == "card" {
                                if let Ok(parsed) = serde_json::from_str::<Value>(&raw_json) {
                                    service.record_longconn_event().await;
                                    let svc = service.clone();
                                    let cid = connection_id.to_string();
                                    let cfg_c = cfg.clone();
                                    tokio::spawn(async move {
                                        if let Err(err) = svc.handle_longconn_event(&cid, &cfg_c, &parsed).await {
                                            warn!(connection_id = %cid, error = %err, "feishu long-connection event handling failed");
                                        }
                                    });
                                }
                            }

                            // 立即返回 200 ACK 帧（飞书要求 3 秒内回包，否则重投）
                            let ack_payload = json!({ "code": 200 }).to_string().into_bytes();
                            let ack = Pbbp2Frame {
                                seq_id: frame.seq_id,
                                log_id: frame.log_id,
                                service: frame.service,
                                method: 1,
                                headers: frame.headers,
                                payload_encoding: frame.payload_encoding,
                                payload_type: frame.payload_type,
                                payload: ack_payload,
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

    service.set_longconn_disconnected().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_pbbp2_frame_codec() {
        let orig = Pbbp2Frame {
            seq_id: 42,
            log_id: 9001,
            service: 33554678,
            method: 1,
            headers: vec![
                ("type".to_string(), "event".to_string()),
                ("message_id".to_string(), "msg_123".to_string()),
            ],
            payload_encoding: "utf-8".to_string(),
            payload_type: "json".to_string(),
            payload: br#"{"ok":true}"#.to_vec(),
        };
        let encoded = orig.encode();
        let decoded = Pbbp2Frame::decode(&encoded).expect("decode pbbp2 frame");
        assert_eq!(decoded, orig);
        assert_eq!(decoded.header("type"), Some("event"));
    }
}
