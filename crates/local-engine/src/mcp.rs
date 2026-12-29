use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use chrono::Utc;
use reqwest::header::{HeaderName, HeaderValue};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ClientConfig, ErrorCode, ProtocolVersion,
};
use rmcp::service::{ClientInitializeError, RoleClient, RunningService};
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
};
use rmcp::ServiceExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::SqlitePool;

use crate::crypto::SecretCipher;
use crate::error::{EngineError, EngineResult};

type McpSession = RunningService<RoleClient, ClientConfig>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolSchemaDto {
    pub name: String,
    pub description: String,
    #[serde(default = "default_tool_schema")]
    pub input_schema: Value,
}

fn default_tool_schema() -> Value {
    json!({
        "type": "object",
        "properties": {},
        "additionalProperties": true
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerDto {
    pub id: String,
    pub name: String,
    pub transport: String,
    pub endpoint_url: String,
    pub credential_present: bool,
    pub tool_policies: BTreeMap<String, String>,
    pub discovered_tools: Vec<McpToolSchemaDto>,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertMcpServerRequest {
    pub name: String,
    #[serde(default = "default_transport")]
    pub transport: String,
    pub endpoint_url: String,
    /// 只写不读，更新时留空保留旧凭据
    #[serde(default)]
    pub credential: Option<String>,
    #[serde(default)]
    pub tool_policies: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_transport() -> String {
    "streamable_http".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProbeMcpRequest {
    #[serde(default)]
    pub server_id: Option<String>,
    pub endpoint_url: String,
    #[serde(default)]
    pub credential: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpProbeResultDto {
    pub ok: bool,
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub protocol_version: Option<String>,
    pub latency_ms: u64,
    pub tools: Vec<McpToolSchemaDto>,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct ResolvedMcpServer {
    pub dto: McpServerDto,
    pub raw_credential: Option<String>,
}

#[derive(sqlx::FromRow)]
struct McpRow {
    id: String,
    name: String,
    transport: String,
    endpoint_url: String,
    credential_enc: Option<String>,
    tool_policies: String,
    discovered_tools: String,
    enabled: i64,
    created_at: String,
    updated_at: String,
}

impl From<McpRow> for McpServerDto {
    fn from(r: McpRow) -> Self {
        Self {
            id: r.id,
            name: r.name,
            transport: r.transport,
            endpoint_url: r.endpoint_url,
            credential_present: r
                .credential_enc
                .as_deref()
                .map(|s| !s.is_empty())
                .unwrap_or(false),
            tool_policies: serde_json::from_str(&r.tool_policies).unwrap_or_default(),
            discovered_tools: serde_json::from_str(&r.discovered_tools).unwrap_or_default(),
            enabled: r.enabled != 0,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

#[derive(Clone)]
pub struct McpService {
    pool: SqlitePool,
    cipher: SecretCipher,
}

impl McpService {
    pub fn new(pool: SqlitePool, cipher: SecretCipher) -> Self {
        Self { pool, cipher }
    }

    pub async fn list_servers(&self) -> EngineResult<Vec<McpServerDto>> {
        let rows: Vec<McpRow> = sqlx::query_as(
            "SELECT id, name, transport, endpoint_url, credential_enc, tool_policies, discovered_tools, enabled, created_at, updated_at
             FROM mcp_servers
             ORDER BY updated_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn get_server(&self, id: &str) -> EngineResult<McpServerDto> {
        let row: Option<McpRow> = sqlx::query_as(
            "SELECT id, name, transport, endpoint_url, credential_enc, tool_policies, discovered_tools, enabled, created_at, updated_at
             FROM mcp_servers WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(Into::into)
            .ok_or_else(|| EngineError::NotFound("未找到指定的 MCP 服务".to_string()))
    }

    pub async fn resolve_servers_by_ids(&self, ids: &[String]) -> EngineResult<Vec<ResolvedMcpServer>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<McpRow> = sqlx::query_as(
            "SELECT id, name, transport, endpoint_url, credential_enc, tool_policies, discovered_tools, enabled, created_at, updated_at
             FROM mcp_servers WHERE enabled = 1",
        )
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::new();
        for row in rows {
            if !ids.iter().any(|id| id == &row.id) {
                continue;
            }
            let raw_credential = row
                .credential_enc
                .as_deref()
                .filter(|s| !s.is_empty())
                .and_then(|enc| self.cipher.decrypt(enc).ok());
            out.push(ResolvedMcpServer {
                dto: row.into(),
                raw_credential,
            });
        }
        Ok(out)
    }

    pub async fn create_server(&self, req: UpsertMcpServerRequest) -> EngineResult<McpServerDto> {
        validate_mcp_request(&req)?;
        let id = format!("mcp_{}", ulid::Ulid::generate());
        let now = Utc::now().to_rfc3339();
        let cred_enc = req
            .credential
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|c| self.cipher.encrypt(c))
            .transpose()
            .map_err(|e| EngineError::Internal(e.to_string()))?;
        let policies_json = serde_json::to_string(&req.tool_policies)
            .map_err(|e| EngineError::Internal(e.to_string()))?;

        sqlx::query(
            "INSERT INTO mcp_servers
             (id, name, transport, endpoint_url, credential_enc, tool_policies, discovered_tools, enabled, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, '[]', ?, ?, ?)",
        )
        .bind(&id)
        .bind(req.name.trim())
        .bind(req.transport.trim())
        .bind(req.endpoint_url.trim())
        .bind(&cred_enc)
        .bind(&policies_json)
        .bind(if req.enabled { 1 } else { 0 })
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await
        .map_err(map_unique_mcp_err)?;

        self.get_server(&id).await
    }

    pub async fn update_server(
        &self,
        id: &str,
        req: UpsertMcpServerRequest,
    ) -> EngineResult<McpServerDto> {
        validate_mcp_request(&req)?;
        let current: Option<McpRow> = sqlx::query_as(
            "SELECT id, name, transport, endpoint_url, credential_enc, tool_policies, discovered_tools, enabled, created_at, updated_at
             FROM mcp_servers WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(existing) = current else {
            return Err(EngineError::NotFound("未找到指定的 MCP 服务".to_string()));
        };

        let next_cred_enc = match req.credential.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(c) => Some(
                self.cipher
                    .encrypt(c)
                    .map_err(|e| EngineError::Internal(e.to_string()))?,
            ),
            None => existing.credential_enc,
        };
        let policies_json = serde_json::to_string(&req.tool_policies)
            .map_err(|e| EngineError::Internal(e.to_string()))?;
        let now = Utc::now().to_rfc3339();

        sqlx::query(
            "UPDATE mcp_servers
             SET name = ?, transport = ?, endpoint_url = ?, credential_enc = ?, tool_policies = ?, enabled = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(req.name.trim())
        .bind(req.transport.trim())
        .bind(req.endpoint_url.trim())
        .bind(&next_cred_enc)
        .bind(&policies_json)
        .bind(if req.enabled { 1 } else { 0 })
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await
        .map_err(map_unique_mcp_err)?;

        self.get_server(id).await
    }

    pub async fn delete_server(&self, id: &str) -> EngineResult<()> {
        let res = sqlx::query("DELETE FROM mcp_servers WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(EngineError::NotFound("未找到指定的 MCP 服务".to_string()));
        }
        Ok(())
    }

    /// 探测 MCP Streamable HTTP 服务并拉取真实 `tools/list`，若传入 `server_id` 则同步缓存已发现的工具列表。
    pub async fn probe_server(&self, req: ProbeMcpRequest) -> EngineResult<McpProbeResultDto> {
        let endpoint = validate_mcp_endpoint_url(&req.endpoint_url)?;
        let stored_cred = if req.credential.as_deref().map(str::trim).unwrap_or("").is_empty() {
            if let Some(ref sid) = req.server_id {
                let enc: Option<Option<String>> =
                    sqlx::query_scalar("SELECT credential_enc FROM mcp_servers WHERE id = ?")
                        .bind(sid)
                        .fetch_optional(&self.pool)
                        .await?;
                enc.flatten().and_then(|e| self.cipher.decrypt(&e).ok())
            } else {
                None
            }
        } else {
            req.credential.clone()
        };

        let started = Instant::now();
        match probe_mcp_rmcp(&endpoint, stored_cred.as_deref()).await {
            Ok((server_name, server_version, protocol_version, tools)) => {
                if let Some(ref sid) = req.server_id {
                    let tools_json = serde_json::to_string(&tools).unwrap_or_else(|_| "[]".to_string());
                    let _ = sqlx::query(
                        "UPDATE mcp_servers SET discovered_tools = ?, updated_at = ? WHERE id = ?",
                    )
                    .bind(&tools_json)
                    .bind(Utc::now().to_rfc3339())
                    .bind(sid)
                    .execute(&self.pool)
                    .await;
                }
                Ok(McpProbeResultDto {
                    ok: true,
                    server_name,
                    server_version,
                    protocol_version,
                    latency_ms: started.elapsed().as_millis() as u64,
                    message: format!(
                        "MCP 握手成功，共发现 {} 个可用工具（{} ms）",
                        tools.len(),
                        started.elapsed().as_millis()
                    ),
                    tools,
                })
            }
            Err(err) => Ok(McpProbeResultDto {
                ok: false,
                server_name: None,
                server_version: None,
                protocol_version: None,
                latency_ms: started.elapsed().as_millis() as u64,
                tools: Vec::new(),
                message: err,
            }),
        }
    }

    pub async fn call_tool(
        &self,
        server: &ResolvedMcpServer,
        tool_name: &str,
        arguments: &Value,
    ) -> Result<String, String> {
        let policy = server
            .dto
            .tool_policies
            .get(tool_name)
            .map(String::as_str)
            .unwrap_or("read_only");
        if policy == "blocked" {
            return Err(format!("MCP 工具 `{tool_name}` 已被策略禁用拦截"));
        }
        call_mcp_tool_oneshot(
            &server.dto.endpoint_url,
            server.raw_credential.as_deref(),
            tool_name,
            arguments,
        )
        .await
    }
}

fn validate_mcp_request(req: &UpsertMcpServerRequest) -> EngineResult<()> {
    if req.name.trim().is_empty() {
        return Err(EngineError::BadRequest("MCP 服务名称不能为空".to_string()));
    }
    validate_mcp_endpoint_url(&req.endpoint_url)?;
    Ok(())
}

pub fn validate_mcp_endpoint_url(endpoint_url: &str) -> EngineResult<String> {
    let trimmed = endpoint_url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err(EngineError::BadRequest(
            "MCP 端点地址必须以 http:// 或 https:// 开头".to_string(),
        ));
    }
    if trimmed.contains("169.254.169.254") || trimmed.contains("metadata.google.internal") {
        return Err(EngineError::BadRequest(
            "安全策略禁止访问云元数据内网地址".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

fn map_unique_mcp_err(err: sqlx::Error) -> EngineError {
    if err.to_string().contains("UNIQUE constraint failed") {
        EngineError::Conflict("同名 MCP 服务已存在，请更换名称".to_string())
    } else {
        EngineError::Database(err)
    }
}

async fn connect_rmcp_session(
    endpoint: &str,
    credential: Option<&str>,
) -> Result<McpSession, String> {
    let mut transport = StreamableHttpClientTransportConfig::with_uri(endpoint)
        .reinit_on_expired_session(true);
    if let Some(raw) = credential.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = raw.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("bearer ") {
            let offset = raw.len() - rest.len();
            let token = raw[offset..].trim();
            if !token.is_empty() {
                transport = transport.auth_header(token.to_string());
            }
        } else if lower.starts_with("basic ") {
            let name = HeaderName::from_static("authorization");
            let value = HeaderValue::try_from(raw).map_err(|_| "MCP 认证头值无效".to_string())?;
            transport = transport.custom_headers(HashMap::from([(name, value)]));
        } else {
            transport = transport.auth_header(raw.to_string());
        }
    }

    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(6))
        .timeout(Duration::from_secs(25))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "初始化 rmcp HTTP 客户端失败".to_string())?;

    let mut versions = ProtocolVersion::KNOWN_VERSIONS
        .iter()
        .rev()
        .cloned()
        .peekable();
    while let Some(protocol_version) = versions.next() {
        let tr = StreamableHttpClientTransport::with_client(http.clone(), transport.clone());
        let cfg = ClientConfig::default().with_protocol_version(protocol_version);
        match tokio::time::timeout(Duration::from_secs(15), cfg.serve(tr)).await {
            Ok(Ok(client)) => return Ok(client),
            Ok(Err(ClientInitializeError::JsonRpcError(error)))
                if versions.peek().is_some()
                    && (error.code == ErrorCode::UNSUPPORTED_PROTOCOL_VERSION
                        || (error.code == ErrorCode::INVALID_REQUEST
                            && error
                                .message
                                .trim()
                                .eq_ignore_ascii_case("unsupported protocol version"))) =>
            {
                continue;
            }
            Ok(Err(err)) => return Err(format!("MCP Streamable HTTP 握手失败: {err}")),
            Err(_) => return Err("MCP 握手超时（15s）".to_string()),
        }
    }
    Err("未协商出兼容的 MCP 协议版本".to_string())
}

async fn probe_mcp_rmcp(
    endpoint: &str,
    credential: Option<&str>,
) -> Result<(Option<String>, Option<String>, Option<String>, Vec<McpToolSchemaDto>), String> {
    let client = connect_rmcp_session(endpoint, credential).await?;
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
        .map_err(|e| format!("MCP tools/list 失败: {e}"))?;
    let tools = raw_tools
        .into_iter()
        .take(60)
        .map(|t| {
            let input_schema = serde_json::to_value(t.input_schema.as_ref())
                .ok()
                .filter(|v| v.is_object())
                .unwrap_or_else(default_tool_schema);
            McpToolSchemaDto {
                name: t.name.to_string(),
                description: t
                    .description
                    .as_deref()
                    .unwrap_or("")
                    .chars()
                    .take(260)
                    .collect(),
                input_schema,
            }
        })
        .collect();
    let _ = tokio::time::timeout(Duration::from_secs(2), client.cancel()).await;
    Ok((server_name, server_version, protocol_version, tools))
}

async fn call_mcp_tool_oneshot(
    endpoint: &str,
    credential: Option<&str>,
    tool_name: &str,
    arguments: &Value,
) -> Result<String, String> {
    let args_map = arguments.as_object().cloned().unwrap_or_default();
    let client = connect_rmcp_session(endpoint, credential).await?;
    let result = tokio::time::timeout(
        Duration::from_secs(30),
        client.call_tool_once(CallToolRequestParams::new(tool_name.to_owned()).with_arguments(args_map)),
    )
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(2), client.cancel()).await;

    match result {
        Ok(Ok(CallToolResponse::Complete(res))) => {
            let text = res
                .structured_content
                .map(|v| v.to_string())
                .unwrap_or_else(|| {
                    res.content
                        .iter()
                        .filter_map(|block| block.as_text())
                        .map(|part| part.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                });
            if res.is_error == Some(true) {
                Err(if text.is_empty() {
                    format!("MCP 工具 `{tool_name}` 返回错误")
                } else {
                    text
                })
            } else {
                Ok(if text.is_empty() {
                    "执行成功（无文本输出）".to_string()
                } else {
                    text
                })
            }
        }
        Ok(Ok(_)) => Ok("MCP 工具任务已提交".to_string()),
        Ok(Err(err)) => Err(format!("MCP 工具 `{tool_name}` 调用失败: {err}")),
        Err(_) => Err(format!("MCP 工具 `{tool_name}` 调用超时（30s）")),
    }
}
