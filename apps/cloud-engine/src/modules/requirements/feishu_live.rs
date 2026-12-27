use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tokio::sync::RwLock;
use tracing::{debug, warn};

use crate::config::FeishuLiveConfig;
use crate::modules::requirements::connectors::{
    valid_feishu_token, BaseRecordFields, BaseUpsertReceipt, ConnectorError, DocxRevisionSnapshot,
    DraftCaseProposal, FeishuBaseClient, FeishuDocumentInput, FeishuDocxClient, PrdMindmapTree,
};

const REQUIRED_BASE_TEXT_FIELDS: &[&str] = &[
    "operation_key",
    "case_id",
    "acceptance_id",
    "case_title",
    "case_revision",
    "steps_spec",
    "sync_status",
];

#[derive(Clone)]
struct CachedTenantToken {
    token: String,
    expires_at: Instant,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct FeishuProbeResult {
    pub ok: bool,
    pub bot_name: Option<String>,
    pub bot_open_id: Option<String>,
    pub detail: String,
}

/// 真实飞书企业自建应用认证客户端（仅在云端内存缓存 tenant_access_token，严禁输出到日志或响应）。
#[derive(Clone)]
pub struct FeishuAuthClient {
    http: reqwest::Client,
    api_base: String,
    app_id: String,
    app_secret: String,
    mindnote_template_token: Option<String>,
    token_cache: Arc<RwLock<Option<CachedTenantToken>>>,
}

impl FeishuAuthClient {
    pub fn new(cfg: &FeishuLiveConfig) -> Result<Self, ConnectorError> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(25))
            .build()
            .map_err(|_| {
                ConnectorError::Unavailable("failed to initialize feishu http client".to_string())
            })?;
        Ok(Self {
            http,
            api_base: cfg.api_base.trim_end_matches('/').to_string(),
            app_id: cfg.app_id.clone(),
            app_secret: cfg.app_secret.clone(),
            mindnote_template_token: cfg.mindnote_template_token.clone(),
            token_cache: Arc::new(RwLock::new(None)),
        })
    }

    pub fn mindnote_template_token(&self) -> Option<&str> {
        self.mindnote_template_token.as_deref()
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    pub fn api_base(&self) -> &str {
        &self.api_base
    }

    pub async fn tenant_access_token(&self) -> Result<String, ConnectorError> {
        {
            let guard = self.token_cache.read().await;
            if let Some(cached) = guard.as_ref() {
                if Instant::now() + Duration::from_secs(120) < cached.expires_at {
                    return Ok(cached.token.clone());
                }
            }
        }

        let url = format!(
            "{}/open-apis/auth/v3/tenant_access_token/internal",
            self.api_base
        );
        let resp = self
            .http
            .post(&url)
            .json(&json!({
                "app_id": self.app_id,
                "app_secret": self.app_secret,
            }))
            .send()
            .await
            .map_err(classify_read_error)?;

        let status = resp.status();
        let body: TenantTokenResponse = resp.json().await.map_err(|_| {
            ConnectorError::Unavailable(format!(
                "feishu auth invalid response payload (http {})",
                status.as_u16()
            ))
        })?;

        if !status.is_success() || body.code != 0 {
            return Err(ConnectorError::Unavailable(format!(
                "feishu auth rejected (http {}, code {})",
                status.as_u16(),
                body.code
            )));
        }

        let token = body.tenant_access_token.ok_or_else(|| {
            ConnectorError::Unavailable("feishu auth missing tenant token".to_string())
        })?;
        let ttl = body.expire.unwrap_or(7200).max(300) as u64;
        let expires_at = Instant::now() + Duration::from_secs(ttl);

        let mut guard = self.token_cache.write().await;
        *guard = Some(CachedTenantToken {
            token: token.clone(),
            expires_at,
        });
        debug!(ttl_secs = ttl, "refreshed feishu tenant access token");
        Ok(token)
    }

    /// 以只读接口检测飞书应用凭据与机器人可用性（不返回任何密钥明文）。
    pub async fn probe_connection(&self) -> FeishuProbeResult {
        let token = match self.tenant_access_token().await {
            Ok(t) => t,
            Err(err) => {
                return FeishuProbeResult {
                    ok: false,
                    bot_name: None,
                    bot_open_id: None,
                    detail: format_connector_err(&err),
                };
            }
        };

        let url = format!("{}/open-apis/bot/v3/info", self.api_base);
        let resp = match self.http.get(&url).bearer_auth(&token).send().await {
            Ok(r) => r,
            Err(err) => {
                return FeishuProbeResult {
                    ok: false,
                    bot_name: None,
                    bot_open_id: None,
                    detail: format_connector_err(&classify_read_error(err)),
                };
            }
        };

        let status = resp.status();
        let body: Result<BotInfoEnvelope, _> = resp.json().await;
        match body {
            Ok(env) if status.is_success() && env.code == 0 => {
                let bot = env.bot.unwrap_or_default();
                FeishuProbeResult {
                    ok: true,
                    bot_name: bot.app_name,
                    bot_open_id: bot.open_id,
                    detail: "feishu tenant token and bot info verified".to_string(),
                }
            }
            Ok(env) => FeishuProbeResult {
                ok: false,
                bot_name: None,
                bot_open_id: None,
                detail: format!(
                    "feishu bot/v3/info failed (http {}, code {})",
                    status.as_u16(),
                    env.code
                ),
            },
            Err(_) => FeishuProbeResult {
                ok: false,
                bot_name: None,
                bot_open_id: None,
                detail: format!(
                    "feishu bot/v3/info invalid payload (http {})",
                    status.as_u16()
                ),
            },
        }
    }
}

/// 真实飞书 Docx / Wiki 文档读取适配器。
#[derive(Clone)]
pub struct LiveFeishuDocxClient {
    auth: FeishuAuthClient,
}

impl LiveFeishuDocxClient {
    pub fn new(auth: FeishuAuthClient) -> Self {
        Self { auth }
    }

    async fn resolve_wiki_node(
        &self,
        access_token: &str,
        wiki_token: &str,
    ) -> Result<(String, String), ConnectorError> {
        let url = format!("{}/open-apis/wiki/v2/spaces/get_node", self.auth.api_base());
        let resp = self
            .auth
            .http()
            .get(&url)
            .query(&[("token", wiki_token)])
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(classify_read_error)?;
        let status = resp.status();
        let body: FeishuEnvelope<WikiNodeData> = resp.json().await.map_err(|_| {
            ConnectorError::Unavailable(format!(
                "feishu wiki get_node invalid response (http {})",
                status.as_u16()
            ))
        })?;
        if !status.is_success() || body.code != 0 {
            if body.code == 99991672 {
                return Err(ConnectorError::Unavailable(
                    "飞书拒绝了工作台的应用身份（99991672）。请在飞书开放平台的「应用身份权限」中开通 wiki:node:read 或 wiki:wiki:readonly 并确认已生效；仅开通用户身份权限无法导入。".to_owned(),
                ));
            }
            return Err(ConnectorError::Unavailable(format!(
                "飞书知识库节点读取失败（HTTP {}，飞书错误码 {}）。请检查节点是否存在，以及应用是否有权访问该知识库。",
                status.as_u16(),
                body.code
            )));
        }
        let node = body
            .data
            .and_then(|d| d.node)
            .ok_or_else(|| ConnectorError::Unavailable("feishu wiki node not found".to_string()))?;
        if !valid_feishu_token(&node.obj_token) {
            return Err(ConnectorError::Unavailable(
                "飞书知识库节点未返回有效的文档标识".to_owned(),
            ));
        }
        if node.obj_type == "mindnote" {
            return Ok((node.obj_token, "wiki_mindnote".to_string()));
        }
        if node.obj_type != "docx" {
            return Err(ConnectorError::Unavailable(format!(
                "unsupported feishu wiki obj_type '{}', expected docx or mindnote",
                node.obj_type
            )));
        }
        Ok((node.obj_token, "wiki".to_string()))
    }

    async fn fetch_mindnote_as_snapshot(
        &self,
        access_token: &str,
        mindnote_token: &str,
        source_kind: String,
        revision: &str,
    ) -> Result<DocxRevisionSnapshot, ConnectorError> {
        let url = format!(
            "{}/open-apis/mindnote/v1/mindnotes/{}/nodes",
            self.auth.api_base(),
            mindnote_token
        );
        let resp = self
            .auth
            .http()
            .get(&url)
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(classify_read_error)?;
        let body: Value = resp.json().await.map_err(|_| {
            ConnectorError::Unavailable("feishu mindnote nodes invalid payload".to_string())
        })?;
        if body.get("code").and_then(Value::as_i64) != Some(0) {
            return Err(ConnectorError::Unavailable(format!(
                "feishu mindnote read failed (code {:?})",
                body.get("code")
            )));
        }
        let nodes = body
            .pointer("/data/nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut lines = Vec::new();
        let mut title = format!("飞书思维导图 ({mindnote_token})");
        for (idx, n) in nodes.iter().enumerate() {
            let text = extract_mindnote_rich_text(n.get("texts"));
            let note = extract_mindnote_rich_text(n.get("notes"));
            if idx == 0 && !text.is_empty() {
                title = text.clone();
            }
            if !text.is_empty() {
                if note.is_empty() {
                    lines.push(format!("- {text}"));
                } else {
                    lines.push(format!("- {text}（备注：{note}）"));
                }
            }
        }
        let raw_content = if lines.is_empty() {
            format!("# {title}\n（空白飞书思维导图）")
        } else {
            format!("# {title}\n{}", lines.join("\n"))
        };
        let acceptance_ids = extract_acceptance_ids(&raw_content);
        Ok(DocxRevisionSnapshot {
            doc_token: mindnote_token.to_string(),
            source_kind,
            revision: revision.to_string(),
            title,
            raw_content,
            acceptance_ids,
        })
    }

    async fn resolve_drive_folder_and_mindnote_template(
        &self,
        access_token: &str,
    ) -> (Option<String>, Option<String>) {
        let mut folder_token: Option<String> = None;
        let mut discovered_tpl: Option<String> = None;
        if let Ok(resp) = self
            .auth
            .http()
            .get(format!(
                "{}/open-apis/drive/v1/files?page_size=50",
                self.auth.api_base()
            ))
            .bearer_auth(access_token)
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<Value>().await {
                    if let Some(files) = val.pointer("/data/files").and_then(Value::as_array) {
                        for f in files {
                            if folder_token.is_none() {
                                if let Some(pt) = f.get("parent_token").and_then(Value::as_str) {
                                    if !pt.is_empty() {
                                        folder_token = Some(pt.to_string());
                                    }
                                }
                            }
                            if f.get("type").and_then(Value::as_str) == Some("mindnote") {
                                let name = f.get("name").and_then(Value::as_str).unwrap_or("");
                                let tok = f.get("token").and_then(Value::as_str).unwrap_or("");
                                if !tok.is_empty()
                                    && (name.contains("模板") || discovered_tpl.is_none())
                                {
                                    discovered_tpl = Some(tok.to_string());
                                    if name.contains("模板") {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        let template_token = self
            .auth
            .mindnote_template_token()
            .map(str::to_string)
            .or(discovered_tpl);
        (folder_token, template_token)
    }

    async fn post_mindnote_nodes(
        &self,
        access_token: &str,
        mindnote_token: &str,
        nodes: Vec<Value>,
    ) -> Result<Vec<String>, ConnectorError> {
        if nodes.is_empty() {
            return Ok(Vec::new());
        }
        let client_token = format!("wb-mn-{}", ulid::Ulid::generate());
        let resp = self
            .auth
            .http()
            .post(format!(
                "{}/open-apis/mindnote/v1/mindnotes/{}/nodes",
                self.auth.api_base(),
                mindnote_token
            ))
            .bearer_auth(access_token)
            .json(&json!({
                "client_token": client_token,
                "nodes": nodes
            }))
            .send()
            .await
            .map_err(classify_read_error)?;
        let body: Value = resp.json().await.map_err(|_| {
            ConnectorError::Unavailable("feishu mindnote create nodes invalid json".to_string())
        })?;
        if body.get("code").and_then(Value::as_i64) != Some(0) {
            warn!(
                mindnote_token = %mindnote_token,
                code = ?body.get("code"),
                msg = ?body.get("msg"),
                "feishu mindnote create nodes returned non-zero code"
            );
            return Err(ConnectorError::Unavailable(format!(
                "feishu mindnote create nodes failed (code {:?})",
                body.get("code")
            )));
        }
        let ids = body
            .pointer("/data/ids")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if ids.len() != nodes.len() || ids.iter().any(|id| id.is_empty()) {
            return Err(ConnectorError::Unavailable("feishu mindnote node receipt incomplete".into()));
        }
        Ok(ids)
    }

    async fn post_all_mindnote_nodes(
        &self,
        access_token: &str,
        mindnote_token: &str,
        nodes: &[Value],
    ) -> Result<Vec<String>, ConnectorError> {
        let mut ids = Vec::with_capacity(nodes.len());
        for batch in nodes.chunks(40) {
            ids.extend(self.post_mindnote_nodes(access_token, mindnote_token, batch.to_vec()).await?);
        }
        Ok(ids)
    }
}

#[async_trait]
impl FeishuDocxClient for LiveFeishuDocxClient {
    async fn fetch_revision(
        &self,
        doc_token: &str,
        revision: &str,
    ) -> Result<DocxRevisionSnapshot, ConnectorError> {
        let input = FeishuDocumentInput::parse(doc_token)
            .map_err(|detail| ConnectorError::Unavailable(detail.to_owned()))?;
        let access_token = self.auth.tenant_access_token().await?;
        let (resolved_doc_id, source_kind) = if input.is_wiki {
            self.resolve_wiki_node(&access_token, &input.token).await?
        } else {
            (input.token, "docx".to_owned())
        };

        if source_kind == "wiki_mindnote" {
            return self
                .fetch_mindnote_as_snapshot(&access_token, &resolved_doc_id, source_kind, revision)
                .await;
        }

        let meta_url = format!(
            "{}/open-apis/docx/v1/documents/{}",
            self.auth.api_base(),
            resolved_doc_id
        );
        let meta_resp = self
            .auth
            .http()
            .get(&meta_url)
            .bearer_auth(&access_token)
            .send()
            .await
            .map_err(classify_read_error)?;
        let meta_status = meta_resp.status();
        let meta_env: FeishuEnvelope<DocxMetaData> = meta_resp.json().await.map_err(|_| {
            ConnectorError::Unavailable(format!(
                "feishu docx meta invalid payload (http {})",
                meta_status.as_u16()
            ))
        })?;
        if !meta_status.is_success() || meta_env.code != 0 {
            return Err(ConnectorError::Unavailable(format!(
                "feishu docx meta failed (http {}, code {})",
                meta_status.as_u16(),
                meta_env.code
            )));
        }
        let doc = meta_env.data.and_then(|d| d.document).ok_or_else(|| {
            ConnectorError::Unavailable("feishu docx meta missing document body".to_string())
        })?;

        let content_url = format!(
            "{}/open-apis/docx/v1/documents/{}/raw_content",
            self.auth.api_base(),
            resolved_doc_id
        );
        let content_resp = self
            .auth
            .http()
            .get(&content_url)
            .bearer_auth(&access_token)
            .send()
            .await
            .map_err(classify_read_error)?;
        let content_status = content_resp.status();
        let content_env: FeishuEnvelope<DocxRawContentData> =
            content_resp.json().await.map_err(|_| {
                ConnectorError::Unavailable(format!(
                    "feishu docx raw_content invalid payload (http {})",
                    content_status.as_u16()
                ))
            })?;
        if !content_status.is_success() || content_env.code != 0 {
            return Err(ConnectorError::Unavailable(format!(
                "feishu docx raw_content failed (http {}, code {})",
                content_status.as_u16(),
                content_env.code
            )));
        }
        let raw_content = content_env.data.map(|d| d.content).unwrap_or_default();
        if raw_content.trim().is_empty() {
            return Err(ConnectorError::Unavailable(
                "feishu docx document content is empty".to_string(),
            ));
        }

        let effective_revision = if revision.eq_ignore_ascii_case("latest") {
            format!("rev-{}", doc.revision_id)
        } else {
            revision.to_string()
        };
        let acceptance_ids = extract_acceptance_ids(&raw_content);
        let title = if doc.title.trim().is_empty() {
            format!("Feishu Docx ({resolved_doc_id})")
        } else {
            doc.title
        };

        Ok(DocxRevisionSnapshot {
            doc_token: resolved_doc_id,
            source_kind,
            revision: effective_revision,
            title,
            raw_content,
            acceptance_ids,
        })
    }

    /// 真实调用飞书 OpenAPI 创建带原生白板思维导图（PlantUML `@startmindmap`）的飞书云文档。
    async fn create_mindmap_board(
        &self,
        title: &str,
        plantuml_mindmap: &str,
    ) -> Result<Option<(String, String, String)>, ConnectorError> {
        let token = self.auth.tenant_access_token().await?;

        // 优先查找应用云空间现有目录 token，确保思维导图文档落盘在与需求/多维表格相同的可见目录中
        let folder_token = self
            .auth
            .http()
            .get(format!(
                "{}/open-apis/drive/v1/files?page_size=5",
                self.auth.api_base()
            ))
            .bearer_auth(&token)
            .send()
            .await
            .ok()
            .filter(|resp| resp.status().is_success());
        let resolved_folder = if let Some(resp) = folder_token {
            resp.json::<Value>().await.ok().and_then(|v| {
                v.get("data")?
                    .get("files")?
                    .as_array()?
                    .first()?
                    .get("parent_token")?
                    .as_str()
                    .map(str::to_string)
            })
        } else {
            None
        };

        let mut create_body = json!({ "title": title });
        if let Some(ft) = resolved_folder.filter(|s| !s.is_empty()) {
            create_body["folder_token"] = json!(ft);
        }

        let create_resp = self
            .auth
            .http()
            .post(format!(
                "{}/open-apis/docx/v1/documents",
                self.auth.api_base()
            ))
            .bearer_auth(&token)
            .json(&create_body)
            .send()
            .await
            .map_err(classify_read_error)?;
        let create_json: Value = create_resp.json().await.map_err(|_| {
            ConnectorError::Unavailable("feishu create mindmap docx invalid json".to_string())
        })?;
        if create_json.get("code").and_then(Value::as_i64) != Some(0) {
            warn!(
                code = ?create_json.get("code"),
                "feishu create mindmap docx rejected"
            );
            return Ok(None);
        }
        let doc_id = match create_json
            .pointer("/data/document/document_id")
            .and_then(Value::as_str)
        {
            Some(id) if !id.is_empty() => id.to_string(),
            _ => return Ok(None),
        };

        // 插入原生飞书白板块（block_type = 43）
        let blk_resp = self
            .auth
            .http()
            .post(format!(
                "{}/open-apis/docx/v1/documents/{}/blocks/{}/children",
                self.auth.api_base(),
                doc_id,
                doc_id
            ))
            .bearer_auth(&token)
            .json(&json!({
                "children": [{ "block_type": 43, "board": {} }]
            }))
            .send()
            .await
            .map_err(classify_read_error)?;
        let blk_json: Value = blk_resp.json().await.map_err(|_| {
            ConnectorError::Unavailable("feishu create whiteboard block invalid json".to_string())
        })?;
        let wb_token = match blk_json
            .pointer("/data/children/0/board/token")
            .and_then(Value::as_str)
        {
            Some(t) if !t.is_empty() => t.to_string(),
            _ => {
                warn!(doc_id = %doc_id, "feishu whiteboard block missing token");
                return Ok(Some((
                    doc_id.clone(),
                    String::new(),
                    format!("https://my.feishu.cn/docx/{doc_id}"),
                )));
            }
        };

        // 将 PlantUML 思维导图渲染至该飞书白板（syntax_type=1 PlantUML, style_type=1 经典风格）
        let puml_resp = self
            .auth
            .http()
            .post(format!(
                "{}/open-apis/board/v1/whiteboards/{}/nodes/plantuml",
                self.auth.api_base(),
                wb_token
            ))
            .bearer_auth(&token)
            .json(&json!({
                "plant_uml_code": plantuml_mindmap,
                "style_type": 1,
                "syntax_type": 1
            }))
            .send()
            .await;
        if let Ok(r) = puml_resp {
            if let Ok(v) = r.json::<Value>().await {
                if v.get("code").and_then(Value::as_i64) != Some(0) {
                    warn!(
                        wb_token = %wb_token,
                        code = ?v.get("code"),
                        "feishu whiteboard plantuml mindmap returned non-zero code"
                    );
                }
            }
        }

        let url = format!("https://my.feishu.cn/docx/{doc_id}");
        debug!(doc_id = %doc_id, wb_token = %wb_token, "created live feishu mindmap board document");
        Ok(Some((doc_id, wb_token, url)))
    }

    /// 创建真实飞书原生思维笔记（Mindnote，`/mindnotes/{token}`，与飞书思维导图完全一致的格式）：
    /// 1) 从应用云空间空白 Mindnote 模板复制出新文档，并授予本租户内可编辑权限；
    /// 2) 逐层调用 `POST /open-apis/mindnote/v1/mindnotes/{token}/nodes` 写入：
    ///    根节点（需求主题）→ 功能模块（蓝）→ 测试场景（青）→ 叶子用例（按 P0/P1/P2 高亮 + 备注前置条件）→ 具体执行步骤与预期断言。
    /// 若当前租户尚未配置 Mindnote 空白模板，自动平滑回退到飞书白板思维导图。
    async fn create_feishu_mindnote(
        &self,
        title: &str,
        tree: &PrdMindmapTree,
        proposals: &[DraftCaseProposal],
    ) -> Result<Option<(String, String, String)>, ConnectorError> {
        let token = self.auth.tenant_access_token().await?;
        let (folder_token, template_token) = self
            .resolve_drive_folder_and_mindnote_template(&token)
            .await;
        let Some(tpl_token) = template_token else {
            warn!(
                "no feishu mindnote template token available; falling back to whiteboard plantuml"
            );
            return self.create_mindmap_board(title, &tree.to_plantuml()).await;
        };

        // 1. 复制空白 Mindnote 模板生成全新的真实飞书思维导图文档
        let mut copy_body = json!({
            "name": title,
            "type": "mindnote"
        });
        if let Some(ft) = folder_token.filter(|s| !s.is_empty()) {
            copy_body["folder_token"] = json!(ft);
        }
        let copy_resp = self
            .auth
            .http()
            .post(format!(
                "{}/open-apis/drive/v1/files/{}/copy",
                self.auth.api_base(),
                tpl_token
            ))
            .bearer_auth(&token)
            .json(&copy_body)
            .send()
            .await
            .map_err(classify_read_error)?;
        let copy_json: Value = copy_resp.json().await.map_err(|_| {
            ConnectorError::Unavailable("feishu copy mindnote template invalid json".to_string())
        })?;
        if copy_json.get("code").and_then(Value::as_i64) != Some(0) {
            warn!(
                tpl_token = %tpl_token,
                code = ?copy_json.get("code"),
                msg = ?copy_json.get("msg"),
                "feishu copy mindnote template failed; falling back to whiteboard"
            );
            return self.create_mindmap_board(title, &tree.to_plantuml()).await;
        }
        let mindnote_token = match copy_json
            .pointer("/data/file/token")
            .and_then(Value::as_str)
        {
            Some(t) if !t.is_empty() => t.to_string(),
            _ => return self.create_mindmap_board(title, &tree.to_plantuml()).await,
        };
        let mindnote_url = copy_json
            .pointer("/data/file/url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("https://my.feishu.cn/mindnotes/{mindnote_token}"));

        // 2. 设置租户内链接可编辑权限，确保打开链接即可协作查看/编辑思维导图
        let _ = self
            .auth
            .http()
            .patch(format!(
                "{}/open-apis/drive/v2/permissions/{}/public?type=mindnote",
                self.auth.api_base(),
                mindnote_token
            ))
            .bearer_auth(&token)
            .json(&json!({
                "external_access_entity": "closed",
                "security_entity": "anyone_can_view",
                "comment_entity": "anyone_can_view",
                "share_entity": "anyone",
                "manage_collaborator_entity": "collaborator_can_view",
                "link_share_entity": "tenant_editable",
                "copy_entity": "anyone_can_view"
            }))
            .send()
            .await;

        // 3. 获取新建思维导图的根节点 ID
        let list_resp = self
            .auth
            .http()
            .get(format!(
                "{}/open-apis/mindnote/v1/mindnotes/{}/nodes",
                self.auth.api_base(),
                mindnote_token
            ))
            .bearer_auth(&token)
            .send()
            .await
            .map_err(classify_read_error)?;
        let list_json: Value = list_resp.json().await.map_err(|_| {
            ConnectorError::Unavailable("feishu list mindnote root invalid json".to_string())
        })?;
        let root_node_id = match list_json
            .pointer("/data/nodes/0/node_id")
            .and_then(Value::as_str)
        {
            Some(id) if !id.is_empty() => id.to_string(),
            _ => {
                warn!(mindnote_token = %mindnote_token, "feishu mindnote root node missing");
                return Ok(Some((mindnote_token, String::new(), mindnote_url)));
            }
        };

        let proposals_by_acc: HashMap<&str, &DraftCaseProposal> = proposals
            .iter()
            .map(|p| (p.acceptance_id.as_str(), p))
            .collect();

        // 4. 第 1 批：更新根节点主题 + 创建全部「一级功能模块」节点
        let mut level1_nodes = vec![json!({
            "node_id": root_node_id,
            "texts": mindnote_text(&tree.root),
            "notes": mindnote_text("由 AI Workbench 需求拆分 Agent 自动生成，并同步映射至飞书多维表格")
        })];
        for m in &tree.modules {
            level1_nodes.push(json!({
                "parent_id": root_node_id,
                "texts": mindnote_text(&m.title),
                "highlight": "blue"
            }));
        }
        let level1_ids = self
            .post_all_mindnote_nodes(&token, &mindnote_token, &level1_nodes)
            .await?;

        // 5. 第 2 批：在各功能模块下创建全部「二级测试场景」节点
        let mut level2_nodes = Vec::new();
        let mut level2_meta: Vec<(usize, usize)> = Vec::new();
        for (mi, m) in tree.modules.iter().enumerate() {
            let Some(mod_node_id) = level1_ids.get(mi + 1) else {
                continue;
            };
            for (si, s) in m.scenarios.iter().enumerate() {
                level2_nodes.push(json!({
                    "parent_id": mod_node_id,
                    "texts": mindnote_text(&s.title),
                    "highlight": "cyan"
                }));
                level2_meta.push((mi, si));
            }
        }
        let level2_ids = self
            .post_all_mindnote_nodes(&token, &mindnote_token, &level2_nodes)
            .await?;

        // 6. 第 3 批：在各测试场景下创建全部「三级测试用例」节点（带优先级高亮与前置条件备注）
        let mut level3_nodes = Vec::new();
        let mut level3_accs: Vec<String> = Vec::new();
        for (idx, (mi, si)) in level2_meta.iter().enumerate() {
            let Some(scen_node_id) = level2_ids.get(idx) else {
                continue;
            };
            for c in &tree.modules[*mi].scenarios[*si].cases {
                let prio_color = match c.priority.trim().to_ascii_uppercase().as_str() {
                    "P0" => "red",
                    "P1" => "yellow",
                    _ => "olive",
                };
                let label = format!(
                    "[{}][{}][{}] {}",
                    c.acceptance_id, c.priority, c.platform, c.title
                );
                let mut node = json!({
                    "parent_id": scen_node_id,
                    "texts": mindnote_text(&label),
                    "highlight": prio_color,
                    "finish": false
                });
                if let Some(prop) = proposals_by_acc.get(c.acceptance_id.as_str()) {
                    if let Some(pre) = prop
                        .preconditions
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        node["notes"] = mindnote_text(&format!("前置条件：{pre}"));
                    }
                }
                level3_nodes.push(node);
                level3_accs.push(c.acceptance_id.clone());
            }
        }
        let level3_ids = self
            .post_all_mindnote_nodes(&token, &mindnote_token, &level3_nodes)
            .await?;

        // 7. 第 4 批：在每条测试用例下挂载「前置条件」与「测试步骤 + 预期结果」子节点，完整呈现测试思维导图细节
        let mut level4_nodes = Vec::new();
        for (idx, acc_id) in level3_accs.iter().enumerate() {
            let Some(case_node_id) = level3_ids.get(idx) else {
                continue;
            };
            let Some(prop) = proposals_by_acc.get(acc_id.as_str()) else {
                continue;
            };
            if let Some(pre) = prop
                .preconditions
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                level4_nodes.push(json!({
                    "parent_id": case_node_id,
                    "texts": mindnote_text(&format!("前置条件：{pre}")),
                    "highlight": "grey"
                }));
            }
            if let Some(steps) = prop.steps_spec.as_array() {
                for (step_idx, step) in steps.iter().enumerate() {
                    let step_no = step
                        .get("step")
                        .and_then(Value::as_u64)
                        .unwrap_or((step_idx + 1) as u64);
                    let detail = step
                        .get("detail")
                        .and_then(Value::as_str)
                        .or_else(|| step.get("action").and_then(Value::as_str))
                        .unwrap_or("执行操作")
                        .trim();
                    let assertion = step
                        .get("assertion")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let step_text = match assertion {
                        Some(exp) => format!("步骤 {step_no}：{detail} ｜ 预期：{exp}"),
                        None => format!("步骤 {step_no}：{detail}"),
                    };
                    level4_nodes.push(json!({
                        "parent_id": case_node_id,
                        "texts": mindnote_text(&step_text)
                    }));
                }
            }
        }
        // 分批写入避免单次请求节点过多
        self.post_all_mindnote_nodes(&token, &mindnote_token, &level4_nodes).await?;

        debug!(
            mindnote_token = %mindnote_token,
            modules = tree.modules.len(),
            cases = level3_ids.len(),
            step_nodes = level4_nodes.len(),
            "created native feishu mindnote test-case mindmap"
        );
        Ok(Some((mindnote_token, root_node_id, mindnote_url)))
    }
}

fn mindnote_text(content: &str) -> Value {
    json!([{
        "element_type": "text",
        "text": { "content": content }
    }])
}

fn extract_mindnote_rich_text(field: Option<&Value>) -> String {
    let Some(arr) = field.and_then(Value::as_array) else {
        return String::new();
    };
    let mut out = String::new();
    for el in arr {
        if let Some(t) = el.pointer("/text/content").and_then(Value::as_str) {
            out.push_str(t);
        } else if let Some(t) = el.pointer("/link/text").and_then(Value::as_str) {
            out.push_str(t);
        }
    }
    out.trim().to_string()
}

/// 真实飞书多维表格（Base / Bitable）主载体适配器。
/// - 绑定稳定 `record_id`，不使用行号；
/// - 写入前确保业务字段存在，并通过 `operation_key` 回读防重；
/// - 写请求网络超时时返回 `TimeoutOutcomeUnknown`，交由持久化账本先查后写对账。
type TableSchemaCache = HashMap<(String, String), Option<String>>;

#[derive(Clone)]
pub struct LiveFeishuBaseClient {
    auth: FeishuAuthClient,
    /// `(app_token, table_id) -> primary_text_field_name`
    schema_cache: Arc<RwLock<TableSchemaCache>>,
}

impl LiveFeishuBaseClient {
    pub fn new(auth: FeishuAuthClient) -> Self {
        Self {
            auth,
            schema_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    async fn ensure_table_schema(
        &self,
        access_token: &str,
        app_token: &str,
        table_id: &str,
    ) -> Result<Option<String>, ConnectorError> {
        let key = (app_token.to_string(), table_id.to_string());
        {
            let guard = self.schema_cache.read().await;
            if let Some(primary) = guard.get(&key) {
                return Ok(primary.clone());
            }
        }

        let list_url = format!(
            "{}/open-apis/bitable/v1/apps/{}/tables/{}/fields?page_size=100",
            self.auth.api_base(),
            app_token,
            table_id
        );
        let resp = self
            .auth
            .http()
            .get(&list_url)
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(classify_read_error)?;
        let status = resp.status();
        let env: FeishuEnvelope<BitableFieldsData> = resp.json().await.map_err(|_| {
            ConnectorError::Unavailable(format!(
                "feishu base list fields invalid payload (http {})",
                status.as_u16()
            ))
        })?;
        if !status.is_success() || env.code != 0 {
            return Err(ConnectorError::Unavailable(format!(
                "feishu base list fields failed (http {}, code {})",
                status.as_u16(),
                env.code
            )));
        }

        let items = env.data.map(|d| d.items).unwrap_or_default();
        let existing_names: BTreeSet<String> = items.iter().map(|f| f.field_name.clone()).collect();
        let primary_text_field = items
            .iter()
            .find(|f| f.is_primary && f.field_type == 1)
            .map(|f| f.field_name.clone());

        let create_url = format!(
            "{}/open-apis/bitable/v1/apps/{}/tables/{}/fields",
            self.auth.api_base(),
            app_token,
            table_id
        );
        for &required_name in REQUIRED_BASE_TEXT_FIELDS {
            if existing_names.contains(required_name) {
                continue;
            }
            let create_resp = self
                .auth
                .http()
                .post(&create_url)
                .bearer_auth(access_token)
                .json(&json!({
                    "field_name": required_name,
                    "type": 1
                }))
                .send()
                .await
                .map_err(classify_read_error)?;
            let c_status = create_resp.status();
            let c_env: FeishuEnvelope<Value> = create_resp.json().await.map_err(|_| {
                ConnectorError::Unavailable(format!(
                    "feishu base create field invalid payload (http {})",
                    c_status.as_u16()
                ))
            })?;
            // 1254043 表示并发下字段已存在，可安全忽略
            if (!c_status.is_success() || c_env.code != 0) && c_env.code != 1254043 {
                return Err(ConnectorError::Unavailable(format!(
                    "feishu base create field '{}' failed (http {}, code {})",
                    required_name,
                    c_status.as_u16(),
                    c_env.code
                )));
            }
        }

        let mut guard = self.schema_cache.write().await;
        guard.insert(key, primary_text_field.clone());
        Ok(primary_text_field)
    }

    fn build_record_fields_map(
        primary_text_field: Option<&str>,
        operation_key: &str,
        fields: &BaseRecordFields,
    ) -> Value {
        let mut map = Map::new();
        if let Some(primary) = primary_text_field {
            map.insert(primary.to_string(), Value::String(fields.title.clone()));
        }
        map.insert(
            "operation_key".to_string(),
            Value::String(operation_key.to_string()),
        );
        map.insert("case_id".to_string(), Value::String(fields.case_id.clone()));
        map.insert(
            "acceptance_id".to_string(),
            Value::String(fields.acceptance_id.clone()),
        );
        map.insert(
            "case_title".to_string(),
            Value::String(fields.title.clone()),
        );
        map.insert(
            "case_revision".to_string(),
            Value::String(fields.revision.to_string()),
        );
        let steps_serialized =
            serde_json::to_string(&fields.steps_spec).unwrap_or_else(|_| "[]".to_string());
        map.insert("steps_spec".to_string(), Value::String(steps_serialized));
        map.insert(
            "sync_status".to_string(),
            Value::String("reviewed".to_string()),
        );
        Value::Object(map)
    }

    fn record_url(app_token: &str, table_id: &str, record_id: &str) -> String {
        format!("https://my.feishu.cn/base/{app_token}?table={table_id}&record={record_id}")
    }
}

#[async_trait]
impl FeishuBaseClient for LiveFeishuBaseClient {
    async fn upsert_record(
        &self,
        app_token: &str,
        table_id: &str,
        operation_key: &str,
        existing_record_id: Option<&str>,
        fields: &BaseRecordFields,
    ) -> Result<BaseUpsertReceipt, ConnectorError> {
        let access_token = self.auth.tenant_access_token().await?;
        let primary_field = self
            .ensure_table_schema(&access_token, app_token, table_id)
            .await?;

        // 先查后写：若未提供既有 record_id，先按业务 operation_key 回查远端，杜绝超时重放建重复行
        let target_record_id = match existing_record_id {
            Some(rid) if !rid.trim().is_empty() => Some(rid.trim().to_string()),
            _ => self
                .lookup_by_operation_key(app_token, table_id, operation_key)
                .await?
                .map(|r| r.record_id),
        };

        let field_map =
            Self::build_record_fields_map(primary_field.as_deref(), operation_key, fields);
        let body = json!({ "fields": field_map });

        let (resp, is_update) = if let Some(ref rec_id) = target_record_id {
            let url = format!(
                "{}/open-apis/bitable/v1/apps/{}/tables/{}/records/{}",
                self.auth.api_base(),
                app_token,
                table_id,
                rec_id
            );
            let r = self
                .auth
                .http()
                .put(&url)
                .bearer_auth(&access_token)
                .json(&body)
                .send()
                .await
                .map_err(classify_write_error)?;
            (r, true)
        } else {
            let url = format!(
                "{}/open-apis/bitable/v1/apps/{}/tables/{}/records",
                self.auth.api_base(),
                app_token,
                table_id
            );
            let r = self
                .auth
                .http()
                .post(&url)
                .bearer_auth(&access_token)
                .json(&body)
                .send()
                .await
                .map_err(classify_write_error)?;
            (r, false)
        };

        let status = resp.status();
        let env: FeishuEnvelope<BitableRecordData> = resp.json().await.map_err(|_| {
            // 写请求已发出但回执体损坏/中断 -> 按结果未知待核对处理
            ConnectorError::TimeoutOutcomeUnknown(format!(
                "feishu base write response unreadable (http {})",
                status.as_u16()
            ))
        })?;

        if !status.is_success() || env.code != 0 {
            if status.is_server_error() || status.as_u16() == 429 {
                warn!(
                    http_status = status.as_u16(),
                    feishu_code = env.code,
                    is_update,
                    "feishu base write returned retryable server error"
                );
            }
            return Err(ConnectorError::Unavailable(format!(
                "feishu base {} failed (http {}, code {})",
                if is_update { "update" } else { "create" },
                status.as_u16(),
                env.code
            )));
        }

        let record_id = env
            .data
            .and_then(|d| d.record)
            .map(|r| r.record_id)
            .or(target_record_id)
            .ok_or_else(|| {
                ConnectorError::TimeoutOutcomeUnknown(
                    "feishu base write succeeded without record_id".to_string(),
                )
            })?;

        Ok(BaseUpsertReceipt {
            url: Self::record_url(app_token, table_id, &record_id),
            record_id,
        })
    }

    async fn lookup_by_operation_key(
        &self,
        app_token: &str,
        table_id: &str,
        operation_key: &str,
    ) -> Result<Option<BaseUpsertReceipt>, ConnectorError> {
        let access_token = self.auth.tenant_access_token().await?;
        let url = format!(
            "{}/open-apis/bitable/v1/apps/{}/tables/{}/records/search",
            self.auth.api_base(),
            app_token,
            table_id
        );
        let resp = self
            .auth
            .http()
            .post(&url)
            .bearer_auth(&access_token)
            .json(&json!({
                "filter": {
                    "conjunction": "and",
                    "conditions": [{
                        "field_name": "operation_key",
                        "operator": "is",
                        "value": [operation_key]
                    }]
                },
                "page_size": 10
            }))
            .send()
            .await
            .map_err(classify_read_error)?;

        let status = resp.status();
        let env: FeishuEnvelope<BitableSearchData> = resp.json().await.map_err(|_| {
            ConnectorError::Unavailable(format!(
                "feishu base search invalid payload (http {})",
                status.as_u16()
            ))
        })?;

        // 若目标表尚未建 operation_key 列（常见错误码 1254045 FieldNameNotFound），返回 None 以便后续建表后创建
        if env.code == 1254045 {
            return Ok(None);
        }

        if !status.is_success() || env.code != 0 {
            return Err(ConnectorError::Unavailable(format!(
                "feishu base search failed (http {}, code {})",
                status.as_u16(),
                env.code
            )));
        }

        let found = env
            .data
            .and_then(|d| d.items)
            .and_then(|mut items| items.drain(..).next());
        Ok(found.map(|item| BaseUpsertReceipt {
            url: Self::record_url(app_token, table_id, &item.record_id),
            record_id: item.record_id,
        }))
    }
}

fn classify_read_error(err: reqwest::Error) -> ConnectorError {
    if err.is_timeout() {
        ConnectorError::Unavailable("feishu api read timed out".to_string())
    } else if err.is_connect() {
        ConnectorError::Unavailable("feishu api connection failed".to_string())
    } else {
        ConnectorError::Unavailable("feishu api request failed".to_string())
    }
}

fn classify_write_error(err: reqwest::Error) -> ConnectorError {
    if err.is_timeout() {
        ConnectorError::TimeoutOutcomeUnknown(
            "feishu base write timed out; remote outcome unknown".to_string(),
        )
    } else if err.is_connect() {
        ConnectorError::Unavailable("feishu base connection failed before send".to_string())
    } else {
        ConnectorError::TimeoutOutcomeUnknown(
            "feishu base write interrupted; remote outcome unknown".to_string(),
        )
    }
}

fn format_connector_err(err: &ConnectorError) -> String {
    match err {
        ConnectorError::Unavailable(m) | ConnectorError::TimeoutOutcomeUnknown(m) => m.clone(),
    }
}

/// 从真实飞书文档正文中提取显式验收编号（如 `AC-01`、`AC-SMOKE-TITLE`），保持出现顺序并去重。
pub fn extract_acceptance_ids(content: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut ordered = Vec::new();
    let bytes = content.as_bytes();
    let mut i = 0;
    while i + 3 < bytes.len() {
        if &bytes[i..i + 3] == b"AC-" {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            if prev_ok {
                let mut end = i + 3;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric()
                        || bytes[end] == b'-'
                        || bytes[end] == b'_')
                {
                    end += 1;
                }
                if end > i + 3 {
                    let candidate = &content[i..end];
                    let cleaned = candidate.trim_end_matches(['-', '_']);
                    if cleaned.len() > 3 && seen.insert(cleaned.to_string()) {
                        ordered.push(cleaned.to_string());
                    }
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    ordered
}

#[derive(Debug, Deserialize)]
struct TenantTokenResponse {
    code: i64,
    tenant_access_token: Option<String>,
    expire: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct BotInfoEnvelope {
    code: i64,
    bot: Option<BotInfo>,
}

#[derive(Debug, Default, Deserialize)]
struct BotInfo {
    app_name: Option<String>,
    open_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FeishuEnvelope<T> {
    code: i64,
    data: Option<T>,
}

#[derive(Debug, Deserialize)]
struct WikiNodeData {
    node: Option<WikiNode>,
}

#[derive(Debug, Deserialize)]
struct WikiNode {
    obj_token: String,
    obj_type: String,
}

#[derive(Debug, Deserialize)]
struct DocxMetaData {
    document: Option<DocxDocumentMeta>,
}

#[derive(Debug, Deserialize)]
struct DocxDocumentMeta {
    revision_id: i64,
    #[serde(default)]
    title: String,
}

#[derive(Debug, Deserialize)]
struct DocxRawContentData {
    #[serde(default)]
    content: String,
}

#[derive(Debug, Deserialize)]
struct BitableFieldsData {
    #[serde(default)]
    items: Vec<BitableFieldItem>,
}

#[derive(Debug, Deserialize)]
struct BitableFieldItem {
    field_name: String,
    #[serde(default)]
    is_primary: bool,
    #[serde(rename = "type", default)]
    field_type: i32,
}

#[derive(Debug, Deserialize)]
struct BitableRecordData {
    record: Option<BitableRecordItem>,
}

#[derive(Debug, Deserialize)]
struct BitableSearchData {
    items: Option<Vec<BitableRecordItem>>,
}

#[derive(Debug, Deserialize)]
struct BitableRecordItem {
    record_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::Query,
        http::StatusCode,
        routing::{get, post},
        Json, Router,
    };

    #[test]
    fn document_input_normalizes_links_without_using_their_host_as_an_api_endpoint() {
        let wiki =
            FeishuDocumentInput::parse(" https://test.feishu.cn/wiki/Node123/?from=copy#top ")
                .unwrap();
        assert_eq!(wiki.connector_token(), "wiki:Node123");
        assert_eq!(wiki.web_url(), "https://test.feishu.cn/wiki/Node123");
        assert_eq!(
            FeishuDocumentInput::parse("wiki:Node123")
                .unwrap()
                .connector_token(),
            wiki.connector_token()
        );
        assert_eq!(
            FeishuDocumentInput::parse("https://test.larksuite.com/docx/Doc123")
                .unwrap()
                .connector_token(),
            "Doc123"
        );
        assert_eq!(
            FeishuDocumentInput::parse("Doc123")
                .unwrap()
                .connector_token(),
            "Doc123"
        );
        for bad in [
            "https://feishu.cn.example.com/wiki/Node123",
            "http://test.feishu.cn/wiki/Node123",
            "https://user@test.feishu.cn/wiki/Node123",
            "https://test.feishu.cn/base/Node123",
            "https://test.feishu.cn/wiki/Node123%2Fextra",
            "https://test.feishu.cn/docx/",
            "wiki:../../abc",
        ] {
            assert!(FeishuDocumentInput::parse(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn wiki_import_resolves_docx_and_explains_missing_application_scope() {
        let app = Router::new()
            .route("/open-apis/auth/v3/tenant_access_token/internal", post(|| async {
                Json(json!({"code": 0, "tenant_access_token": "fixture-token", "expire": 7200}))
            }))
            .route("/open-apis/wiki/v2/spaces/get_node", get(|Query(query): Query<HashMap<String, String>>| async move {
                match query.get("token").map(String::as_str) {
                    Some("Node123") => (StatusCode::OK, Json(json!({"code":0,"data":{"node":{"obj_type":"docx","obj_token":"ResolvedDoc"}}}))),
                    Some("Denied") => (StatusCode::BAD_REQUEST, Json(json!({"code":99991672}))),
                    _ => (StatusCode::NOT_FOUND, Json(json!({"code":1}))),
                }
            }))
            .route("/open-apis/docx/v1/documents/ResolvedDoc", get(|| async {
                Json(json!({"code":0,"data":{"document":{"revision_id":4,"title":"验收需求"}}}))
            }))
            .route("/open-apis/docx/v1/documents/ResolvedDoc/raw_content", get(|| async {
                Json(json!({"code":0,"data":{"content":"AC-01: 保存后提示成功"}}))
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = LiveFeishuDocxClient::new(
            FeishuAuthClient::new(&FeishuLiveConfig {
                api_base: base,
                app_id: "fixture-app".to_owned(),
                app_secret: "fixture-only".to_owned(),
                mindnote_template_token: None,
            })
            .unwrap(),
        );

        let snapshot = client
            .fetch_revision("https://test.feishu.cn/wiki/Node123?from=copy", "latest")
            .await
            .unwrap();
        assert_eq!(snapshot.doc_token, "ResolvedDoc");
        assert_eq!(snapshot.source_kind, "wiki");
        assert_eq!(snapshot.revision, "rev-4");
        assert_eq!(snapshot.acceptance_ids, vec!["AC-01"]);
        let error = client
            .fetch_revision("wiki:Denied", "latest")
            .await
            .unwrap_err();
        assert!(
            matches!(error, ConnectorError::Unavailable(msg)
                if msg.contains("99991672")
                    && msg.contains("应用身份权限")
                    && msg.contains("wiki:node:read")
                    && msg.contains("仅开通用户身份权限无法导入"))
        );
        server.abort();
    }

    #[test]
    fn extracts_deduplicated_acceptance_ids_in_order() {
        let text = "需求说明：\n- AC-SMOKE-TITLE: 页面标题\n- AC-01 登录隔离\n重复 AC-SMOKE-TITLE 和前缀 XAC-99 不计入。";
        assert_eq!(
            extract_acceptance_ids(text),
            vec!["AC-SMOKE-TITLE".to_string(), "AC-01".to_string()]
        );
    }
}
