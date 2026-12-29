use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// A Feishu resource identifier, never a URL to be fetched by the connector.
pub(super) struct FeishuDocumentInput {
    pub token: String,
    pub is_wiki: bool,
    web_host: Option<String>,
}

impl FeishuDocumentInput {
    pub fn parse(input: &str) -> Result<Self, &'static str> {
        const INVALID: &str =
            "请输入飞书 Docx 文档链接、知识库链接、文档 Token 或 wiki:<节点 Token>";
        let input = input.trim();
        let (token, is_wiki, web_host) = if let Some(token) = input.strip_prefix("wiki:") {
            (token.trim().to_owned(), true, None)
        } else if let Ok(url) = reqwest::Url::parse(input) {
            let Some(host) = url.host_str().filter(|host| {
                ["feishu.cn", "larksuite.com"].iter().any(|suffix| {
                    *host == *suffix || host.strip_suffix(suffix).is_some_and(|p| p.ends_with('.'))
                })
            }) else {
                return Err(INVALID);
            };
            if url.scheme() != "https"
                || !url.username().is_empty()
                || url.password().is_some()
                || url.port().is_some()
            {
                return Err(INVALID);
            }
            let (kind, token) = url
                .path()
                .strip_prefix('/')
                .and_then(|path| path.trim_end_matches('/').split_once('/'))
                .ok_or(INVALID)?;
            let is_wiki = match kind {
                "wiki" => true,
                "docx" => false,
                _ => return Err(INVALID),
            };
            (token.to_owned(), is_wiki, Some(host.to_owned()))
        } else {
            (input.to_owned(), false, None)
        };
        if !valid_feishu_token(&token) {
            return Err(INVALID);
        }
        Ok(Self {
            token,
            is_wiki,
            web_host,
        })
    }

    pub fn connector_token(&self) -> String {
        if self.is_wiki {
            format!("wiki:{}", self.token)
        } else {
            self.token.clone()
        }
    }

    pub fn web_url(&self) -> String {
        let host = self.web_host.as_deref().unwrap_or("my.feishu.cn");
        let kind = if self.is_wiki { "wiki" } else { "docx" };
        format!("https://{host}/{kind}/{}", self.token)
    }
}

pub(super) fn valid_feishu_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 256
        && token
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocxRevisionSnapshot {
    pub doc_token: String,
    pub source_kind: String,
    pub revision: String,
    pub title: String,
    pub raw_content: String,
    pub acceptance_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftCaseProposal {
    pub acceptance_id: String,
    pub title: String,
    #[serde(default)]
    pub module_path: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub preconditions: Option<String>,
    pub steps_spec: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MindmapLeafCase {
    pub acceptance_id: String,
    pub title: String,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub priority: String,
    #[serde(default)]
    pub test_case_id: Option<String>,
    #[serde(default)]
    pub base_record_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MindmapScenario {
    pub title: String,
    #[serde(default)]
    pub cases: Vec<MindmapLeafCase>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MindmapModule {
    pub title: String,
    #[serde(default)]
    pub scenarios: Vec<MindmapScenario>,
}

/// 飞书需求拆分产出的层级思维导图树（中心主题 → 功能模块 → 测试场景 → 叶子用例），
/// 同时支持导出为飞书白板原生 PlantUML Mindmap (`@startmindmap`) 与映射至飞书多维表格。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrdMindmapTree {
    pub root: String,
    #[serde(default)]
    pub modules: Vec<MindmapModule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_coverage: Option<PrdSourceCoverage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrdSourceCoverage {
    pub section_count: usize,
    pub sections_without_testable_requirements: usize,
    pub points: Vec<PrdCoveragePoint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill_versions: Vec<PrdCoverageSkill>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_reference_run_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrdCoverageSkill {
    pub id: String,
    pub version: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrdCoveragePoint {
    pub acceptance_id: String,
    pub source_section: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_line: Option<usize>,
    pub source_excerpt: String,
    pub source_acceptance_ids: Vec<String>,
}

impl PrdMindmapTree {
    pub fn from_flat_cases(root_title: &str, cases: &[DraftCaseProposal]) -> Self {
        let mut module_order: Vec<String> = Vec::new();
        let mut by_module: HashMap<String, Vec<MindmapLeafCase>> = HashMap::new();
        for c in cases {
            let mod_name = c
                .module_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.split('/').next().unwrap_or(s).trim().to_string())
                .unwrap_or_else(|| "核心验收模块".to_string());
            if !by_module.contains_key(&mod_name) {
                module_order.push(mod_name.clone());
            }
            by_module
                .entry(mod_name)
                .or_default()
                .push(MindmapLeafCase {
                    acceptance_id: c.acceptance_id.clone(),
                    title: c.title.clone(),
                    platform: c.platform.clone().unwrap_or_else(|| "web".to_string()),
                    priority: "P1".to_string(),
                    test_case_id: None,
                    base_record_id: None,
                });
        }
        let modules = module_order
            .into_iter()
            .map(|m| MindmapModule {
                title: m.clone(),
                scenarios: vec![MindmapScenario {
                    title: "功能与边界验收场景".to_string(),
                    cases: by_module.remove(&m).unwrap_or_default(),
                }],
            })
            .collect();
        Self {
            root: root_title.trim().to_string(),
            modules,
            source_coverage: None,
        }
    }

    pub fn bind_case_ids(&mut self, case_id_by_acc: &HashMap<String, String>) {
        for m in &mut self.modules {
            for s in &mut m.scenarios {
                for c in &mut s.cases {
                    if let Some(id) = case_id_by_acc.get(&c.acceptance_id) {
                        c.test_case_id = Some(id.clone());
                    }
                }
            }
        }
    }

    pub fn to_plantuml(&self) -> String {
        let clean = |s: &str| {
            s.replace(['\r', '\n'], " ")
                .replace('*', "·")
                .trim()
                .chars()
                .take(48)
                .collect::<String>()
        };
        let mut lines = vec!["@startmindmap".to_string()];
        lines.push(format!("* {}", clean(&self.root)));
        for m in &self.modules {
            lines.push(format!("** {}", clean(&m.title)));
            for s in &m.scenarios {
                lines.push(format!("*** {}", clean(&s.title)));
                for c in &s.cases {
                    lines.push(format!(
                        "**** [{}] {}",
                        clean(&c.acceptance_id),
                        clean(&c.title)
                    ));
                }
            }
        }
        lines.push("@endmindmap".to_string());
        lines.join("\n")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaseRecordFields {
    pub case_id: String,
    pub acceptance_id: String,
    pub title: String,
    pub revision: i32,
    pub steps_spec: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaseUpsertReceipt {
    pub record_id: String,
    pub url: String,
}

#[derive(Debug, Clone)]
pub enum ConnectorError {
    Unavailable(String),
    TimeoutOutcomeUnknown(String),
}

#[async_trait]
pub trait FeishuDocxClient: Send + Sync {
    async fn fetch_revision(
        &self,
        doc_token: &str,
        revision: &str,
    ) -> Result<DocxRevisionSnapshot, ConnectorError>;

    /// 在飞书云文档中创建原生白板思维导图（`@startmindmap`），返回 `(doc_token, whiteboard_token, feishu_url)`。
    async fn create_mindmap_board(
        &self,
        _title: &str,
        _plantuml_mindmap: &str,
    ) -> Result<Option<(String, String, String)>, ConnectorError> {
        Ok(None)
    }

    /// 创建真实飞书原生思维笔记/思维导图（`obj_type = mindnote`，`/mindnotes/{token}`），
    /// 并通过 `/open-apis/mindnote/v1/mindnotes/{token}/nodes` 写入完整层级节点树
    /// （需求主题 → 功能模块 → 测试场景 → 叶子用例 → 前置条件/执行步骤/预期断言）。
    /// 返回 `(mindnote_token, root_node_id, feishu_mindnote_url)`。
    async fn create_feishu_mindnote(
        &self,
        title: &str,
        tree: &PrdMindmapTree,
        _proposals: &[DraftCaseProposal],
    ) -> Result<Option<(String, String, String)>, ConnectorError> {
        self.create_mindmap_board(title, &tree.to_plantuml()).await
    }
}

pub type DraftRequestGuard<'a> = dyn Fn() -> futures_util::future::BoxFuture<'a, Result<(), ConnectorError>> + Send + Sync + 'a;

#[async_trait]
pub trait CloudDraftAgent: Send + Sync {
    async fn draft_cases(
        &self,
        snapshot: &DocxRevisionSnapshot,
    ) -> Result<Vec<DraftCaseProposal>, ConnectorError>;

    /// 使用指定 Agent 的系统提示词与温度参数，直接生成层级思维导图与映射用例列表。
    async fn draft_mindmap_and_cases(
        &self,
        snapshot: &DocxRevisionSnapshot,
        _agent_system_prompt: Option<&str>,
        _agent_temperature: Option<f32>,
    ) -> Result<(PrdMindmapTree, Vec<DraftCaseProposal>), ConnectorError> {
        let cases = self.draft_cases(snapshot).await?;
        let mindmap = PrdMindmapTree::from_flat_cases(&snapshot.title, &cases);
        Ok((mindmap, cases))
    }

    /// Full-document workflow used by requirements imports and re-splitting.
    async fn draft_complete_mindmap(
        &self,
        snapshot: &DocxRevisionSnapshot,
        agent_system_prompt: Option<&str>,
        agent_temperature: Option<f32>,
        _reference_context: &str,
        guard: &DraftRequestGuard<'_>,
    ) -> Result<(PrdMindmapTree, Vec<DraftCaseProposal>), ConnectorError> {
        guard().await?;
        self.draft_mindmap_and_cases(snapshot, agent_system_prompt, agent_temperature).await
    }
}

#[async_trait]
pub trait FeishuBaseClient: Send + Sync {
    async fn upsert_record(
        &self,
        app_token: &str,
        table_id: &str,
        operation_key: &str,
        existing_record_id: Option<&str>,
        fields: &BaseRecordFields,
    ) -> Result<BaseUpsertReceipt, ConnectorError>;

    async fn lookup_by_operation_key(
        &self,
        app_token: &str,
        table_id: &str,
        operation_key: &str,
    ) -> Result<Option<BaseUpsertReceipt>, ConnectorError>;
}

/// 本地开发与验收用的飞书 Docx 契约桩（支持故障模式切换以验证服务不可用时不误标已同步）。
#[derive(Clone, Default)]
pub struct StubFeishuDocxClient {
    unavailable: Arc<Mutex<bool>>,
}

impl StubFeishuDocxClient {
    pub fn set_unavailable(&self, flag: bool) {
        if let Ok(mut g) = self.unavailable.lock() {
            *g = flag;
        }
    }
}

#[async_trait]
impl FeishuDocxClient for StubFeishuDocxClient {
    async fn fetch_revision(
        &self,
        doc_token: &str,
        revision: &str,
    ) -> Result<DocxRevisionSnapshot, ConnectorError> {
        if self.unavailable.lock().map(|g| *g).unwrap_or(false) {
            return Err(ConnectorError::Unavailable(
                "feishu docx connector unavailable".to_string(),
            ));
        }
        Ok(DocxRevisionSnapshot {
            doc_token: doc_token.to_string(),
            source_kind: "docx".to_string(),
            revision: revision.to_string(),
            title: format!("Workbench Pilot PRD ({revision})"),
            raw_content: format!(
                "# Workbench Pilot PRD ({revision})\n- AC-SMOKE-TITLE: title_equals:Workbench Pilot\n- AC-SMOKE-HEALTH: visible_text:healthy\n"
            ),
            acceptance_ids: vec!["AC-SMOKE-TITLE".to_string(), "AC-SMOKE-HEALTH".to_string()],
        })
    }
}

/// 100% 云端需求/用例草稿 Agent 契约桩：仅产出草稿，绝不自行标为已审阅或已发布。
#[derive(Clone, Default)]
pub struct StubCloudDraftAgent {
    unavailable: Arc<Mutex<bool>>,
}

impl StubCloudDraftAgent {
    pub fn set_unavailable(&self, flag: bool) {
        if let Ok(mut g) = self.unavailable.lock() {
            *g = flag;
        }
    }
}

#[async_trait]
impl CloudDraftAgent for StubCloudDraftAgent {
    async fn draft_cases(
        &self,
        snapshot: &DocxRevisionSnapshot,
    ) -> Result<Vec<DraftCaseProposal>, ConnectorError> {
        if self.unavailable.lock().map(|g| *g).unwrap_or(false) {
            return Err(ConnectorError::Unavailable(
                "cloud draft model unavailable".to_string(),
            ));
        }
        let mut drafts = Vec::new();
        for acc in &snapshot.acceptance_ids {
            let (title, assertion) = if acc == "AC-SMOKE-TITLE" {
                (
                    format!("Draft Case: {acc} ({})", snapshot.revision),
                    "title_equals:Workbench Pilot",
                )
            } else {
                (
                    format!("Draft Case: {acc} ({})", snapshot.revision),
                    "visible_text:healthy",
                )
            };
            drafts.push(DraftCaseProposal {
                acceptance_id: acc.clone(),
                title,
                module_path: Some("核心验收模块/基础检查".to_string()),
                platform: Some("web".to_string()),
                preconditions: None,
                steps_spec: json!([{ "step": 1, "action": "assert", "assertion": assertion }]),
            });
        }
        Ok(drafts)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StubBaseFaultMode {
    Normal,
    /// 模拟远端实际已写入但响应超时丢失（用于验证先按业务键回读，绝不盲建重复记录）
    TimeoutAfterRemoteWrite,
    /// 模拟连接超时且远端尚未写入
    TimeoutWithoutRemoteWrite,
    Unavailable,
}

#[derive(Default)]
struct StubBaseState {
    fault_mode: Option<StubBaseFaultMode>,
    /// operation_key -> BaseUpsertReceipt
    by_op_key: HashMap<String, BaseUpsertReceipt>,
    /// record_id -> BaseRecordFields
    records: HashMap<String, BaseRecordFields>,
    seq: u64,
}

/// 飞书多维表格（Base）主载体契约桩，维护稳定 `record_id` 与操作键索引。
#[derive(Clone, Default)]
pub struct StubFeishuBaseClient {
    state: Arc<Mutex<StubBaseState>>,
}

impl StubFeishuBaseClient {
    pub fn set_fault_mode(&self, mode: StubBaseFaultMode) {
        if let Ok(mut g) = self.state.lock() {
            g.fault_mode = Some(mode);
        }
    }

    pub fn record_count(&self) -> usize {
        self.state.lock().map(|g| g.records.len()).unwrap_or(0)
    }

    pub fn record_fields(&self, record_id: &str) -> Option<BaseRecordFields> {
        self.state
            .lock()
            .ok()
            .and_then(|g| g.records.get(record_id).cloned())
    }
}

#[async_trait]
impl FeishuBaseClient for StubFeishuBaseClient {
    async fn upsert_record(
        &self,
        app_token: &str,
        table_id: &str,
        operation_key: &str,
        existing_record_id: Option<&str>,
        fields: &BaseRecordFields,
    ) -> Result<BaseUpsertReceipt, ConnectorError> {
        let mut g = self
            .state
            .lock()
            .map_err(|_| ConnectorError::Unavailable("base stub lock poisoned".to_string()))?;

        let mode = g.fault_mode.unwrap_or(StubBaseFaultMode::Normal);
        match mode {
            StubBaseFaultMode::Unavailable => {
                return Err(ConnectorError::Unavailable(
                    "feishu base api unavailable".to_string(),
                ));
            }
            StubBaseFaultMode::TimeoutWithoutRemoteWrite => {
                return Err(ConnectorError::TimeoutOutcomeUnknown(
                    "feishu base write timed out; remote outcome unknown".to_string(),
                ));
            }
            StubBaseFaultMode::TimeoutAfterRemoteWrite => {
                // 远端实际写入成功，但网络超时未返回回执
                let rec_id = existing_record_id
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| {
                        g.seq += 1;
                        format!("rec_base_{}_{}", fields.case_id, g.seq)
                    });
                let receipt = BaseUpsertReceipt {
                    record_id: rec_id.clone(),
                    url: format!(
                        "https://feishu.local/base/{app_token}?table={table_id}&record={rec_id}"
                    ),
                };
                g.by_op_key.insert(operation_key.to_string(), receipt);
                g.records.insert(rec_id, fields.clone());
                return Err(ConnectorError::TimeoutOutcomeUnknown(
                    "feishu base response timed out after server write".to_string(),
                ));
            }
            StubBaseFaultMode::Normal => {
                if let Some(existing) = g.by_op_key.get(operation_key).cloned() {
                    g.records.insert(existing.record_id.clone(), fields.clone());
                    return Ok(existing);
                }
                let rec_id = existing_record_id
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| {
                        g.seq += 1;
                        format!("rec_base_{}_{}", fields.case_id, g.seq)
                    });
                let receipt = BaseUpsertReceipt {
                    record_id: rec_id.clone(),
                    url: format!(
                        "https://feishu.local/base/{app_token}?table={table_id}&record={rec_id}"
                    ),
                };
                g.by_op_key
                    .insert(operation_key.to_string(), receipt.clone());
                g.records.insert(rec_id, fields.clone());
                Ok(receipt)
            }
        }
    }

    async fn lookup_by_operation_key(
        &self,
        _app_token: &str,
        _table_id: &str,
        operation_key: &str,
    ) -> Result<Option<BaseUpsertReceipt>, ConnectorError> {
        let g = self
            .state
            .lock()
            .map_err(|_| ConnectorError::Unavailable("base stub lock poisoned".to_string()))?;
        if matches!(g.fault_mode, Some(StubBaseFaultMode::Unavailable)) {
            return Err(ConnectorError::Unavailable(
                "feishu base lookup unavailable".to_string(),
            ));
        }
        Ok(g.by_op_key.get(operation_key).cloned())
    }
}
