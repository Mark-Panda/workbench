use std::collections::HashMap;
use std::time::{Duration, Instant};

use adk_rust::tool::mcp::{ConnectionFactory, McpAuth, McpToolset};
use reqwest::header::{HeaderName, HeaderValue};
use rmcp::ServiceExt;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ClientConfig, ErrorCode, ProtocolVersion,
};
use rmcp::service::{ClientInitializeError, RoleClient, RunningService};
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::AppError;

pub(super) type McpSessionToolset = McpToolset<ClientConfig>;
type McpSession = RunningService<RoleClient, ClientConfig>;

struct McpHttpConnection {
    http: reqwest::Client,
    transport: StreamableHttpClientTransportConfig,
}

impl McpHttpConnection {
    fn new(
        endpoint: &str,
        credential: Option<&str>,
        reinit_on_expired_session: bool,
    ) -> Result<Self, String> {
        let url = validate_mcp_endpoint_url(endpoint).map_err(|e| e.to_string())?;
        let mut transport = StreamableHttpClientTransportConfig::with_uri(url.as_str())
            .reinit_on_expired_session(reinit_on_expired_session);
        match build_adk_mcp_auth(credential) {
            McpAuth::Bearer(token) => transport = transport.auth_header(token),
            McpAuth::ApiKey { header, key } => {
                let name = HeaderName::try_from(header).map_err(|_| "MCP 认证头名称无效")?;
                let value = HeaderValue::try_from(key).map_err(|_| "MCP 认证头值无效")?;
                transport = transport.custom_headers(HashMap::from([(name, value)]));
            }
            McpAuth::None => {}
            McpAuth::OAuth2(_) => return Err("不支持此 MCP 认证方式".into()),
        }
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|_| "初始化 rmcp HTTP 客户端失败".to_string())?;
        Ok(Self { http, transport })
    }

    async fn handshake(&self) -> Result<McpSession, String> {
        let mut versions = ProtocolVersion::KNOWN_VERSIONS
            .iter()
            .rev()
            .cloned()
            .peekable();
        while let Some(protocol_version) = versions.next() {
            let transport = StreamableHttpClientTransport::with_client(
                self.http.clone(),
                self.transport.clone(),
            );
            let config = ClientConfig::default().with_protocol_version(protocol_version);
            match config.serve(transport).await {
                Ok(client) => return Ok(client),
                Err(ClientInitializeError::JsonRpcError(error))
                    if versions.peek().is_some()
                        && (error.code == ErrorCode::UNSUPPORTED_PROTOCOL_VERSION
                            || (error.code == ErrorCode::INVALID_REQUEST
                                && error
                                    .message
                                    .trim()
                                    .eq_ignore_ascii_case("unsupported protocol version"))) =>
                {
                    // This is a new initialization, never a replay of a tool call.
                    continue;
                }
                Err(error) => return Err(format!("rmcp Streamable HTTP 握手失败：{error}")),
            }
        }
        Err("未找到可用的 MCP 协议版本".into())
    }
}

#[async_trait::async_trait]
impl ConnectionFactory<ClientConfig> for McpHttpConnection {
    async fn create_connection(&self) -> Result<McpSession, String> {
        tokio::time::timeout(Duration::from_secs(15), self.handshake())
            .await
            .map_err(|_| "MCP 协议握手超时".to_string())?
    }
}

/// 从远端 MCP 服务通过官方 `rmcp` SDK 拉取的完整工具 Schema（含 JSON Schema inputSchema）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolSchema {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone)]
pub struct McpProbeOutcome {
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub protocol_version: Option<String>,
    pub tools: Vec<McpToolSchema>,
    pub latency_ms: u64,
}

#[derive(Debug, Clone)]
pub struct McpToolCallOutcome {
    pub ok: bool,
    pub is_error: bool,
    pub text_output: String,
    pub raw_result: Value,
    pub latency_ms: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ApprovedCallOutcome {
    Succeeded,
    Failed,
    NotRun,
    Unknown,
}

impl ApprovedCallOutcome {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::NotRun => "not_run",
            Self::Unknown => "outcome_unknown",
        }
    }
}

pub(super) async fn call_approved_mcp_once(
    endpoint: &str,
    credential: Option<&str>,
    tool: &str,
    arguments: &Value,
) -> (ApprovedCallOutcome, String) {
    use ApprovedCallOutcome::*;
    let not_run = || (NotRun, "未能建立已审批的 MCP 调用".to_string());
    let Some(arguments) = arguments.as_object() else {
        return not_run();
    };
    let Ok(connection) = McpHttpConnection::new(endpoint, credential, false) else {
        return not_run();
    };
    let Ok(client) = connection.create_connection().await else {
        return not_run();
    };
    // Do not let server-provided idempotency hints, reconnect or elicitation replay a write.
    let outcome = match tokio::time::timeout(
        Duration::from_secs(30),
        client.call_tool_once(
            CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments.clone()),
        ),
    )
    .await
    {
        Ok(Ok(CallToolResponse::Complete(result))) => {
            let outcome = if result.is_error == Some(true) {
                Failed
            } else {
                Succeeded
            };
            let text = result
                .structured_content
                .map(|value| value.to_string())
                .unwrap_or_else(|| {
                    result
                        .content
                        .iter()
                        .filter_map(|block| block.as_text())
                        .map(|part| part.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                });
            (outcome, text)
        }
        _ => (
            Unknown,
            "未收到确定回执，需核对外部动作；不会自动重试".into(),
        ),
    };
    let _ = tokio::time::timeout(Duration::from_secs(2), client.cancel()).await;
    outcome
}

/// 校验 MCP 端点安全性，拦截云元数据内网地址与非法协议。
pub fn validate_mcp_endpoint_url(endpoint_url: &str) -> Result<String, AppError> {
    let trimmed = endpoint_url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err(AppError::BadRequest(
            "MCP 端点地址必须为 http:// 或 https:// URL".to_string(),
        ));
    }
    if trimmed.contains("169.254.169.254") || trimmed.contains("metadata.google.internal") {
        return Err(AppError::Forbidden(
            "安全策略禁止访问云元数据内网地址".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

/// 解析用户加密存储的 MCP 凭据，映射为 `adk-rust` / `rmcp` 认证配置（避免重复拼接 `Bearer Bearer ...`）。
pub fn build_adk_mcp_auth(raw_secret: Option<&str>) -> McpAuth {
    let Some(raw) = raw_secret.map(str::trim).filter(|s| !s.is_empty()) else {
        return McpAuth::None;
    };
    let lower = raw.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("bearer ") {
        let offset = raw.len() - rest.len();
        let token = raw[offset..].trim();
        if token.is_empty() {
            McpAuth::None
        } else {
            McpAuth::bearer(token)
        }
    } else if lower.starts_with("basic ") {
        McpAuth::api_key("Authorization", raw)
    } else {
        McpAuth::bearer(raw)
    }
}

/// 使用官方 `rmcp` Streamable HTTP 客户端执行 MCP 握手、`peer_info` 读取与 `tools/list` 发现。
pub async fn probe_mcp_server_rmcp(
    endpoint_url: &str,
    raw_credential: Option<&str>,
) -> Result<McpProbeOutcome, String> {
    let t0 = Instant::now();
    let client = McpHttpConnection::new(endpoint_url, raw_credential, true)?
        .create_connection()
        .await?;

    let (server_name, server_version, protocol_version) = match client.peer_info() {
        Some(info) => (
            info.server_info.as_ref().map(|s| s.name.clone()),
            info.server_info.as_ref().map(|s| s.version.clone()),
            Some(info.protocol_version.to_string()),
        ),
        None => (None, None, None),
    };

    let raw_tools = client
        .list_all_tools()
        .await
        .map_err(|e| format!("rmcp tools/list 失败：{e}"))?;

    let tools = raw_tools
        .into_iter()
        .take(60)
        .map(|tool| {
            let input_schema = serde_json::to_value(tool.input_schema.as_ref())
                .ok()
                .filter(|v| v.is_object())
                .unwrap_or_else(|| {
                    json!({
                        "type": "object",
                        "properties": {},
                        "additionalProperties": true
                    })
                });
            McpToolSchema {
                name: tool.name.to_string(),
                description: tool
                    .description
                    .as_deref()
                    .unwrap_or("")
                    .chars()
                    .take(260)
                    .collect(),
                input_schema,
            }
        })
        .collect::<Vec<_>>();

    let _ = client.cancel().await;

    Ok(McpProbeOutcome {
        server_name,
        server_version,
        protocol_version,
        tools,
        latency_ms: t0.elapsed().as_millis() as u64,
    })
}

/// 将协商后的 rmcp 会话交给 ADK；重连也使用相同协商逻辑。
pub(super) async fn connect_adk_mcp_toolset(
    endpoint_url: &str,
    raw_credential: Option<&str>,
) -> Result<McpSessionToolset, String> {
    let factory = std::sync::Arc::new(McpHttpConnection::new(endpoint_url, raw_credential, true)?);
    let client = factory.create_connection().await?;
    Ok(McpToolset::new(client).with_connection_factory(factory))
}

/// 使用官方 `adk-rust` `McpToolset`（底层 `rmcp` `call_tool`）真实执行一次 MCP 工具调用。
pub(super) async fn execute_mcp_tool_on_toolset(
    toolset: &McpSessionToolset,
    tool_name: &str,
    arguments: &Value,
) -> McpToolCallOutcome {
    let t0 = Instant::now();
    let args_map = arguments.as_object().cloned().unwrap_or_default();
    match toolset.call_tool_value(tool_name, args_map).await {
        Ok(val) => {
            let latency_ms = t0.elapsed().as_millis() as i32;
            let is_error = val.get("error").is_some();
            let text_output = extract_mcp_value_text(&val);
            McpToolCallOutcome {
                ok: !is_error,
                is_error,
                text_output,
                raw_result: val,
                latency_ms,
            }
        }
        Err(err) => {
            let latency_ms = t0.elapsed().as_millis() as i32;
            let msg = format!("MCP 工具 `{tool_name}` 调用失败：{err}");
            McpToolCallOutcome {
                ok: false,
                is_error: true,
                text_output: msg.clone(),
                raw_result: json!({ "error": msg }),
                latency_ms,
            }
        }
    }
}

/// 按需建立临时 `adk-rust` / `rmcp` 连接并执行单次已获批准的 MCP 工具调用（用于四眼审批放行后断点续跑）。
pub async fn call_mcp_tool_oneshot(
    endpoint_url: &str,
    raw_credential: Option<&str>,
    tool_name: &str,
    arguments: &Value,
) -> McpToolCallOutcome {
    let t0 = Instant::now();
    let toolset = match connect_adk_mcp_toolset(endpoint_url, raw_credential).await {
        Ok(ts) => ts,
        Err(err) => {
            return McpToolCallOutcome {
                ok: false,
                is_error: true,
                text_output: err.clone(),
                raw_result: json!({ "error": err }),
                latency_ms: t0.elapsed().as_millis() as i32,
            };
        }
    };
    let outcome = execute_mcp_tool_on_toolset(&toolset, tool_name, arguments).await;
    toolset.cancellation_token().await.cancel();
    outcome
}

fn extract_mcp_value_text(val: &Value) -> String {
    if let Some(s) = val.as_str() {
        return s.to_string();
    }
    // `adk-tool` `McpToolset::call_tool_value` 将单段文本结果封装为 `{"output": "..."}`
    if let Some(txt) = val.get("output").and_then(Value::as_str) {
        return txt.to_string();
    }
    if let Some(arr) = val.get("content").and_then(Value::as_array) {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(txt) = item.get("text").and_then(Value::as_str) {
                if !txt.trim().is_empty() {
                    parts.push(txt.to_string());
                }
            } else {
                parts.push(item.to_string());
            }
        }
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    if let Some(txt) = val.get("result").and_then(Value::as_str) {
        return txt.to_string();
    }
    val.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::State,
        http::StatusCode,
        response::{IntoResponse, Response},
        routing::post,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::net::TcpListener;

    #[derive(Clone, Default)]
    struct Fixture {
        calls: Arc<AtomicUsize>,
        handshakes: Arc<AtomicUsize>,
        legacy: bool,
        invalid: bool,
    }

    async fn synthetic_mcp(State(fixture): State<Fixture>, Json(request): Json<Value>) -> Response {
        let id = &request["id"];
        match request["method"].as_str() {
            Some("initialize") => {
                fixture.handshakes.fetch_add(1, Ordering::SeqCst);
                let version = &request["params"]["protocolVersion"];
                if fixture.invalid || (fixture.legacy && version != "2025-03-26") {
                    let message = if fixture.invalid {
                        "invalid request"
                    } else {
                        "unsupported protocol version"
                    };
                    return Json(json!({"jsonrpc":"2.0", "id":id, "error":{
                        "code":-32600,"message":message
                    }}))
                    .into_response();
                }
                Json(json!({"jsonrpc":"2.0", "id":id, "result":{
                    "protocolVersion": version, "capabilities":{"tools":{}},
                    "serverInfo":{"name":"synthetic-fixture","version":"1"}
                }}))
                .into_response()
            }
            Some("notifications/initialized") => StatusCode::ACCEPTED.into_response(),
            Some("tools/list") => Json(json!({"jsonrpc":"2.0", "id":id, "result":{
                "tools":[{"name":"fixture_tool","inputSchema":{"type":"object"}}]
            }}))
            .into_response(),
            Some("tools/call") => {
                fixture.calls.fetch_add(1, Ordering::SeqCst);
                let effect = request["params"]["arguments"]["mode"].as_str();
                if effect == Some("lost_receipt") {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                Json(json!({"jsonrpc":"2.0", "id":id, "result":{
                    "content":[{"type":"text","text":"fixture receipt"}],
                    "isError": effect == Some("rejected")
                }}))
                .into_response()
            }
            _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
        }
    }

    async fn serve_fixture(fixture: Fixture) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/mcp", post(synthetic_mcp))
            .with_state(fixture);
        let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (endpoint, http)
    }

    #[tokio::test]
    async fn legacy_handshake_is_shared_by_probe_and_both_execution_paths() {
        let fixture = Fixture {
            legacy: true,
            ..Fixture::default()
        };
        let (endpoint, http) = serve_fixture(fixture.clone()).await;
        let probe = probe_mcp_server_rmcp(&endpoint, None).await.unwrap();
        assert_eq!(probe.protocol_version.as_deref(), Some("2025-03-26"));
        assert_eq!(probe.tools[0].name, "fixture_tool");
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);

        let result = call_mcp_tool_oneshot(&endpoint, None, "fixture_tool", &json!({})).await;
        assert!(result.ok, "{}", result.text_output);
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
        let (outcome, _) = call_approved_mcp_once(
            &endpoint,
            None,
            "fixture_tool",
            &json!({"mode":"lost_receipt"}),
        )
        .await;
        assert_eq!(outcome, ApprovedCallOutcome::Unknown);
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
        http.abort();
    }

    #[tokio::test]
    async fn does_not_negotiate_after_unrelated_invalid_request_error() {
        let fixture = Fixture {
            invalid: true,
            ..Fixture::default()
        };
        let (endpoint, http) = serve_fixture(fixture.clone()).await;
        assert!(probe_mcp_server_rmcp(&endpoint, None).await.is_err());
        assert_eq!(fixture.handshakes.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
        http.abort();
    }

    #[tokio::test]
    async fn approved_mcp_uses_real_http_and_never_resends_when_receipt_is_unknown() {
        let fixture = Fixture::default();
        let (endpoint, http) = serve_fixture(fixture.clone()).await;
        for (index, (mode, expected)) in [
            ("success", ApprovedCallOutcome::Succeeded),
            ("rejected", ApprovedCallOutcome::Failed),
            ("lost_receipt", ApprovedCallOutcome::Unknown),
        ]
        .into_iter()
        .enumerate()
        {
            let (outcome, _) =
                call_approved_mcp_once(&endpoint, None, "write_fixture", &json!({"mode":mode}))
                    .await;
            assert_eq!(outcome, expected);
            assert_eq!(fixture.calls.load(Ordering::SeqCst), index + 1);
        }
        let (outcome, _) =
            call_approved_mcp_once("invalid", None, "write_fixture", &json!({})).await;
        assert_eq!(outcome, ApprovedCallOutcome::NotRun);
        http.abort();
    }
}
