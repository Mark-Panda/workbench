//! 阶段二：跨系统测试数据与账号准备（Test Data Preparation & Feishu Data Ledger）。
//!
//! 完整打通「需求拆解为测试用例 → 造测试数据（账号发现/加密入库 + 挂载 MCP/SKILL 跨系统造数 + 飞书账本落档） → 自动化测试执行」闭环：
//! - 账号来源三合一：飞书账号文档解析批量加密导入 / 挂载 MCP 动态查询 / 本地凭据库复用；
//! - 动态装载 `data_prep` Agent 当前绑定的全部 MCP 工具与 SKILL（零硬编码业务 MCP 名称，后续新增/修改即插即用）；
//! - 实造记录自动落档飞书云文档并在本地 `~/ai-workbench/exports/` 留存副本（严禁输出明文密码）。

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use adk_rust::agent::LlmAgentBuilder;
use adk_rust::futures::StreamExt;
use adk_rust::runner::Runner;
use adk_rust::session::{CreateRequest, InMemorySessionService, SessionService};
use adk_rust::{
    AdkError, Content, EventActions, GenerateContentConfig, InlineDataPart, Part, RunConfig,
    SessionId, StreamingMode, Tool, ToolContext, ToolExecutionStrategy, UserId,
};
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::Utc;
use edge_runtime::EdgeRuntime;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use shared_protocol::{PrunedUiNode, ViewportControlAction, WorkbenchStoragePaths};
use sqlx::SqlitePool;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{broadcast, watch, Mutex};
use tracing::{info, warn};

use crate::adk_runtime::{
    build_intra_compaction_config, prune_old_inline_images, InstrumentedLlmEventSummarizer,
};
use crate::agent_runtime::{
    resolve_agent_capabilities, AgentToolCallAudit, ListTestCredentialsAdkTool, McpProxyAdkTool,
    ReadSkillReferenceAdkTool,
};
use crate::decision::DecisionService;
use crate::error::{EngineError, EngineResult};
use crate::feishu_bots::FeishuBotService;
use crate::mcp::McpService;
use crate::models::ModelService;
use crate::requirements::RequirementService;
use crate::skills::SkillService;
use crate::test_credentials::{CreateTestCredentialRequest, TestCredentialService};
use crate::EngineEvent;

const DATA_PREP_ADK_APP_NAME: &str = "ai-workbench-data-prep";
const EMBEDDED_INTERACTIVE_WEB_DRIVER_JS: &str =
    include_str!("../../../mcp-servers/playwright-web-mcp/interactive-session.mjs");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestAccountBindingDto {
    pub role_key: String,
    pub role_label: String,
    #[serde(default = "default_test_env")]
    pub environment: String,
    #[serde(default)]
    pub credential_id: Option<String>,
    #[serde(default)]
    pub username_display: String,
    #[serde(default)]
    pub class_or_scope: String,
    #[serde(default)]
    pub source: String,
    #[serde(default = "default_binding_status")]
    pub status: String,
    #[serde(default)]
    pub notes: String,
}

fn default_test_env() -> String {
    "test".to_string()
}

fn default_binding_status() -> String {
    "unassigned".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestDataItemDto {
    pub id: String,
    pub plan_id: String,
    pub seq_order: i32,
    pub title: String,
    pub system_name: String,
    /// `web_ui` | `device_ui` | `hybrid` | `mcp_tool` | `manual_confirm`
    pub execution_mode: String,
    #[serde(default)]
    pub target_url: String,
    #[serde(default)]
    pub target_app_bundle: String,
    pub required_account_role: String,
    pub credential_id: Option<String>,
    pub linked_case_ids: Vec<String>,
    pub spec_md: String,
    pub expected_artifact: String,
    /// `pending` | `running` | `ready` | `failed` | `skipped`
    pub status: String,
    pub actual_result_md: String,
    pub tool_calls: Vec<AgentToolCallAudit>,
    pub evidence: Vec<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestDataPlanDto {
    pub id: String,
    pub requirement_id: Option<String>,
    pub name: String,
    pub environment: String,
    pub account_source_doc_url: String,
    pub agent_id: Option<String>,
    pub status: String,
    pub account_bindings: Vec<TestAccountBindingDto>,
    pub summary: String,
    pub feishu_doc_token: Option<String>,
    pub feishu_doc_url: Option<String>,
    pub feishu_synced_at: Option<String>,
    pub total_items: i32,
    pub ready_items: i32,
    pub failed_items: i32,
    pub pending_items: i32,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestDataPlanDetailDto {
    pub plan: TestDataPlanDto,
    pub items: Vec<TestDataItemDto>,
    pub active_agent_name: Option<String>,
    pub mounted_skills_count: usize,
    pub mounted_mcp_tools_count: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ImportFeishuAccountsRequest {
    pub doc_url_or_token: String,
    #[serde(default = "default_test_env")]
    pub environment: String,
    #[serde(default)]
    pub default_password: String,
    #[serde(default)]
    pub target_scope_prefix: String,
    #[serde(default)]
    pub feishu_bot_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportedAccountItemDto {
    pub credential_id: String,
    pub label: String,
    pub role_label: String,
    pub username: String,
    pub target_scope: String,
    pub username_placeholder: String,
    pub password_placeholder: String,
    pub created_new: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportFeishuAccountsResultDto {
    pub doc_title: String,
    pub environment: String,
    pub parsed_count: usize,
    pub created_count: usize,
    pub reused_count: usize,
    pub accounts: Vec<ImportedAccountItemDto>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GenerateTestDataPlanRequest {
    pub requirement_id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default = "default_test_env")]
    pub environment: String,
    #[serde(default)]
    pub account_source_doc_url: Option<String>,
    #[serde(default)]
    pub default_password: Option<String>,
    #[serde(default)]
    pub test_case_ids: Vec<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub extra_instructions: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertTestDataItemRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub seq_order: i32,
    pub title: String,
    #[serde(default = "default_system_name")]
    pub system_name: String,
    #[serde(default = "default_exec_mode")]
    pub execution_mode: String,
    #[serde(default)]
    pub target_url: String,
    #[serde(default)]
    pub target_app_bundle: String,
    #[serde(default)]
    pub required_account_role: String,
    #[serde(default)]
    pub credential_id: Option<String>,
    #[serde(default)]
    pub linked_case_ids: Vec<String>,
    #[serde(default)]
    pub spec_md: String,
    #[serde(default)]
    pub expected_artifact: String,
    #[serde(default = "default_item_status")]
    pub status: String,
    #[serde(default)]
    pub actual_result_md: String,
}

fn default_system_name() -> String {
    "业务系统".to_string()
}

fn default_exec_mode() -> String {
    "web_ui".to_string()
}

fn default_item_status() -> String {
    "pending".to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExecuteTestDataPlanRequest {
    pub plan_id: String,
    /// 可选：仅执行指定的造数项 ID；为空时按顺序执行全部 `pending` / `failed` 项
    #[serde(default)]
    pub item_ids: Vec<String>,
    /// 可选：若包含 `web_ui` / `hybrid` 造数项（如备授课 Web 端），指定默认 Web 入口地址（单项 target_url 优先）
    #[serde(default)]
    pub web_target_url: Option<String>,
    /// 可选：Playwright 浏览器是否无头运行（默认 true；设为 false 可在本机实时观察浏览器造数过程）
    #[serde(default)]
    pub web_headless: Option<bool>,
    /// 可选：若包含 `device_ui` / `hybrid` 造数项，指定要操控的本地真机 `edge_ref`
    #[serde(default)]
    pub device_ref: Option<String>,
    #[serde(default)]
    pub target_app_bundle: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub auto_sync_feishu: bool,
    #[serde(default)]
    pub feishu_bot_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PublishDataPlanFeishuRequest {
    pub plan_id: String,
    #[serde(default)]
    pub feishu_bot_id: Option<String>,
    #[serde(default)]
    pub existing_doc_token: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishDataPlanFeishuResultDto {
    pub plan_id: String,
    pub feishu_doc_token: Option<String>,
    pub feishu_doc_url: Option<String>,
    pub local_export_path: String,
    pub synced_to_feishu: bool,
    pub message: String,
}

#[derive(sqlx::FromRow)]
struct PlanRow {
    id: String,
    requirement_id: Option<String>,
    name: String,
    environment: String,
    account_source_doc_url: String,
    agent_id: Option<String>,
    status: String,
    account_bindings_json: String,
    summary: String,
    feishu_doc_token: Option<String>,
    feishu_doc_url: Option<String>,
    feishu_synced_at: Option<String>,
    created_at: String,
    updated_at: String,
}

#[derive(sqlx::FromRow)]
struct ItemRow {
    id: String,
    plan_id: String,
    seq_order: i64,
    title: String,
    system_name: String,
    execution_mode: String,
    target_url: String,
    target_app_bundle: String,
    required_account_role: String,
    credential_id: Option<String>,
    linked_case_ids_json: String,
    spec_md: String,
    expected_artifact: String,
    status: String,
    actual_result_md: String,
    tool_calls_json: String,
    evidence_json: String,
    updated_at: String,
}

impl From<ItemRow> for TestDataItemDto {
    fn from(r: ItemRow) -> Self {
        Self {
            id: r.id,
            plan_id: r.plan_id,
            seq_order: r.seq_order as i32,
            title: r.title,
            system_name: r.system_name,
            execution_mode: r.execution_mode,
            target_url: r.target_url,
            target_app_bundle: r.target_app_bundle,
            required_account_role: r.required_account_role,
            credential_id: r.credential_id,
            linked_case_ids: serde_json::from_str(&r.linked_case_ids_json).unwrap_or_default(),
            spec_md: r.spec_md,
            expected_artifact: r.expected_artifact,
            status: r.status,
            actual_result_md: r.actual_result_md,
            tool_calls: serde_json::from_str(&r.tool_calls_json).unwrap_or_default(),
            evidence: serde_json::from_str(&r.evidence_json).unwrap_or_default(),
            updated_at: r.updated_at,
        }
    }
}

#[derive(Clone)]
pub struct TestDataService {
    pool: SqlitePool,
    storage: WorkbenchStoragePaths,
    edge: EdgeRuntime,
    requirements: RequirementService,
    models: ModelService,
    skills: SkillService,
    mcps: McpService,
    credentials: TestCredentialService,
    feishu_bots: FeishuBotService,
    events: broadcast::Sender<EngineEvent>,
    active_plan_cancels: Arc<Mutex<HashMap<String, watch::Sender<bool>>>>,
}

impl TestDataService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        pool: SqlitePool,
        storage: WorkbenchStoragePaths,
        edge: EdgeRuntime,
        requirements: RequirementService,
        models: ModelService,
        skills: SkillService,
        mcps: McpService,
        credentials: TestCredentialService,
        feishu_bots: FeishuBotService,
        events: broadcast::Sender<EngineEvent>,
    ) -> Self {
        Self {
            pool,
            storage,
            edge,
            requirements,
            models,
            skills,
            mcps,
            credentials,
            feishu_bots,
            events,
            active_plan_cancels: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn emit_changed(&self) {
        let _ = self.events.send(EngineEvent::DataChanged {
            domain: "test_data".to_string(),
        });
    }

    fn emit_plan_progress(
        &self,
        requirement_id: &str,
        stage: &str,
        percent: i32,
        message: impl Into<String>,
        detail: Option<String>,
    ) {
        let _ = self.events.send(EngineEvent::TestDataPlanProgress {
            requirement_id: requirement_id.to_string(),
            stage: stage.to_string(),
            percent: percent.clamp(0, 100),
            message: message.into(),
            detail,
        });
    }

    pub async fn list_plans(
        &self,
        requirement_id: Option<&str>,
    ) -> EngineResult<Vec<TestDataPlanDto>> {
        let rows: Vec<PlanRow> = if let Some(rid) =
            requirement_id.map(str::trim).filter(|s| !s.is_empty())
        {
            sqlx::query_as(
                "SELECT id, requirement_id, name, environment, account_source_doc_url, agent_id,
                        status, account_bindings_json, summary, feishu_doc_token, feishu_doc_url,
                        feishu_synced_at, created_at, updated_at
                 FROM test_data_plans
                 WHERE requirement_id = ?
                 ORDER BY updated_at DESC",
            )
            .bind(rid)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query_as(
                "SELECT id, requirement_id, name, environment, account_source_doc_url, agent_id,
                        status, account_bindings_json, summary, feishu_doc_token, feishu_doc_url,
                        feishu_synced_at, created_at, updated_at
                 FROM test_data_plans
                 ORDER BY updated_at DESC
                 LIMIT 50",
            )
            .fetch_all(&self.pool)
            .await?
        };

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(self.hydrate_plan_row(r).await?);
        }
        Ok(out)
    }

    pub async fn get_plan_detail(&self, plan_id: &str) -> EngineResult<TestDataPlanDetailDto> {
        let row: Option<PlanRow> = sqlx::query_as(
            "SELECT id, requirement_id, name, environment, account_source_doc_url, agent_id,
                    status, account_bindings_json, summary, feishu_doc_token, feishu_doc_url,
                    feishu_synced_at, created_at, updated_at
             FROM test_data_plans WHERE id = ?",
        )
        .bind(plan_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Err(EngineError::NotFound("未找到指定的测试数据准备计划".to_string()));
        };
        let agent_id_opt = row.agent_id.clone();
        let plan = self.hydrate_plan_row(row).await?;
        let items = self.list_items(plan_id).await?;
        let caps = resolve_agent_capabilities(
            &self.pool,
            &self.skills,
            &self.mcps,
            agent_id_opt.as_deref(),
            "data_prep",
            false,
        )
        .await;
        let (sk_cnt, _, mcp_tool_cnt) = caps.summary_counts();

        Ok(TestDataPlanDetailDto {
            plan,
            items,
            active_agent_name: caps.agent.map(|a| a.name),
            mounted_skills_count: sk_cnt,
            mounted_mcp_tools_count: mcp_tool_cnt,
        })
    }

    pub async fn delete_plan(&self, plan_id: &str) -> EngineResult<()> {
        let res = sqlx::query("DELETE FROM test_data_plans WHERE id = ?")
            .bind(plan_id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(EngineError::NotFound("未找到指定的测试数据准备计划".to_string()));
        }
        self.emit_changed();
        Ok(())
    }

    /// 从飞书云文档解析指定环境（如「测试环境」）的账号清单并批量 AES-256-GCM 加密写入本地凭据库。
    pub async fn import_accounts_from_feishu_doc(
        &self,
        req: ImportFeishuAccountsRequest,
    ) -> EngineResult<ImportFeishuAccountsResultDto> {
        let doc_ref = req.doc_url_or_token.trim();
        if doc_ref.is_empty() {
            return Err(EngineError::BadRequest("请提供飞书测试账号文档链接或 Token".to_string()));
        }
        let env_filter = normalize_env_name(&req.environment);
        let default_pwd = req.default_password.trim();
        if default_pwd.is_empty() {
            return Err(EngineError::BadRequest(
                "请提供测试环境账号默认密码（将立即使用 AES-256-GCM 加密保存，绝不回显明文）".to_string(),
            ));
        }

        let (doc_title, doc_md) = self
            .feishu_bots
            .fetch_feishu_doc_content(doc_ref, req.feishu_bot_id.as_deref())
            .await?;

        let parsed = parse_feishu_account_doc_markdown(&doc_md, &env_filter);
        if parsed.is_empty() {
            return Err(EngineError::BadRequest(format!(
                "已读取飞书文档「{doc_title}」，但未在「{env_filter}」章节中解析出包含手机号或用户名的表格行"
            )));
        }

        let existing = self.credentials.list_credentials().await?;
        let mut created_count = 0usize;
        let mut reused_count = 0usize;
        let mut imported_accounts = Vec::new();
        let prefix = req.target_scope_prefix.trim();

        for row in &parsed {
            let scope = if prefix.is_empty() {
                format!("{env_filter}/{}", row.section)
            } else {
                format!("{prefix}/{env_filter}/{}", row.section)
            };
            let label = format!("{env_filter}-{} ({})", row.name, row.section);
            if let Some(found) = existing
                .iter()
                .find(|c| c.username == row.username && c.target_scope.contains(&env_filter))
                .or_else(|| existing.iter().find(|c| c.label == label))
            {
                reused_count += 1;
                imported_accounts.push(ImportedAccountItemDto {
                    credential_id: found.id.clone(),
                    label: found.label.clone(),
                    role_label: row.section.clone(),
                    username: found.username.clone(),
                    target_scope: found.target_scope.clone(),
                    username_placeholder: format!("{{{{CRED:{}:username}}}}", found.id),
                    password_placeholder: format!("{{{{CRED:{}:password}}}}", found.id),
                    created_new: false,
                });
                continue;
            }

            let created = self
                .credentials
                .create_credential(CreateTestCredentialRequest {
                    label: label.clone(),
                    target_scope: scope.clone(),
                    username: row.username.clone(),
                    password: default_pwd.to_string(),
                    notes: format!(
                        "来源飞书文档「{doc_title}」· 区块：{} · 状态：{}",
                        row.section,
                        if row.status.is_empty() {
                            "未标注"
                        } else {
                            &row.status
                        }
                    ),
                })
                .await?;
            created_count += 1;
            imported_accounts.push(ImportedAccountItemDto {
                credential_id: created.id.clone(),
                label: created.label,
                role_label: row.section.clone(),
                username: created.username,
                target_scope: created.target_scope,
                username_placeholder: format!("{{{{CRED:{}:username}}}}", created.id),
                password_placeholder: format!("{{{{CRED:{}:password}}}}", created.id),
                created_new: true,
            });
        }

        let _ = self.events.send(EngineEvent::DataChanged {
            domain: "requirements".to_string(),
        });

        Ok(ImportFeishuAccountsResultDto {
            doc_title,
            environment: env_filter,
            parsed_count: parsed.len(),
            created_count,
            reused_count,
            accounts: imported_accounts,
        })
    }

    /// 依据需求 + 已拆测试用例 + 本地加密凭据 + 动态挂载的 MCP & SKILL，智能生成跨系统测试数据准备计划。
    pub async fn generate_plan_for_requirement(
        &self,
        req: GenerateTestDataPlanRequest,
    ) -> EngineResult<TestDataPlanDetailDto> {
        let req_id = req.requirement_id.clone();
        self.emit_plan_progress(
            &req_id,
            "loading_context",
            5,
            "正在读取需求正文与已拆分测试用例...",
            None,
        );
        let req_detail = match self.requirements.get_requirement(&req_id).await {
            Ok(d) => d,
            Err(err) => {
                self.emit_plan_progress(
                    &req_id,
                    "failed",
                    5,
                    format!("读取需求失败：{err}"),
                    None,
                );
                self.feishu_bots.notify_agent_task_outcome(
                    req.agent_id.as_deref(),
                    "data_prep",
                    "AI 规划跨系统造数方案",
                    false,
                    format!("读取需求失败：{err}"),
                );
                return Err(err);
            }
        };
        let env_name = normalize_env_name(&req.environment);

        // 若提供了飞书账号文档链接且提供了默认密码，先自动加密导入该环境账号到凭据库
        if let (Some(doc_url), Some(pwd)) = (
            req.account_source_doc_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            req.default_password
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            self.emit_plan_progress(
                &req_id,
                "importing_accounts",
                12,
                format!("正在从飞书账号文档解析并加密导入 {env_name} 环境测试账号..."),
                Some(doc_url.to_string()),
            );
            match self
                .import_accounts_from_feishu_doc(ImportFeishuAccountsRequest {
                    doc_url_or_token: doc_url.to_string(),
                    environment: env_name.clone(),
                    default_password: pwd.to_string(),
                    target_scope_prefix: req_detail.title.chars().take(16).collect(),
                    feishu_bot_id: None,
                })
                .await
            {
                Ok(res) => {
                    self.emit_plan_progress(
                        &req_id,
                        "importing_accounts",
                        20,
                        format!(
                            "飞书账号导入完成：解析 {} 个账号（新增 {}，复用 {}）",
                            res.parsed_count, res.created_count, res.reused_count
                        ),
                        Some(res.doc_title),
                    );
                }
                Err(err) => {
                    self.emit_plan_progress(
                        &req_id,
                        "importing_accounts",
                        20,
                        format!("飞书账号自动导入未成功（将继续结合已有加密账号规划）：{err}"),
                        None,
                    );
                }
            }
        }

        let all_cases = req_detail.cases;
        let selected_cases: Vec<_> = if req.test_case_ids.is_empty() {
            all_cases
                .into_iter()
                .filter(|c| !c.archived)
                .take(40)
                .collect()
        } else {
            all_cases
                .into_iter()
                .filter(|c| !c.archived && req.test_case_ids.iter().any(|id| id == &c.id))
                .collect()
        };

        let creds = self.credentials.list_credentials().await?;
        let caps = resolve_agent_capabilities(
            &self.pool,
            &self.skills,
            &self.mcps,
            req.agent_id.as_deref(),
            "data_prep",
            true,
        )
        .await;
        let agent_label = caps
            .agent
            .as_ref()
            .map(|a| a.name.as_str())
            .unwrap_or("测试数据构造专家");
        self.emit_plan_progress(
            &req_id,
            "loading_context",
            26,
            format!(
                "已加载 {} 条待测用例、{} 条本地加密账号与 Agent「{}」（{} 个 SKILL / {} 个 MCP 工具）",
                selected_cases.len(),
                creds.len(),
                agent_label,
                caps.skills.len(),
                caps.mcp_tools.len()
            ),
            None,
        );

        let effective_model_id = caps
            .agent
            .as_ref()
            .and_then(|a| a.model_id.as_deref())
            .filter(|s| !s.trim().is_empty());
        let resolved_adk = self.models.resolve_adk_llm(effective_model_id).await?;

        let draft = if let Some((llm_cfg, adk_llm)) = resolved_adk {
            self.emit_plan_progress(
                &req_id,
                "probing_mcp",
                32,
                format!(
                    "正在启动 AI 规划引擎（模型：{}），结合只读 MCP 与 SKILL 分析跨系统造数依赖...",
                    llm_cfg.model_name
                ),
                None,
            );
            match self
                .plan_with_adk_agent(
                    &req_id,
                    &req_detail.title,
                    &req_detail.content_md,
                    &selected_cases,
                    &creds,
                    &env_name,
                    req.extra_instructions.as_deref().unwrap_or(""),
                    &caps,
                    &llm_cfg.provider,
                    &llm_cfg.model_name,
                    adk_llm,
                )
                .await
            {
                Ok(d) => d,
                Err(err) => {
                    warn!(error = %err, "ADK data plan generation failed; falling back to deterministic blueprint");
                    self.emit_plan_progress(
                        &req_id,
                        "committing_plan",
                        84,
                        format!("AI 规划调用未返回结构化方案，已自动切换本地确定性蓝图兜底（原因：{err}）"),
                        None,
                    );
                    build_deterministic_plan_draft(&req_detail.title, &selected_cases, &creds, &env_name)
                }
            }
        } else {
            self.emit_plan_progress(
                &req_id,
                "committing_plan",
                70,
                "未配置远端大模型，正在使用本地确定性规则生成跨系统造数蓝图...",
                None,
            );
            build_deterministic_plan_draft(&req_detail.title, &selected_cases, &creds, &env_name)
        };

        self.emit_plan_progress(
            &req_id,
            "saving",
            92,
            format!(
                "已生成 {} 项有序造数任务与 {} 个账号角色槽位，正在持久化到工作台...",
                draft.items.len(),
                draft.account_bindings.len()
            ),
            None,
        );

        let plan_id = format!("tdp_{}", ulid::Ulid::generate());
        let now = Utc::now().to_rfc3339();
        let plan_name = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{} · 造数与账号准备计划 ({env_name})", req_detail.title));
        let bindings_json =
            serde_json::to_string(&draft.account_bindings).unwrap_or_else(|_| "[]".to_string());

        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO test_data_plans
             (id, requirement_id, name, environment, account_source_doc_url, agent_id, status,
              account_bindings_json, summary, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, 'draft', ?, ?, ?, ?)",
        )
        .bind(&plan_id)
        .bind(&req.requirement_id)
        .bind(&plan_name)
        .bind(&env_name)
        .bind(req.account_source_doc_url.as_deref().unwrap_or("").trim())
        .bind(caps.agent.as_ref().map(|a| a.id.as_str()))
        .bind(&bindings_json)
        .bind(&draft.summary)
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        for (idx, item) in draft.items.iter().enumerate() {
            let item_id = format!("tdi_{}", ulid::Ulid::generate());
            let linked_json =
                serde_json::to_string(&item.linked_case_ids).unwrap_or_else(|_| "[]".to_string());
            let mode = normalize_execution_mode(&item.execution_mode);
            sqlx::query(
                "INSERT INTO test_data_items
                 (id, plan_id, seq_order, title, system_name, execution_mode, target_url,
                  target_app_bundle, required_account_role, credential_id, linked_case_ids_json,
                  spec_md, expected_artifact, status, actual_result_md, tool_calls_json,
                  evidence_json, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending', '', '[]', '[]', ?)",
            )
            .bind(&item_id)
            .bind(&plan_id)
            .bind((idx + 1) as i64)
            .bind(item.title.trim())
            .bind(item.system_name.trim())
            .bind(mode)
            .bind(item.target_url.trim())
            .bind(item.target_app_bundle.trim())
            .bind(item.required_account_role.trim())
            .bind(item.credential_id.as_deref().filter(|s| !s.trim().is_empty()))
            .bind(&linked_json)
            .bind(item.spec_md.trim())
            .bind(item.expected_artifact.trim())
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;

        self.emit_plan_progress(
            &req_id,
            "done",
            100,
            format!(
                "造数方案「{plan_name}」规划完成（{} 项任务 / {} 个账号槽位）",
                draft.items.len(),
                draft.account_bindings.len()
            ),
            None,
        );
        self.feishu_bots.notify_agent_task_outcome(
            caps.agent.as_ref().map(|a| a.id.as_str()).or(req.agent_id.as_deref()),
            "data_prep",
            format!("AI 造数方案规划「{plan_name}」"),
            true,
            format!(
                "已生成 {} 项有序跨系统造数任务与 {} 个测试账号角色槽位（环境：{env_name}）。",
                draft.items.len(),
                draft.account_bindings.len()
            ),
        );
        self.emit_changed();
        self.get_plan_detail(&plan_id).await
    }

    pub async fn upsert_item(
        &self,
        plan_id: &str,
        req: UpsertTestDataItemRequest,
    ) -> EngineResult<TestDataItemDto> {
        let _ = self.get_plan_detail(plan_id).await?;
        if req.title.trim().is_empty() {
            return Err(EngineError::BadRequest("造数任务标题不能为空".to_string()));
        }
        let now = Utc::now().to_rfc3339();
        let mode = normalize_execution_mode(&req.execution_mode);
        let status = normalize_item_status(&req.status);
        let linked_json =
            serde_json::to_string(&req.linked_case_ids).unwrap_or_else(|_| "[]".to_string());

        let item_id = if let Some(existing_id) =
            req.id.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            sqlx::query(
                "UPDATE test_data_items
                 SET seq_order = ?, title = ?, system_name = ?, execution_mode = ?,
                     target_url = ?, target_app_bundle = ?,
                     required_account_role = ?, credential_id = ?, linked_case_ids_json = ?,
                     spec_md = ?, expected_artifact = ?, status = ?, actual_result_md = ?,
                     updated_at = ?
                 WHERE id = ? AND plan_id = ?",
            )
            .bind(req.seq_order.max(1) as i64)
            .bind(req.title.trim())
            .bind(req.system_name.trim())
            .bind(mode)
            .bind(req.target_url.trim())
            .bind(req.target_app_bundle.trim())
            .bind(req.required_account_role.trim())
            .bind(req.credential_id.as_deref().filter(|s| !s.trim().is_empty()))
            .bind(&linked_json)
            .bind(req.spec_md.trim())
            .bind(req.expected_artifact.trim())
            .bind(status)
            .bind(req.actual_result_md.trim())
            .bind(&now)
            .bind(existing_id)
            .bind(plan_id)
            .execute(&self.pool)
            .await?;
            existing_id.to_string()
        } else {
            let id = format!("tdi_{}", ulid::Ulid::generate());
            sqlx::query(
                "INSERT INTO test_data_items
                 (id, plan_id, seq_order, title, system_name, execution_mode, target_url,
                  target_app_bundle, required_account_role, credential_id, linked_case_ids_json,
                  spec_md, expected_artifact, status, actual_result_md, tool_calls_json,
                  evidence_json, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, '[]', '[]', ?)",
            )
            .bind(&id)
            .bind(plan_id)
            .bind(req.seq_order.max(1) as i64)
            .bind(req.title.trim())
            .bind(req.system_name.trim())
            .bind(mode)
            .bind(req.target_url.trim())
            .bind(req.target_app_bundle.trim())
            .bind(req.required_account_role.trim())
            .bind(req.credential_id.as_deref().filter(|s| !s.trim().is_empty()))
            .bind(&linked_json)
            .bind(req.spec_md.trim())
            .bind(req.expected_artifact.trim())
            .bind(status)
            .bind(req.actual_result_md.trim())
            .bind(&now)
            .execute(&self.pool)
            .await?;
            id
        };

        self.recompute_plan_status(plan_id).await?;
        self.emit_changed();
        let row: ItemRow = sqlx::query_as(
            "SELECT id, plan_id, seq_order, title, system_name, execution_mode, target_url,
                    target_app_bundle, required_account_role, credential_id, linked_case_ids_json,
                    spec_md, expected_artifact, status, actual_result_md, tool_calls_json,
                    evidence_json, updated_at
             FROM test_data_items WHERE id = ?",
        )
        .bind(&item_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.into())
    }

    pub async fn update_plan_account_bindings(
        &self,
        plan_id: &str,
        bindings: Vec<TestAccountBindingDto>,
    ) -> EngineResult<TestDataPlanDetailDto> {
        let _ = self.get_plan_detail(plan_id).await?;
        let json_str = serde_json::to_string(&bindings).unwrap_or_else(|_| "[]".to_string());
        sqlx::query("UPDATE test_data_plans SET account_bindings_json = ?, updated_at = ? WHERE id = ?")
            .bind(&json_str)
            .bind(Utc::now().to_rfc3339())
            .bind(plan_id)
            .execute(&self.pool)
            .await?;
        self.emit_changed();
        self.get_plan_detail(plan_id).await
    }

    pub async fn delete_item(&self, plan_id: &str, item_id: &str) -> EngineResult<()> {
        let res = sqlx::query("DELETE FROM test_data_items WHERE id = ? AND plan_id = ?")
            .bind(item_id)
            .bind(plan_id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(EngineError::NotFound("未找到指定的造数项".to_string()));
        }
        self.recompute_plan_status(plan_id).await?;
        self.emit_changed();
        Ok(())
    }

    /// 异步非阻塞启动造数计划执行（专供桌面客户端调用）：
    /// 立即返回 `status = running` 的计划快照并在后台执行，每完成一步实时落库并推送 `test_data` 事件，支持随时调用 `cancel_plan` 中止。
    pub async fn start_execute_plan(
        &self,
        req: ExecuteTestDataPlanRequest,
    ) -> EngineResult<TestDataPlanDetailDto> {
        let detail = self.get_plan_detail(&req.plan_id).await?;
        {
            let guard = self.active_plan_cancels.lock().await;
            if guard.contains_key(&req.plan_id) {
                return Ok(detail);
            }
        }
        let target_items: Vec<TestDataItemDto> = if req.item_ids.is_empty() {
            detail
                .items
                .iter()
                .filter(|it| {
                    it.status != "ready"
                        && it.status != "skipped"
                        && it.execution_mode != "manual_confirm"
                })
                .cloned()
                .collect()
        } else {
            detail
                .items
                .iter()
                .filter(|it| {
                    req.item_ids.iter().any(|id| id == &it.id)
                        && it.execution_mode != "manual_confirm"
                })
                .cloned()
                .collect()
        };
        if target_items.is_empty() {
            return Ok(detail);
        }

        let (cancel_tx, cancel_rx) = watch::channel(false);
        self.active_plan_cancels
            .lock()
            .await
            .insert(req.plan_id.clone(), cancel_tx);

        let now = Utc::now().to_rfc3339();
        sqlx::query("UPDATE test_data_plans SET status = 'running', updated_at = ? WHERE id = ?")
            .bind(&now)
            .bind(&req.plan_id)
            .execute(&self.pool)
            .await?;
        if let Some(first) = target_items.first() {
            let _ = sqlx::query(
                "UPDATE test_data_items
                 SET status = 'running', actual_result_md = '正在初始化跨端 UI 造数引擎...', tool_calls_json = '[]', updated_at = ?
                 WHERE id = ?",
            )
            .bind(&now)
            .bind(&first.id)
            .execute(&self.pool)
            .await;
        }
        self.emit_changed();

        let svc = self.clone();
        let req_bg = req.clone();
        tokio::spawn(async move {
            let _ = svc.run_plan_items_inner(req_bg, cancel_rx).await;
        });

        self.get_plan_detail(&req.plan_id).await
    }

    /// 中止正在后台执行的造数计划，立即中断 ADK Runner、关闭 Playwright 浏览器与真机 Skydive 帧流。
    pub async fn cancel_plan(&self, plan_id: &str) -> EngineResult<bool> {
        let signaled = {
            let guard = self.active_plan_cancels.lock().await;
            if let Some(tx) = guard.get(plan_id) {
                let _ = tx.send(true);
                true
            } else {
                false
            }
        };
        let now = Utc::now().to_rfc3339();
        let res = sqlx::query(
            "UPDATE test_data_items
             SET status = 'failed',
                 actual_result_md = CASE
                     WHEN actual_result_md = '' THEN '造数任务已被操作者中止'
                     ELSE actual_result_md || '\n（造数任务已被操作者中止）'
                 END,
                 updated_at = ?
             WHERE plan_id = ? AND status = 'running'",
        )
        .bind(&now)
        .bind(plan_id)
        .execute(&self.pool)
        .await?;
        self.recompute_plan_status(plan_id).await?;
        self.emit_changed();
        Ok(signaled || res.rows_affected() > 0)
    }

    /// 驱动 `data_prep` Agent（动态装载全部已绑定 MCP 工具 + SKILL + 凭据库 + Web Playwright / 真机 Skydive UI）同步按序执行造数计划。
    pub async fn execute_plan(
        &self,
        req: ExecuteTestDataPlanRequest,
    ) -> EngineResult<TestDataPlanDetailDto> {
        let (cancel_tx, cancel_rx) = watch::channel(false);
        self.active_plan_cancels
            .lock()
            .await
            .insert(req.plan_id.clone(), cancel_tx);
        self.run_plan_items_inner(req, cancel_rx).await
    }

    async fn flush_item_live_progress(
        &self,
        item_id: &str,
        audits: &[AgentToolCallAudit],
    ) {
        let audits_json = serde_json::to_string(audits).unwrap_or_else(|_| "[]".to_string());
        let latest_note = audits
            .last()
            .map(|a| {
                format!(
                    "【实时执行中 · 已完成 {} 步】最近动作：`{}` ({}ms) — {}",
                    audits.len(),
                    a.tool_name,
                    a.duration_ms,
                    a.summary.chars().take(180).collect::<String>()
                )
            })
            .unwrap_or_else(|| "【实时执行中】正在准备下一步操作...".to_string());
        let _ = sqlx::query(
            "UPDATE test_data_items
             SET tool_calls_json = ?, actual_result_md = ?, updated_at = ?
             WHERE id = ? AND status = 'running'",
        )
        .bind(&audits_json)
        .bind(&latest_note)
        .bind(Utc::now().to_rfc3339())
        .bind(item_id)
        .execute(&self.pool)
        .await;
        self.emit_changed();
    }

    async fn run_plan_items_inner(
        &self,
        req: ExecuteTestDataPlanRequest,
        cancel_rx: watch::Receiver<bool>,
    ) -> EngineResult<TestDataPlanDetailDto> {
        let detail = self.get_plan_detail(&req.plan_id).await?;
        let caps = resolve_agent_capabilities(
            &self.pool,
            &self.skills,
            &self.mcps,
            req.agent_id
                .as_deref()
                .or(detail.plan.agent_id.as_deref()),
            "data_prep",
            true,
        )
        .await;

        let effective_model_id = caps
            .agent
            .as_ref()
            .and_then(|a| a.model_id.as_deref())
            .filter(|s| !s.trim().is_empty());
        let resolved_adk = self.models.resolve_adk_llm(effective_model_id).await?;

        let target_items: Vec<TestDataItemDto> = if req.item_ids.is_empty() {
            detail
                .items
                .iter()
                .filter(|it| it.status != "ready" && it.status != "skipped")
                .cloned()
                .collect()
        } else {
            detail
                .items
                .iter()
                .filter(|it| req.item_ids.iter().any(|id| id == &it.id))
                .cloned()
                .collect()
        };

        if target_items.is_empty() {
            self.active_plan_cancels.lock().await.remove(&req.plan_id);
            self.recompute_plan_status(&req.plan_id).await?;
            self.emit_changed();
            return self.get_plan_detail(&req.plan_id).await;
        }

        sqlx::query("UPDATE test_data_plans SET status = 'running', updated_at = ? WHERE id = ?")
            .bind(Utc::now().to_rfc3339())
            .bind(&req.plan_id)
            .execute(&self.pool)
            .await?;
        self.emit_changed();

        // 预加载本计划中所有已就绪（ready）的前序造数成果，确保客户端逐项点击「AI 执行」时，
        // 后续项（如学生端 #4/#5）也能直接拿到前序备授课已发布的真实课时名、作业名与 ID！
        let mut prior_results_summary = String::new();
        for existing in &detail.items {
            if existing.status == "ready"
                && !target_items.iter().any(|t| t.id == existing.id)
                && !existing.actual_result_md.trim().is_empty()
            {
                prior_results_summary.push_str(&format!(
                    "- #{} [{}] {}：{}\n",
                    existing.seq_order,
                    existing.system_name,
                    existing.title,
                    existing.actual_result_md.chars().take(360).collect::<String>()
                ));
            }
        }
        for item in target_items {
            if *cancel_rx.borrow() {
                break;
            }
            if item.execution_mode == "manual_confirm" {
                continue;
            }
            let now = Utc::now().to_rfc3339();
            sqlx::query(
                "UPDATE test_data_items
                 SET status = 'running', actual_result_md = '【实时执行中】正在初始化 UI 造数通道...', tool_calls_json = '[]', updated_at = ?
                 WHERE id = ?",
            )
            .bind(&now)
            .bind(&item.id)
            .execute(&self.pool)
            .await?;
            self.emit_changed();

            let (status, result_md, audits, evidence) = if let Some((ref llm_cfg, ref adk_llm)) =
                resolved_adk
            {
                self.execute_single_item_with_adk(
                    &detail.plan,
                    &item,
                    &prior_results_summary,
                    req.web_target_url.as_deref(),
                    req.web_headless.unwrap_or(true),
                    req.device_ref.as_deref(),
                    req.target_app_bundle.as_deref(),
                    &caps,
                    &llm_cfg.provider,
                    &llm_cfg.model_name,
                    llm_cfg.supports_vision,
                    Arc::clone(adk_llm),
                    cancel_rx.clone(),
                )
                .await
            } else {
                (
                    "failed".to_string(),
                    "未配置可用大模型，无法驱动测试数据构造 Agent；请先在「模型配置」添加并启用模型，或手工完成造数后标记为已就绪。".to_string(),
                    Vec::new(),
                    Vec::new(),
                )
            };

            let audits_json = serde_json::to_string(&audits).unwrap_or_else(|_| "[]".to_string());
            let ev_json = serde_json::to_string(&evidence).unwrap_or_else(|_| "[]".to_string());
            sqlx::query(
                "UPDATE test_data_items
                 SET status = ?, actual_result_md = ?, tool_calls_json = ?, evidence_json = ?, updated_at = ?
                 WHERE id = ?",
            )
            .bind(&status)
            .bind(&result_md)
            .bind(&audits_json)
            .bind(&ev_json)
            .bind(Utc::now().to_rfc3339())
            .bind(&item.id)
            .execute(&self.pool)
            .await?;
            self.emit_changed();

            if status == "ready" {
                prior_results_summary.push_str(&format!(
                    "- #{} [{}] {}：{}\n",
                    item.seq_order,
                    item.system_name,
                    item.title,
                    result_md.chars().take(280).collect::<String>()
                ));
            }
        }

        let cancelled = *cancel_rx.borrow();
        self.active_plan_cancels.lock().await.remove(&req.plan_id);
        self.recompute_plan_status(&req.plan_id).await?;
        if req.auto_sync_feishu && !cancelled {
            let _ = self
                .publish_plan_to_feishu(PublishDataPlanFeishuRequest {
                    plan_id: req.plan_id.clone(),
                    feishu_bot_id: req.feishu_bot_id.clone(),
                    existing_doc_token: detail.plan.feishu_doc_token.clone(),
                    title: None,
                })
                .await;
        }
        self.emit_changed();
        let final_detail = self.get_plan_detail(&req.plan_id).await?;
        let ready_cnt = final_detail.plan.ready_items;
        let failed_cnt = final_detail.plan.failed_items;
        let total_cnt = final_detail.plan.total_items;
        let succeeded = !cancelled && failed_cnt == 0 && final_detail.plan.status == "ready";
        let mut summary = if cancelled {
            format!("造数任务已中止：已就绪 {ready_cnt}/{total_cnt} 项，失败/未完成 {failed_cnt} 项。")
        } else {
            format!(
                "跨系统造数执行结束：已就绪 {ready_cnt}/{total_cnt} 项，失败/待补 {failed_cnt} 项（计划状态：{}）。",
                final_detail.plan.status
            )
        };
        if let Some(ref doc_url) = final_detail.plan.feishu_doc_url {
            if !doc_url.trim().is_empty() {
                summary.push_str(&format!("\n飞书造数账本：{doc_url}"));
            }
        }
        self.feishu_bots.notify_agent_task_outcome(
            req.agent_id
                .as_deref()
                .or(final_detail.plan.agent_id.as_deref()),
            "data_prep",
            format!("跨系统测试造数「{}」", final_detail.plan.name),
            succeeded,
            summary,
        );
        Ok(final_detail)
    }

    /// 将当前造数计划、脱敏账号映射与实造数据记录落档至飞书云文档（并在 `~/ai-workbench/exports/` 留存本地副本）。
    pub async fn publish_plan_to_feishu(
        &self,
        req: PublishDataPlanFeishuRequest,
    ) -> EngineResult<PublishDataPlanFeishuResultDto> {
        let detail = self.get_plan_detail(&req.plan_id).await?;
        let req_title = if let Some(ref rid) = detail.plan.requirement_id {
            self.requirements
                .get_requirement(rid)
                .await
                .map(|r| r.title)
                .unwrap_or_else(|_| detail.plan.name.clone())
        } else {
            detail.plan.name.clone()
        };
        let creds = self.credentials.list_credentials().await.unwrap_or_default();
        let md = render_data_plan_ledger_markdown(&req_title, &detail, &creds);

        // 1. 始终先在受控目录 ~/ai-workbench/exports/ 落盘本地账本副本
        let export_dir = self.storage.exports_dir();
        let _ = fs::create_dir_all(&export_dir);
        let export_path = export_dir.join(format!("test_data_ledger_{}.md", detail.plan.id));
        fs::write(&export_path, &md)
            .map_err(|e| EngineError::Internal(format!("写入本地测试数据账本失败: {e}")))?;

        let doc_title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("测试数据造数账本 · {}", detail.plan.name));
        let existing_token = req
            .existing_doc_token
            .as_deref()
            .or(detail.plan.feishu_doc_token.as_deref());

        match self
            .feishu_bots
            .publish_feishu_markdown_docx(
                req.feishu_bot_id.as_deref(),
                existing_token,
                &doc_title,
                &md,
            )
            .await
        {
            Ok((doc_token, doc_url)) => {
                let now = Utc::now().to_rfc3339();
                sqlx::query(
                    "UPDATE test_data_plans
                     SET feishu_doc_token = ?, feishu_doc_url = ?, feishu_synced_at = ?, updated_at = ?
                     WHERE id = ?",
                )
                .bind(&doc_token)
                .bind(&doc_url)
                .bind(&now)
                .bind(&now)
                .bind(&detail.plan.id)
                .execute(&self.pool)
                .await?;
                self.emit_changed();
                Ok(PublishDataPlanFeishuResultDto {
                    plan_id: detail.plan.id,
                    feishu_doc_token: Some(doc_token),
                    feishu_doc_url: Some(doc_url.clone()),
                    local_export_path: export_path.to_string_lossy().to_string(),
                    synced_to_feishu: true,
                    message: format!("已将测试数据造数账本同步至飞书云文档：{doc_url}"),
                })
            }
            Err(err) => Ok(PublishDataPlanFeishuResultDto {
                plan_id: detail.plan.id,
                feishu_doc_token: detail.plan.feishu_doc_token,
                feishu_doc_url: detail.plan.feishu_doc_url,
                local_export_path: export_path.to_string_lossy().to_string(),
                synced_to_feishu: false,
                message: format!(
                    "本地账本已保存至 {}；飞书云文档同步失败（{}）",
                    export_path.display(),
                    err
                ),
            }),
        }
    }

    /// 提取某造数计划中各关联测试用例对应的目标账号角色（`case_id -> required_account_role`），
    /// 供阶段三批量调度器按账号角色自动分组排序，减少同一真机上的反复登录/退登切换。
    pub async fn map_case_account_roles(
        &self,
        plan_id: Option<&str>,
        requirement_id: Option<&str>,
    ) -> HashMap<String, String> {
        let resolved_plan_id = if let Some(pid) = plan_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(pid.to_string())
        } else if let Some(rid) = requirement_id.map(str::trim).filter(|s| !s.is_empty()) {
            self.list_plans(Some(rid))
                .await
                .ok()
                .and_then(|list| list.into_iter().next().map(|p| p.id))
        } else {
            None
        };
        let Some(pid) = resolved_plan_id else {
            return HashMap::new();
        };
        let Ok(items) = self.list_items(&pid).await else {
            return HashMap::new();
        };
        let mut map = HashMap::new();
        for it in items {
            let role = it.required_account_role.trim();
            if role.is_empty() {
                continue;
            }
            for cid in it.linked_case_ids {
                if !cid.trim().is_empty() {
                    map.entry(cid).or_insert_with(|| role.to_string());
                }
            }
        }
        map
    }

    /// 供阶段三（自动化测试执行 `test_runs.rs`）读取：将关联的实造测试数据账本 + 脱敏账号占位符拼装为高信噪比执行上下文。
    pub async fn build_execution_context_for_cases(
        &self,
        plan_id: Option<&str>,
        requirement_id: Option<&str>,
        target_case_id: Option<&str>,
    ) -> Option<String> {
        let resolved_plan_id = if let Some(pid) = plan_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(pid.to_string())
        } else if let Some(rid) = requirement_id.map(str::trim).filter(|s| !s.is_empty()) {
            self.list_plans(Some(rid))
                .await
                .ok()
                .and_then(|list| list.into_iter().next().map(|p| p.id))
        } else {
            None
        }?;

        let detail = self.get_plan_detail(&resolved_plan_id).await.ok()?;
        let creds = self.credentials.list_credentials().await.unwrap_or_default();
        let cred_map: HashMap<&str, &crate::test_credentials::TestCredentialDto> =
            creds.iter().map(|c| (c.id.as_str(), c)).collect();

        let mut lines = vec![format!(
            "【关联测试数据账本】{}（环境：{} · 就绪 {}/{} 项{}）",
            detail.plan.name,
            detail.plan.environment,
            detail.plan.ready_items,
            detail.plan.total_items,
            detail
                .plan
                .feishu_doc_url
                .as_deref()
                .map(|u| format!(" · 飞书账本：{u}"))
                .unwrap_or_default()
        )];

        if !detail.plan.account_bindings.is_empty() {
            lines.push("【可用加密测试账号映射（严禁猜测密码，必须原样传入占位符）】".to_string());
            for b in &detail.plan.account_bindings {
                if let Some(cid) = b.credential_id.as_deref().filter(|s| !s.is_empty()) {
                    let cred = cred_map.get(cid).copied();
                    let uname = cred
                        .map(|c| c.username.as_str())
                        .unwrap_or(&b.username_display);
                    let label = cred
                        .map(|c| c.label.trim())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&b.role_label);
                    lines.push(format!(
                        "  - 角色「{}」({}) | 账号标签/页面昵称：「{}」 | 范围/班级：{} | 登录账号：{} | 用户名占位符：`{{{{CRED:{cid}:username}}}}` | 密码占位符：`{{{{CRED:{cid}:password}}}}`",
                        b.role_label, b.role_key, label, b.class_or_scope, uname
                    ));
                } else {
                    lines.push(format!(
                        "  - 角色「{}」({}) | 状态：尚未绑定本地加密凭据（{}）",
                        b.role_label, b.role_key, b.notes
                    ));
                }
            }
            lines.push(
                "【账号识别与切换硬约束】请先观察页面顶部/右上角当前已登录昵称，对照上方「账号标签/页面昵称」确认当前角色：若当前已登录账号正是本用例所需角色，**严禁退出重登同一账号**！仅当当前账号的数据梯度或所属班级不满足本用例前提时，再退出切换为目标角色账号；测试环境切号登录若弹出短信验证码，按已挂载的短信验证码 SKILL 执行。".to_string(),
            );
        }

        let mut ready_lines = Vec::new();
        let mut pending_lines = Vec::new();
        for it in &detail.items {
            let relevant = target_case_id
                .map(|cid| it.linked_case_ids.is_empty() || it.linked_case_ids.iter().any(|x| x == cid))
                .unwrap_or(true);
            if !relevant {
                continue;
            }
            if it.status == "ready" {
                let actual = if it.actual_result_md.trim().is_empty() {
                    it.expected_artifact.trim()
                } else {
                    it.actual_result_md.trim()
                };
                ready_lines.push(format!(
                    "  - ✅ #{} [{}] {}：{}",
                    it.seq_order,
                    it.system_name,
                    it.title,
                    actual.chars().take(240).collect::<String>()
                ));
            } else {
                let actual_note = if it.actual_result_md.trim().is_empty() {
                    String::new()
                } else {
                    format!(
                        "，实际已落地进展：{}",
                        it.actual_result_md.trim().chars().take(220).collect::<String>()
                    )
                };
                pending_lines.push(format!(
                    "  - ⚠️ #{} [{}] {}（当前状态：{}，预期产物：{}{}）",
                    it.seq_order,
                    it.system_name,
                    it.title,
                    it.status,
                    it.expected_artifact.trim().chars().take(120).collect::<String>(),
                    actual_note
                ));
            }
        }

        if !ready_lines.is_empty() {
            lines.push("【已就绪实造测试数据】".to_string());
            lines.extend(ready_lines);
        }
        if !pending_lines.is_empty() {
            lines.push("【尚未就绪的前置造数项（执行时若命中对应前置请如实记录缺口，勿伪造通过）】".to_string());
            lines.extend(pending_lines);
        }

        Some(lines.join("\n"))
    }

    async fn hydrate_plan_row(&self, r: PlanRow) -> EngineResult<TestDataPlanDto> {
        let items = self.list_items(&r.id).await?;
        let total = items.len() as i32;
        let ready = items.iter().filter(|i| i.status == "ready").count() as i32;
        let failed = items.iter().filter(|i| i.status == "failed").count() as i32;
        let pending = items
            .iter()
            .filter(|i| i.status == "pending" || i.status == "running")
            .count() as i32;
        Ok(TestDataPlanDto {
            id: r.id,
            requirement_id: r.requirement_id,
            name: r.name,
            environment: r.environment,
            account_source_doc_url: r.account_source_doc_url,
            agent_id: r.agent_id,
            status: r.status,
            account_bindings: serde_json::from_str(&r.account_bindings_json).unwrap_or_default(),
            summary: r.summary,
            feishu_doc_token: r.feishu_doc_token,
            feishu_doc_url: r.feishu_doc_url,
            feishu_synced_at: r.feishu_synced_at,
            total_items: total,
            ready_items: ready,
            failed_items: failed,
            pending_items: pending,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }

    async fn list_items(&self, plan_id: &str) -> EngineResult<Vec<TestDataItemDto>> {
        let rows: Vec<ItemRow> = sqlx::query_as(
            "SELECT id, plan_id, seq_order, title, system_name, execution_mode, target_url,
                    target_app_bundle, required_account_role, credential_id, linked_case_ids_json,
                    spec_md, expected_artifact, status, actual_result_md, tool_calls_json,
                    evidence_json, updated_at
             FROM test_data_items
             WHERE plan_id = ?
             ORDER BY seq_order ASC, id ASC",
        )
        .bind(plan_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn recompute_plan_status(&self, plan_id: &str) -> EngineResult<()> {
        let items = self.list_items(plan_id).await?;
        let status = if items.is_empty() {
            "draft"
        } else if items.iter().any(|i| i.status == "running") {
            "running"
        } else if items
            .iter()
            .all(|i| i.status == "ready" || i.status == "skipped")
        {
            "ready"
        } else if items.iter().any(|i| i.status == "ready") {
            "partial"
        } else if items.iter().any(|i| i.status == "failed") {
            "failed"
        } else {
            "draft"
        };
        sqlx::query("UPDATE test_data_plans SET status = ?, updated_at = ? WHERE id = ?")
            .bind(status)
            .bind(Utc::now().to_rfc3339())
            .bind(plan_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn plan_with_adk_agent(
        &self,
        requirement_id: &str,
        req_title: &str,
        req_md: &str,
        cases: &[crate::requirements::TestCaseDto],
        creds: &[crate::test_credentials::TestCredentialDto],
        environment: &str,
        extra_instructions: &str,
        caps: &crate::agent_runtime::AgentCapabilityBundle,
        provider: &str,
        model_name: &str,
        adk_llm: Arc<dyn adk_rust::Llm>,
    ) -> Result<GeneratedPlanDraft, String> {
        let committed: Arc<Mutex<Option<GeneratedPlanDraft>>> = Arc::new(Mutex::new(None));
        let audits: Arc<Mutex<Vec<AgentToolCallAudit>>> = Arc::new(Mutex::new(Vec::new()));

        let cap_block = caps.build_instruction_block(
            "当前处于【造数规划阶段】：你可以先调用只读 MCP 工具（如 CodeWiki 业务知识/接口文档、Archery 测试库表结构或账号查询）核实真实系统接口与现有测试数据，最后必须调用 commit_test_data_plan 提交完整造数计划！",
        );
        let base_persona = caps
            .agent
            .as_ref()
            .map(|a| a.system_prompt.clone())
            .unwrap_or_else(|| "你是跨系统测试数据构造专家 Agent。".to_string());

        let system_prompt = format!(
            "{base_persona}\n\n{cap_block}\n\n\
             规划要求（UI 自动化造数优先）：\n\
             1. 针对复杂多系统需求（如备授课 Web 端创建课时/练习并布置 → 多梯度学生在真机 App 完成学习/练习/错题/自学 → 数据库只读核验），按真实业务依赖顺序拆出清晰、可落地的造数步骤；\n\
             2. **明确采用 UI 自动化造数而非直接写接口**：\n\
                - Web 教师端/后台管理系统（如备授课系统）统一设 `execution_mode=\"web_ui\"` 并尽量填入已知测试环境入口 `target_url`（如 `https://school-test.yangcongxueyuan.com/`）；\n\
                - 移动端学生 App（如智课学生端）统一设 `execution_mode=\"device_ui\"` 并填入 `target_app_bundle`（如 `com.yangcong345.zhike`）；\n\
                - 仅账号入班/落库状态只读核验项设 `execution_mode=\"mcp_tool\"`（调用 Archery / CodeWiki 等只读 MCP）；跨端核验设 `execution_mode=\"hybrid\"`；\n\
                - 飞书账本同步由系统自动完成，无需单独设置阻塞型 `manual_confirm` 项；\n\
             3. 将已有本地加密凭据尽可能自动匹配到角色槽位（填 credential_id，涵盖老师、主测班级多名不同梯度学生、切班对比学生），缺失的角色标 status=\"missing\" 并给出获取方式；\n\
             4. 【严格步数预算】规划阶段最多只调用 2 次只读 MCP 工具补充最关键的业务/库表信息（切忌反复列库探表！），第 3 轮前必须调用 `commit_test_data_plan` 工具提交结构化计划，严禁仅输出纯文本。"
        );

        let mut gen_cfg = GenerateContentConfig {
            temperature: Some(0.15),
            max_output_tokens: Some(4096),
            ..GenerateContentConfig::default()
        };
        if provider.eq_ignore_ascii_case("deepseek")
            || model_name.to_ascii_lowercase().contains("deepseek")
        {
            adk_rust::RequestOptions::default()
                .with_effort(adk_rust::EffortLevel::Low)
                .apply(&mut gen_cfg);
        }

        let mut builder = LlmAgentBuilder::new("data_prep_planner")
            .description("Cross-system Test Data Preparation Planner")
            .static_instruction(system_prompt.clone())
            .model(Arc::clone(&adk_llm))
            .generate_content_config(gen_cfg.clone())
            .max_iterations(5)
            .tool_execution_strategy(ToolExecutionStrategy::Sequential);

        builder = builder.tool(Arc::new(CommitPlanAdkTool {
            committed: Arc::clone(&committed),
        }));
        builder = builder.tool(Arc::new(ListTestCredentialsAdkTool {
            credentials: self.credentials.clone(),
            audits: Arc::clone(&audits),
        }));
        if !caps.skills.is_empty() {
            builder = builder.tool(Arc::new(ReadSkillReferenceAdkTool {
                storage: self.storage.clone(),
                skills: caps.skills.clone(),
                audits: Arc::clone(&audits),
            }));
        }
        // 挂载只读 MCP 工具供规划阶段查业务知识与测试库现状（工具数 > 14 时启用 System 1 动态路由裁剪）
        let dec_svc = crate::decision::DecisionService::new(self.models.clone());
        let plan_mcp_tools = if caps.mcp_tools.len() > 14 {
            self.emit_plan_progress(
                requirement_id,
                "routing_mcp",
                36,
                format!(
                    "已挂载 {} 个 MCP 工具，正在通过 System 1 决策模型筛选最相关的造数探测工具...",
                    caps.mcp_tools.len()
                ),
                None,
            );
            if let Some(routing) = dec_svc
                .select_relevant_mcp_tools(
                    &format!("造数规划：{req_title}"),
                    &caps.mcp_tools,
                    14,
                )
                .await
            {
                let routing_summary = format!(
                    "System 1 决策路由：{} -> {} 个造数规划相关 MCP 工具（耗时 {}ms）",
                    routing.total_tools,
                    routing.kept_indices.len(),
                    routing.latency_ms
                );
                self.emit_plan_progress(
                    requirement_id,
                    "routing_mcp",
                    42,
                    routing_summary.clone(),
                    Some(routing.model.clone()),
                );
                audits.lock().await.push(AgentToolCallAudit {
                    tool_name: "jev_mcp_routing".to_string(),
                    server_name: Some(routing.model),
                    ok: true,
                    duration_ms: routing.latency_ms as i64,
                    summary: routing_summary,
                });
                routing
                    .kept_indices
                    .into_iter()
                    .filter_map(|i| caps.mcp_tools.get(i).cloned())
                    .collect()
            } else {
                caps.mcp_tools.clone()
            }
        } else {
            caps.mcp_tools.clone()
        };
        for desc in &plan_mcp_tools {
            builder = builder.tool(Arc::new(McpProxyAdkTool {
                descriptor: desc.clone(),
                mcps: self.mcps.clone(),
                audits: Arc::clone(&audits),
                read_only_guard: true,
                decision: None,
                intent_context: String::new(),
            }));
        }

        let adk_agent = builder
            .build()
            .map_err(|e| format!("构建造数规划 ADK Agent 失败: {e}"))?;
        let session_service: Arc<dyn SessionService> = Arc::new(InMemorySessionService::new());
        let sid_str = format!("tdp_plan_{}", ulid::Ulid::generate());
        session_service
            .create(CreateRequest {
                app_name: DATA_PREP_ADK_APP_NAME.to_string(),
                user_id: "local_user".to_string(),
                session_id: Some(sid_str.clone()),
                state: HashMap::new(),
            })
            .await
            .map_err(|e| format!("创建规划会话失败: {e}"))?;

        let runner = Runner::builder()
            .app_name(DATA_PREP_ADK_APP_NAME)
            .agent(Arc::new(adk_agent))
            .session_service(session_service)
            .intra_compaction_config(build_intra_compaction_config(10_000, 3))
            .intra_compaction_summarizer(Arc::new(InstrumentedLlmEventSummarizer::new(
                Arc::clone(&adk_llm),
                None,
            )))
            .build()
            .map_err(|e| format!("构建规划 Runner 失败: {e}"))?;

        let cases_digest: Vec<String> = cases
            .iter()
            .take(30)
            .map(|c| {
                format!(
                    "- [id={} | {} | {} | {}] {} | 前置：{}",
                    c.id,
                    c.acceptance_id,
                    c.priority,
                    c.module_path,
                    c.title,
                    c.preconditions.chars().take(120).collect::<String>()
                )
            })
            .collect();
        let creds_digest: Vec<String> = creds
            .iter()
            .take(25)
            .map(|c| {
                format!(
                    "- id={} | label={} | scope={} | username={}",
                    c.id, c.label, c.target_scope, c.username
                )
            })
            .collect();

        let user_prompt = format!(
            "请为以下需求制定完整的【跨系统测试数据与账号准备计划】（目标环境：{environment}）：\n\n\
             ## 需求标题：{req_title}\n\
             ## 需求核心摘要（前 4000 字）：\n{}\n\n\
             ## 待支撑测试用例清单（共 {} 条，展示前 30 条）：\n{}\n\n\
             ## 本地已有加密测试凭据清单（共 {} 条）：\n{}\n\n\
             {}\n\
             请按需调用已挂载的只读 MCP 工具了解业务或核对账号后，立即调用 `commit_test_data_plan` 提交完整造数计划。",
            req_md.chars().take(4000).collect::<String>(),
            cases.len(),
            cases_digest.join("\n"),
            creds.len(),
            if creds_digest.is_empty() {
                "（当前为空，请标注需要从飞书文档导入或通过 MCP 查询的账号角色）".to_string()
            } else {
                creds_digest.join("\n")
            },
            if extra_instructions.trim().is_empty() {
                String::new()
            } else {
                format!("## 补充要求：\n{}\n", extra_instructions.trim())
            }
        );

        let user_id = UserId::try_from("local_user").map_err(|e| e.to_string())?;
        let session_id = SessionId::try_from(sid_str.as_str()).map_err(|e| e.to_string())?;
        let invocation = runner
            .start_with_config(
                user_id,
                session_id,
                Content::new("user").with_text(user_prompt.clone()),
                Some(RunConfig::builder().streaming_mode(StreamingMode::None).build()),
            )
            .await
            .map_err(|e| format!("启动造数规划 Runner 失败: {e}"))?;

        let mut stream = invocation.into_events();
        let mut emitted_audits = audits.lock().await.len();
        let mut round_idx = 0i32;
        self.emit_plan_progress(
            requirement_id,
            "probing_mcp",
            46,
            format!(
                "Agent「data_prep_planner」已启动（可用 {} 个只读 MCP 工具），正在分析需求并规划探测步骤...",
                plan_mcp_tools.len()
            ),
            None,
        );
        let _ = tokio::time::timeout(Duration::from_secs(75), async {
            while let Some(ev) = stream.next().await {
                if let Ok(ev) = ev {
                    if let Some(err_msg) = ev.llm_response.error_message {
                        self.emit_plan_progress(
                            requirement_id,
                            "probing_mcp",
                            70,
                            format!("探索阶段模型返回提示：{err_msg}"),
                            None,
                        );
                        break;
                    }
                    if let Some(content) = ev.llm_response.content.as_ref() {
                        let mut called_tools: Vec<String> = Vec::new();
                        for part in &content.parts {
                            if let Part::FunctionCall { name, .. } = part {
                                called_tools.push(name.clone());
                            }
                        }
                        if !called_tools.is_empty() {
                            round_idx += 1;
                            let pct = (48 + round_idx * 7).min(74);
                            let is_commit = called_tools
                                .iter()
                                .any(|n| n == "commit_test_data_plan");
                            if is_commit {
                                self.emit_plan_progress(
                                    requirement_id,
                                    "committing_plan",
                                    84,
                                    "AI 正在提交结构化跨系统造数方案与账号角色映射...",
                                    None,
                                );
                            } else {
                                self.emit_plan_progress(
                                    requirement_id,
                                    "probing_mcp",
                                    pct,
                                    format!(
                                        "第 {round_idx} 轮探索：正在调用只读工具 [{}]...",
                                        called_tools.join(", ")
                                    ),
                                    None,
                                );
                            }
                        }
                    }
                }
                let new_audits: Vec<AgentToolCallAudit> = {
                    let guard = audits.lock().await;
                    if guard.len() > emitted_audits {
                        let slice = guard[emitted_audits..].to_vec();
                        emitted_audits = guard.len();
                        slice
                    } else {
                        Vec::new()
                    }
                };
                for a in new_audits {
                    let pct = (52 + (emitted_audits as i32) * 6).min(76);
                    let status_txt = if a.ok { "完成" } else { "异常" };
                    self.emit_plan_progress(
                        requirement_id,
                        "probing_mcp",
                        pct,
                        format!(
                            "工具「{}」探测{status_txt}（{}ms）",
                            a.tool_name, a.duration_ms
                        ),
                        Some(a.summary.chars().take(160).collect()),
                    );
                }
                if committed.lock().await.is_some() {
                    break;
                }
            }
        })
        .await;

        if let Some(done) = committed.lock().await.clone() {
            self.emit_plan_progress(
                requirement_id,
                "committing_plan",
                88,
                format!(
                    "AI 规划完成：共生成 {} 项造数步骤、{} 个账号角色绑定",
                    done.items.len(),
                    done.account_bindings.len()
                ),
                None,
            );
            return Ok(done);
        }

        // 收敛兜底二阶段：若探索阶段消耗完步数尚未提交计划，收敛为仅含 commit_test_data_plan 的单轮汇总调用，保留全部已探测 MCP 事实
        let collected_audits = audits.lock().await.clone();
        self.emit_plan_progress(
            requirement_id,
            "committing_plan",
            78,
            format!(
                "MCP 探索阶段结束（累计 {} 次工具记录），正在收敛生成最终有序造数方案...",
                collected_audits.len()
            ),
            None,
        );
        let audit_summary = if collected_audits.is_empty() {
            "（探索阶段未返回额外 MCP 记录，请直接基于需求、用例与凭据清单提交完整造数计划）".to_string()
        } else {
            collected_audits
                .iter()
                .take(12)
                .map(|a| format!("- `{}` (ok={}): {}", a.tool_name, a.ok, a.summary))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let commit_agent = LlmAgentBuilder::new("data_prep_planner_commit")
            .description("Finalize and commit Test Data Plan")
            .static_instruction(
                "你是测试数据造数规划收敛器。当前不再提供探索工具，你必须基于已有需求和 MCP 探测事实，立即调用 `commit_test_data_plan` 工具提交完整、可执行、按业务先后排序的跨系统造数计划与账号角色映射。",
            )
            .model(Arc::clone(&adk_llm))
            .generate_content_config(gen_cfg)
            .max_iterations(2)
            .tool(Arc::new(CommitPlanAdkTool {
                committed: Arc::clone(&committed),
            }))
            .build()
            .map_err(|e| format!("构建造数规划收敛 Agent 失败: {e}"))?;
        let ss2: Arc<dyn SessionService> = Arc::new(InMemorySessionService::new());
        let sid2 = format!("tdp_commit_{}", ulid::Ulid::generate());
        let _ = ss2
            .create(CreateRequest {
                app_name: DATA_PREP_ADK_APP_NAME.to_string(),
                user_id: "local_user".to_string(),
                session_id: Some(sid2.clone()),
                state: HashMap::new(),
            })
            .await;
        if let Ok(runner2) = Runner::builder()
            .app_name(DATA_PREP_ADK_APP_NAME)
            .agent(Arc::new(commit_agent))
            .session_service(ss2)
            .build()
        {
            if let (Ok(u2), Ok(s2)) = (
                UserId::try_from("local_user"),
                SessionId::try_from(sid2.as_str()),
            ) {
                let commit_prompt = format!(
                    "{user_prompt}\n\n## 已通过 MCP 探测到的真实系统信息：\n{audit_summary}\n\n请立即调用 `commit_test_data_plan` 提交结构化计划（含老师、多梯度学生、切班学生的 credential_id 绑定与按系统分步的造数项）。"
                );
                if let Ok(inv2) = runner2
                    .start_with_config(
                        u2,
                        s2,
                        Content::new("user").with_text(commit_prompt),
                        Some(RunConfig::builder().streaming_mode(StreamingMode::None).build()),
                    )
                    .await
                {
                    let mut st2 = inv2.into_events();
                    let _ = tokio::time::timeout(Duration::from_secs(60), async {
                        while let Some(_ev) = st2.next().await {
                            if committed.lock().await.is_some() {
                                break;
                            }
                        }
                    })
                    .await;
                }
            }
        }

        let guard = committed.lock().await;
        guard
            .clone()
            .ok_or_else(|| "造数规划 Agent 未调用 commit_test_data_plan".to_string())
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_single_item_with_adk(
        &self,
        plan: &TestDataPlanDto,
        item: &TestDataItemDto,
        prior_results_summary: &str,
        plan_web_target_url: Option<&str>,
        web_headless: bool,
        device_ref: Option<&str>,
        plan_target_app_bundle: Option<&str>,
        caps: &crate::agent_runtime::AgentCapabilityBundle,
        provider: &str,
        model_name: &str,
        supports_vision: bool,
        adk_llm: Arc<dyn adk_rust::Llm>,
        cancel_rx: watch::Receiver<bool>,
    ) -> (String, String, Vec<AgentToolCallAudit>, Vec<String>) {
        let audits: Arc<Mutex<Vec<AgentToolCallAudit>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded: Arc<Mutex<Option<(String, String, Vec<String>)>>> =
            Arc::new(Mutex::new(None));
        let last_screenshot: Arc<Mutex<Option<(String, Vec<u8>)>>> = Arc::new(Mutex::new(None));

        let effective_web_url = (!item.target_url.trim().is_empty())
            .then(|| item.target_url.trim().to_string())
            .or_else(|| {
                plan_web_target_url
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .or_else(|| extract_first_http_url(&item.spec_md));
        let effective_app_bundle = (!item.target_app_bundle.trim().is_empty())
            .then(|| item.target_app_bundle.trim().to_string())
            .or_else(|| {
                plan_target_app_bundle
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });

        let enable_web_ui = item.execution_mode == "web_ui"
            || (item.execution_mode == "hybrid" && effective_web_url.is_some());
        let needs_mobile_check =
            item.execution_mode == "device_ui" || item.execution_mode == "hybrid";
        let requested_device_ref = device_ref
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // 校验并解析在线移动端真机：
        // 严禁将 `web:playwright-default` / `desktop_macos` 宿主机误路由给 `device_ui` 移动端 App 造数项；
        // 若前端尚未刷新或误传了非移动设备，实时扫描本机设备并自动选用首个就绪的 Android / HarmonyOS / iOS 真机；
        // 若当前确实无在线移动真机，对 `device_ui` 项立即快速失败并给出离线设备诊断，零模型 Token 浪费。
        let (mobile_device_ref, resolved_mobile_platform, offline_mobile_hints) =
            if needs_mobile_check {
                let rt_scan = self.edge.clone();
                let all_devices = tokio::task::spawn_blocking(move || rt_scan.list_local_devices())
                    .await
                    .unwrap_or_default();
                let (chosen, offline_mobiles) =
                    select_ready_mobile_device(&all_devices, requested_device_ref.as_deref());
                match chosen {
                    Some((eref, plat)) => (Some(eref), Some(plat), offline_mobiles),
                    None => (None, None, offline_mobiles),
                }
            } else {
                (None, None, Vec::new())
            };

        let enable_device_ui = needs_mobile_check && mobile_device_ref.is_some();

        // 若明确要求走 device_ui 但当前无在线移动真机，立即快速失败并给出明确修复指引（避免空耗模型步数或误操作宿主机桌面）
        if item.execution_mode == "device_ui" && !enable_device_ui {
            let offline_note = if offline_mobile_hints.is_empty() {
                "当前未扫描到任何已连接的 Android / HarmonyOS 真机。".to_string()
            } else {
                format!(
                    "当前仅发现离线/未就绪移动设备：{}。",
                    offline_mobile_hints.join("；")
                )
            };
            let ignored_note = match requested_device_ref.as_deref() {
                Some(r) if r.starts_with("web:") || r.starts_with("desktop") => {
                    format!("（已自动拦截非移动设备 `{r}`，避免误操作宿主机桌面。）")
                }
                _ => String::new(),
            };
            return (
                "failed".to_string(),
                format!(
                    "本造数项执行方式为 `device_ui`（真机 App UI 自动化造数），{offline_note}{ignored_note}\n请唤醒手机屏幕、重新连接 USB 或 Wi-Fi ADB/HDC 调试后，在「真机 UI 造数设备」旁点击「刷新」并重试。"
                ),
                Vec::new(),
                Vec::new(),
            );
        }

        let dec_svc = DecisionService::new(self.models.clone());
        let goal_brief: String = format!(
            "[{}] {}：{}",
            item.system_name,
            item.title,
            item.spec_md.chars().take(360).collect::<String>()
        );

        // 1. 按需初始化持久化 Playwright Web 会话（供 web_ui / hybrid 项走真实浏览器 DOM + 视觉 UI 造数）
        let web_session: Option<Arc<PlaywrightWebSession>> = if enable_web_ui {
            match PlaywrightWebSession::spawn(&self.storage, web_headless).await {
                Ok(sess) => Some(Arc::new(sess)),
                Err(err) => {
                    if !enable_device_ui {
                        return (
                            "failed".to_string(),
                            format!("启动 Playwright 交互式浏览器造数引擎失败：{err}"),
                            Vec::new(),
                            Vec::new(),
                        );
                    }
                    warn!(error = %err, "Playwright Web session spawn failed for hybrid item; continuing with mobile UI only");
                    None
                }
            }
        } else {
            None
        };

        // 2. 按需初始化真机前台复用 + Skydive 硬件实时帧流（供 device_ui / hybrid 项走真机 Skydive + Jev 造数）
        let mut mobile_platform: Option<String> = None;
        let mut active_stream_id: Option<String> = None;
        if let (true, Some(ref dref), Some(ref plat)) =
            (enable_device_ui, &mobile_device_ref, &resolved_mobile_platform)
        {
            let plat = plat.clone();

            if let Some(ref bundle) = effective_app_bundle {
                if plat == "android" || plat == "harmony" {
                    let rt_fg = self.edge.clone();
                    let dref_fg = dref.clone();
                    let plat_fg = plat.clone();
                    let b_fg = bundle.clone();
                    let already_fg = tokio::task::spawn_blocking(move || {
                        rt_fg.prepare_mobile_foreground(&dref_fg, Some(&plat_fg), &b_fg)
                    })
                    .await
                    .unwrap_or(false);
                    if already_fg {
                        audits.lock().await.push(AgentToolCallAudit {
                            tool_name: "prepare_mobile_foreground".to_string(),
                            server_name: None,
                            ok: true,
                            duration_ms: 0,
                            summary: format!("目标应用 {bundle} 已在前台且屏幕已唤醒，复用当前会话"),
                        });
                    } else {
                        let rt_la = self.edge.clone();
                        let dref_la = dref.clone();
                        let plat_la = plat.clone();
                        let b_la = bundle.clone();
                        let launch_res = tokio::task::spawn_blocking(move || {
                            rt_la.execute_device_action(
                                &dref_la,
                                Some(&plat_la),
                                &ViewportControlAction::LaunchApp {
                                    bundle_name: b_la,
                                    ability_name: None,
                                },
                            )
                        })
                        .await;
                        if let Ok(r) = launch_res {
                            audits.lock().await.push(AgentToolCallAudit {
                                tool_name: format!("launch_app({bundle})"),
                                server_name: None,
                                ok: r.ok,
                                duration_ms: 0,
                                summary: r.summary,
                            });
                        }
                        tokio::time::sleep(Duration::from_millis(1600)).await;
                    }
                }
            }
            let sid = self
                .edge
                .start_skydive_stream(dref, Some(&plat), 3, 4, 960)
                .await;
            active_stream_id = Some(sid);
            mobile_platform = Some(plat);
        }

        let ui_mode_active = web_session.is_some() || active_stream_id.is_some();
        let cap_block = caps.build_instruction_block(
            "当前处于【UI 自动化测试数据构造阶段】：请通过真实 UI 交互工具（Web 端使用 `seed_web_action`，移动端真机使用 `seed_device_action`）完整模拟真实老师/学生操作完成造数，并结合已挂载的只读数据库/知识库 MCP 核验数据落库；完成或确认受阻后必须调用 `record_seeded_data_result` 提交真实结果！",
        );
        let base_persona = caps
            .agent
            .as_ref()
            .map(|a| a.system_prompt.clone())
            .unwrap_or_else(|| "你是跨系统测试数据构造专家 Agent。".to_string());

        let system_prompt = format!(
            "{base_persona}\n\n{cap_block}\n\n\
             UI 自动化造数执行纪律：\n\
             1. **坚持真实 UI 操作造数，严禁伪造实体 ID 或虚报完成**：\n\
                - 若挂载了 `seed_web_action`（Playwright 持久化浏览器，支持 `navigate`/`observe`/`click`/`fill`/`select_option`/`press`/`scroll`/`wait`）：先 `navigate` 打开目标 Web 系统（如备授课测试环境），优先用返回 DOM 清单里的 `ref_id`（`w1..w120`）或 `match_text` 精准点击和填写；每次操作后会自动返回最新页面截图、可交互元素列表与 Jev 画面信号；\n\
                - 若挂载了 `seed_device_action`（Skydive 实时流 + Jev System 1 真机操控，支持 `observe`/`launch_app`/`tap`/`swipe`/`input_text`/`key`/`wait`）：\n\
                  * 先 `observe` 查看当前画面与右上角/个人中心当前登录账号；若已经是目标账号则直接复用，勿无故退出重登；若为其他账号请先退出再切换目标账号登录；\n\
                  * **切勿误点测试包边缘悬浮调试齿轮图标**（如 WebView Eruda/vConsole 调试球）；若不慎点开 Console/Elements 调试抽屉，只需**再次点击该悬浮齿轮图标**即可立即关闭，切勿反复按物理 BACK；\n\
                  * 播放教学微课视频需达成 100% 进度时：优先选择该课时内时长最短的微课（如 20s~50s 短视频），或点播放栏「倍速」/直接 `wait`（单次最长支持 30000ms）；若视频中途弹出互动讨论/答题浮层，先关闭或作答浮层后再继续；\n\
                  * 完成课堂视频后若规格同时要求练习作业，务必返回「全部任务」切换到「练习」Tab 完成全部题目并点击提交，截图留存提交结果与正确率；\n\
             2. **加密测试账号安全填写规范**：本地加密凭据库中每条账号均已安全保存真实用户名与密码，填写登录表单时务必在 `text` 中原样传入 `{{{{CRED:<id>:username}}}}` 与 `{{{{CRED:<id>:password}}}}`，引擎会在发送给浏览器/真机前于内存中自动替换为真实明文，严禁猜测密码，严禁在任何总结里输出明文密码；\n\
             3. **只读核验**：已挂载的 Archery / CodeWiki 等只读 MCP 可用于核对班级/账号/任务落库状态；\n\
             4. **步数与收敛纪律**：每轮专注推进一个真实界面动作；若遇到测试环境短信验证码/「需要验证您的手机号」风控弹窗，**先检查上方已挂载的 SKILL 规范**——若已挂载 SKILL 提供了测试环境短信验证码处理指引（如先点获取验证码再输入指定测试验证码并确认），严格按 SKILL 步骤执行；仅当未挂载相关 SKILL、按 SKILL 执行后仍报错，或遇到图形验证码/账号未开通权限/页面报错等无法绕过的阻断时，严禁盲猜验证码或反复空转，立即调用 `record_seeded_data_result` 提交最终状态（`ready` / `failed` / `skipped`）、真实构造出的实体名称/ID/数据表现与截图/查库证据。"
        );

        let mut gen_cfg = GenerateContentConfig {
            temperature: Some(0.1),
            max_output_tokens: Some(3072),
            ..GenerateContentConfig::default()
        };
        if provider.eq_ignore_ascii_case("deepseek")
            || model_name.to_ascii_lowercase().contains("deepseek")
        {
            adk_rust::RequestOptions::default()
                .with_effort(adk_rust::EffortLevel::Low)
                .apply(&mut gen_cfg);
        }

        let mut builder = LlmAgentBuilder::new("data_prep_executor")
            .description("Cross-system UI Automated Test Data Seeding Executor")
            .static_instruction(system_prompt)
            .model(Arc::clone(&adk_llm))
            .generate_content_config(gen_cfg.clone())
            .max_iterations(if ui_mode_active { 48 } else { 14 })
            .tool_execution_strategy(ToolExecutionStrategy::Sequential)
            .history_processor(Box::new(|_cb_ctx, mut contents| {
                Box::pin(async move {
                    let _ = prune_old_inline_images(&mut contents, 2);
                    Ok(contents)
                })
            }));

        builder = builder.tool(Arc::new(RecordSeededResultAdkTool {
            recorded: Arc::clone(&recorded),
        }));
        builder = builder.tool(Arc::new(ListTestCredentialsAdkTool {
            credentials: self.credentials.clone(),
            audits: Arc::clone(&audits),
        }));
        if !caps.skills.is_empty() {
            builder = builder.tool(Arc::new(ReadSkillReferenceAdkTool {
                storage: self.storage.clone(),
                skills: caps.skills.clone(),
                audits: Arc::clone(&audits),
            }));
        }

        // 挂载当前 Agent 绑定的非禁用 MCP 工具：
        // - 纯 UI 自动化造数模式（web_ui / device_ui）专注走真实 UI，过滤掉 codewiki/gitnexus/archery/logs 等查文档与只读查库工具，
        //   避免模型在 UI 造数完成后又额外花数分钟穷举库表（数据库核验由专门的 mcp_tool / hybrid 项负责）；
        // - hybrid / mcp_tool 模式保留完整查库与业务 MCP 工具，超 14 个时走 System 1（Jev）动态路由裁剪。
        let pure_ui_only = matches!(item.execution_mode.as_str(), "web_ui" | "device_ui");
        let candidate_mcp_tools: Vec<_> = if pure_ui_only {
            caps.mcp_tools
                .iter()
                .filter(|t| {
                    let lower = t.exposed_name.to_ascii_lowercase();
                    !lower.contains("codewiki")
                        && !lower.contains("gitnexus")
                        && !lower.contains("archery")
                        && !lower.contains("logs")
                        && !lower.contains("gateway_tasks")
                })
                .cloned()
                .collect()
        } else if ui_mode_active {
            caps.mcp_tools
                .iter()
                .filter(|t| {
                    let lower = t.exposed_name.to_ascii_lowercase();
                    !lower.contains("codewiki") && !lower.contains("gitnexus")
                })
                .cloned()
                .collect()
        } else {
            caps.mcp_tools.clone()
        };
        let exec_mcp_tools = if candidate_mcp_tools.len() > 14 {
            let route_ctx = format!("执行造数项：{} ({})\n{}", item.title, item.system_name, item.spec_md);
            if let Some(routing) = dec_svc
                .select_relevant_mcp_tools(&route_ctx, &candidate_mcp_tools, 14)
                .await
            {
                audits.lock().await.push(AgentToolCallAudit {
                    tool_name: "jev_mcp_routing".to_string(),
                    server_name: Some(routing.model),
                    ok: true,
                    duration_ms: routing.latency_ms as i64,
                    summary: format!(
                        "System 1 决策路由：{} -> {} 个造数执行相关 MCP 工具",
                        routing.total_tools,
                        routing.kept_indices.len()
                    ),
                });
                routing
                    .kept_indices
                    .into_iter()
                    .filter_map(|i| candidate_mcp_tools.get(i).cloned())
                    .collect()
            } else {
                candidate_mcp_tools
            }
        } else {
            candidate_mcp_tools
        };
        for desc in &exec_mcp_tools {
            builder = builder.tool(Arc::new(McpProxyAdkTool {
                descriptor: desc.clone(),
                mcps: self.mcps.clone(),
                audits: Arc::clone(&audits),
                read_only_guard: false,
                decision: Some(dec_svc.clone()),
                intent_context: format!("测试环境造数项：{}（环境：{}）", item.title, plan.environment),
            }));
        }

        if let Some(ref sess) = web_session {
            builder = builder.tool(Arc::new(SeedWebActionAdkTool {
                session: Arc::clone(sess),
                storage: self.storage.clone(),
                credentials: self.credentials.clone(),
                decision: dec_svc.clone(),
                item_id: item.id.clone(),
                goal_brief: goal_brief.clone(),
                supports_vision,
                step_counter: Arc::new(Mutex::new(0)),
                last_screenshot: Arc::clone(&last_screenshot),
                audits: Arc::clone(&audits),
            }));
        }

        if let (Some(ref dref), Some(ref plat)) = (&mobile_device_ref, &mobile_platform) {
            if enable_device_ui {
                builder = builder.tool(Arc::new(SeedDeviceActionAdkTool {
                    edge: self.edge.clone(),
                    storage: self.storage.clone(),
                    credentials: self.credentials.clone(),
                    decision: dec_svc.clone(),
                    device_ref: dref.clone(),
                    platform: plat.clone(),
                    target_app_bundle: effective_app_bundle.clone(),
                    item_id: item.id.clone(),
                    goal_brief: goal_brief.clone(),
                    active_stream_id: active_stream_id.clone(),
                    supports_vision,
                    state: Arc::new(Mutex::new(SeedDeviceUiState::default())),
                    last_screenshot: Arc::clone(&last_screenshot),
                    audits: Arc::clone(&audits),
                }));
            }
        }

        let adk_agent = match builder.build() {
            Ok(a) => a,
            Err(e) => {
                if let Some(ref sess) = web_session {
                    sess.close().await;
                }
                if let Some(ref sid) = active_stream_id {
                    self.edge.stop_skydive_stream(sid).await;
                }
                if let Some(ref dref) = mobile_device_ref {
                    if enable_device_ui {
                        self.edge.release_device_control_session(dref);
                    }
                }
                return (
                    "failed".to_string(),
                    format!("构建造数执行 ADK Agent 失败：{e}"),
                    Vec::new(),
                    Vec::new(),
                );
            }
        };

        let session_service: Arc<dyn SessionService> = Arc::new(InMemorySessionService::new());
        let sid_str = format!("tdi_exec_{}", ulid::Ulid::generate());
        if let Err(e) = session_service
            .create(CreateRequest {
                app_name: DATA_PREP_ADK_APP_NAME.to_string(),
                user_id: "local_user".to_string(),
                session_id: Some(sid_str.clone()),
                state: HashMap::new(),
            })
            .await
        {
            if let Some(ref sess) = web_session {
                sess.close().await;
            }
            if let Some(ref sid) = active_stream_id {
                self.edge.stop_skydive_stream(sid).await;
            }
            return (
                "failed".to_string(),
                format!("创建造数执行会话失败：{e}"),
                Vec::new(),
                Vec::new(),
            );
        }

        let runner = match Runner::builder()
            .app_name(DATA_PREP_ADK_APP_NAME)
            .agent(Arc::new(adk_agent))
            .session_service(session_service)
            .intra_compaction_config(build_intra_compaction_config(12_000, 3))
            .intra_compaction_summarizer(Arc::new(InstrumentedLlmEventSummarizer::new(
                Arc::clone(&adk_llm),
                None,
            )))
            .build()
        {
            Ok(r) => r,
            Err(e) => {
                if let Some(ref sess) = web_session {
                    sess.close().await;
                }
                if let Some(ref sid) = active_stream_id {
                    self.edge.stop_skydive_stream(sid).await;
                }
                return (
                    "failed".to_string(),
                    format!("构建造数执行 Runner 失败：{e}"),
                    Vec::new(),
                    Vec::new(),
                );
            }
        };

        let cred_hint = if let Some(ref cid) = item.credential_id {
            format!(
                "已绑定加密凭据：`{cid}`（用户名占位符 `{{{{CRED:{cid}:username}}}}`，密码占位符 `{{{{CRED:{cid}:password}}}}`）"
            )
        } else {
            "未预绑定凭据（可先调用 `list_test_credentials` 或已挂载的只读数据库 MCP 查找）".to_string()
        };

        let channel_hint = match (web_session.is_some(), enable_device_ui) {
            (true, true) => format!(
                "已同时挂载 Web Playwright（`seed_web_action`，入口 URL={:?}）与真机 Skydive+Jev（`seed_device_action`，device={:?}, bundle={:?}）双通道",
                effective_web_url, mobile_device_ref, effective_app_bundle
            ),
            (true, false) => format!(
                "已挂载 Web Playwright 持久化浏览器通道（`seed_web_action`，建议先调用 navigate 打开 {:?}）",
                effective_web_url
            ),
            (false, true) => format!(
                "已挂载真机 Skydive+Jev UI 通道（`seed_device_action`，device={:?}, bundle={:?}，请先 observe 核对当前界面与登录账号）",
                mobile_device_ref, effective_app_bundle
            ),
            (false, false) => "纯 MCP 只读查验模式（无 UI 通道）".to_string(),
        };

        let user_prompt = format!(
            "请执行以下跨系统测试造数项（计划：{} · 目标环境：{}）：\n\
             - 序号：#{}\n\
             - 标题：{}\n\
             - 目标系统：{}\n\
             - 执行方式：{}\n\
             - 可用执行通道：{}\n\
             - 所需账号角色：{}（{}）\n\
             - 造数规格与参数：\n{}\n\
             - 预期产出：{}\n\
             {}\n\
             请按真实 UI 操作或只读核验流程稳步推进，完成后务必调用 `record_seeded_data_result` 提交真实结果与证据。",
            plan.name,
            plan.environment,
            item.seq_order,
            item.title,
            item.system_name,
            item.execution_mode,
            channel_hint,
            item.required_account_role,
            cred_hint,
            item.spec_md,
            item.expected_artifact,
            if prior_results_summary.trim().is_empty() {
                String::new()
            } else {
                format!("## 前序已造就绪数据（可直接复用其 ID/账号）：\n{prior_results_summary}")
            }
        );

        let user_id = match UserId::try_from("local_user") {
            Ok(u) => u,
            Err(e) => {
                if let Some(ref sess) = web_session {
                    sess.close().await;
                }
                if let Some(ref sid) = active_stream_id {
                    self.edge.stop_skydive_stream(sid).await;
                }
                return ("failed".to_string(), e.to_string(), Vec::new(), Vec::new());
            }
        };
        let session_id = match SessionId::try_from(sid_str.as_str()) {
            Ok(s) => s,
            Err(e) => {
                if let Some(ref sess) = web_session {
                    sess.close().await;
                }
                if let Some(ref sid) = active_stream_id {
                    self.edge.stop_skydive_stream(sid).await;
                }
                return ("failed".to_string(), e.to_string(), Vec::new(), Vec::new());
            }
        };

        let invocation = match runner
            .start_with_config(
                user_id,
                session_id,
                Content::new("user").with_text(user_prompt.clone()),
                Some(RunConfig::builder().streaming_mode(StreamingMode::None).build()),
            )
            .await
        {
            Ok(inv) => inv,
            Err(e) => {
                if let Some(ref sess) = web_session {
                    sess.close().await;
                }
                if let Some(ref sid) = active_stream_id {
                    self.edge.stop_skydive_stream(sid).await;
                }
                return (
                    "failed".to_string(),
                    format!("启动造数 Runner 失败：{e}"),
                    Vec::new(),
                    Vec::new(),
                );
            }
        };

        let interrupt = invocation.interrupt_token();
        let mut cancel_watch = cancel_rx.clone();
        let cancel_task = tokio::spawn(async move {
            if *cancel_watch.borrow() {
                interrupt.cancel();
                return;
            }
            while cancel_watch.changed().await.is_ok() {
                if *cancel_watch.borrow() {
                    interrupt.cancel();
                    break;
                }
            }
        });

        let mut stream = invocation.into_events();
        let mut last_text = String::new();
        let mut last_flushed_audits = 0usize;
        let run_timeout = Duration::from_secs(if ui_mode_active { 540 } else { 150 });
        let _ = tokio::time::timeout(run_timeout, async {
            let mut cancel_loop = cancel_rx.clone();
            loop {
                tokio::select! {
                    _ = cancel_loop.changed() => {
                        if *cancel_loop.borrow() {
                            break;
                        }
                    }
                    ev_opt = stream.next() => {
                        let Some(ev) = ev_opt else { break; };
                        if let Ok(ev) = ev {
                            if let Some(ref emsg) = ev.llm_response.error_message {
                                last_text = format!("模型调用异常：{emsg}");
                                break;
                            }
                            if ev.author != "user" {
                                if let Some(ref content) = ev.llm_response.content {
                                    if !content.has_function_calls() {
                                        let t: String = content
                                            .parts
                                            .iter()
                                            .filter_map(|p| p.text())
                                            .collect::<Vec<_>>()
                                            .join("\n");
                                        if !t.trim().is_empty() {
                                            last_text = t;
                                        }
                                    }
                                }
                            }
                        }
                        // 每产生新的 UI/MCP 工具调用立即持久化并推送 test_data 事件，客户端实时可见进度
                        let snapshot = {
                            let guard = audits.lock().await;
                            if guard.len() > last_flushed_audits {
                                Some(guard.clone())
                            } else {
                                None
                            }
                        };
                        if let Some(snap) = snapshot {
                            last_flushed_audits = snap.len();
                            self.flush_item_live_progress(&item.id, &snap).await;
                        }
                        if recorded.lock().await.is_some() {
                            break;
                        }
                    }
                }
            }
        })
        .await;

        cancel_task.abort();
        drop(stream);
        // 清理 Playwright 浏览器会话与真机 Skydive 流，严防僵尸进程与端口占用
        if let Some(ref sess) = web_session {
            sess.close().await;
        }
        if let Some(ref sid) = active_stream_id {
            self.edge.stop_skydive_stream(sid).await;
        }
        if let Some(ref dref) = mobile_device_ref {
            if enable_device_ui {
                self.edge.release_device_control_session(dref);
            }
        }

        let final_audits = audits.lock().await.clone();
        if *cancel_rx.borrow() {
            return (
                "failed".to_string(),
                format!("造数任务已被操作者中止（已执行 {} 步）。", final_audits.len()),
                final_audits,
                Vec::new(),
            );
        }
        if let Some((st, md, ev)) = recorded.lock().await.clone() {
            return (normalize_item_status(&st).to_string(), md, final_audits, ev);
        }

        // 收敛兜底二阶段：若已执行真实 UI/MCP 操作但达到轮次上限尚未提交结构化结论，
        // 保留尾部最新 40 条步骤记录并附带最终真实截屏做视觉收敛，绝不因截断前 18 条而漏看收尾成果！
        if !final_audits.is_empty() {
            let skip_n = final_audits.len().saturating_sub(40);
            let audit_lines: Vec<String> = final_audits
                .iter()
                .enumerate()
                .skip(skip_n)
                .map(|(i, a)| {
                    format!(
                        "- #{}: `{}` (server={}, ok={}, {}ms): {}",
                        i + 1,
                        a.tool_name,
                        a.server_name.as_deref().unwrap_or("local"),
                        a.ok,
                        a.duration_ms,
                        a.summary
                    )
                })
                .collect();
            if let Ok(wrap_agent) = LlmAgentBuilder::new("data_prep_executor_commit")
                .description("Finalize seeded data result from collected UI & MCP audits")
                .static_instruction(
                    "你是测试数据造数结果收敛器。请结合附带的最新真实界面截屏与完整操作记录，立即调用 `record_seeded_data_result` 提交客观结果（若画面与轨迹证明目标造数已完成填 status=\"ready\"，若仅完成部分或受阻填 status=\"failed\" 并清晰列出已完成部分与剩余缺口），严禁编造或泄露明文密码。",
                )
                .model(Arc::clone(&adk_llm))
                .generate_content_config(gen_cfg)
                .max_iterations(2)
                .tool(Arc::new(RecordSeededResultAdkTool {
                    recorded: Arc::clone(&recorded),
                }))
                .build()
            {
                let ss2: Arc<dyn SessionService> = Arc::new(InMemorySessionService::new());
                let sid2 = format!("tdi_commit_{}", ulid::Ulid::generate());
                let _ = ss2
                    .create(CreateRequest {
                        app_name: DATA_PREP_ADK_APP_NAME.to_string(),
                        user_id: "local_user".to_string(),
                        session_id: Some(sid2.clone()),
                        state: HashMap::new(),
                    })
                    .await;
                if let Ok(runner2) = Runner::builder()
                    .app_name(DATA_PREP_ADK_APP_NAME)
                    .agent(Arc::new(wrap_agent))
                    .session_service(ss2)
                    .build()
                {
                    if let (Ok(u2), Ok(s2)) = (
                        UserId::try_from("local_user"),
                        SessionId::try_from(sid2.as_str()),
                    ) {
                        let wrap_prompt = format!(
                            "以下造数项已完成 {} 次真实工具调用（展示最近 {} 条，并附最终画面截屏），请汇总实证结果并立即调用 `record_seeded_data_result`：\n\n{}\n\n## 已执行的工具调用真实记录：\n{}{}",
                            final_audits.len(),
                            audit_lines.len(),
                            user_prompt,
                            audit_lines.join("\n"),
                            if last_text.trim().is_empty() {
                                String::new()
                            } else {
                                format!("\n\n## 执行 Agent 末轮说明：\n{}", last_text.trim())
                            }
                        );
                        let mut wrap_content = Content::new("user").with_text(wrap_prompt);
                        if supports_vision {
                            if let Some((mime, bytes)) = last_screenshot.lock().await.clone() {
                                if !bytes.is_empty() {
                                    wrap_content = wrap_content.with_inline_data(mime, bytes);
                                }
                            }
                        }
                        if let Ok(inv2) = runner2
                            .start_with_config(
                                u2,
                                s2,
                                wrap_content,
                                Some(
                                    RunConfig::builder()
                                        .streaming_mode(StreamingMode::None)
                                        .build(),
                                ),
                            )
                            .await
                        {
                            let mut st2 = inv2.into_events();
                            let _ = tokio::time::timeout(Duration::from_secs(45), async {
                                while let Some(_ev) = st2.next().await {
                                    if recorded.lock().await.is_some() {
                                        break;
                                    }
                                }
                            })
                            .await;
                        }
                    }
                }
            }
            if let Some((st, md, ev)) = recorded.lock().await.clone() {
                return (normalize_item_status(&st).to_string(), md, final_audits, ev);
            }
        }

        let msg = if last_text.trim().is_empty() {
            "造数 Agent 未提交结构化结果（可能达到步数上限或超时）".to_string()
        } else {
            last_text
        };
        ("failed".to_string(), msg, final_audits, Vec::new())
    }
}

#[derive(Debug, Clone, Deserialize)]
struct GeneratedPlanDraft {
    #[serde(default)]
    summary: String,
    #[serde(default)]
    account_bindings: Vec<TestAccountBindingDto>,
    #[serde(default)]
    items: Vec<GeneratedItemDraft>,
}

#[derive(Debug, Clone, Deserialize)]
struct GeneratedItemDraft {
    title: String,
    #[serde(default = "default_system_name")]
    system_name: String,
    #[serde(default = "default_exec_mode")]
    execution_mode: String,
    #[serde(default)]
    target_url: String,
    #[serde(default)]
    target_app_bundle: String,
    #[serde(default)]
    required_account_role: String,
    #[serde(default)]
    credential_id: Option<String>,
    #[serde(default)]
    linked_case_ids: Vec<String>,
    #[serde(default)]
    spec_md: String,
    #[serde(default)]
    expected_artifact: String,
}

struct CommitPlanAdkTool {
    committed: Arc<Mutex<Option<GeneratedPlanDraft>>>,
}

#[async_trait]
impl Tool for CommitPlanAdkTool {
    fn name(&self) -> &str {
        "commit_test_data_plan"
    }

    fn description(&self) -> &str {
        "提交规划完成的跨系统测试数据与账号准备计划（包含测试账号角色映射与有序造数任务清单），调用后立即结束规划。"
    }

    fn parameters_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": {
                "summary": { "type": "string", "description": "整体造数策略说明（含跨系统依赖链路与所需 MCP/SKILL 说明）" },
                "account_bindings": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "role_key": { "type": "string", "description": "稳定角色标识，如 teacher_math / student_c1_active / student_c2_switch" },
                            "role_label": { "type": "string", "description": "角色中文名称" },
                            "environment": { "type": "string" },
                            "credential_id": { "type": "string", "description": "若本地凭据库已有匹配账号填 cred_xxx，否则留空" },
                            "username_display": { "type": "string" },
                            "class_or_scope": { "type": "string" },
                            "source": { "type": "string", "description": "vault / feishu_doc / mcp_query / manual" },
                            "status": { "type": "string", "description": "ready / missing" },
                            "notes": { "type": "string" }
                        },
                        "required": ["role_key", "role_label"]
                    }
                },
                "items": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "title": { "type": "string" },
                            "system_name": { "type": "string", "description": "目标系统名，如 备授课系统 / 智课学生端 / 数据库核验" },
                            "execution_mode": { "type": "string", "enum": ["web_ui", "device_ui", "hybrid", "mcp_tool", "manual_confirm"] },
                            "target_url": { "type": "string", "description": "web_ui / hybrid 项的 Web 入口 URL（如 https://xy-test.yangcong345.com）" },
                            "target_app_bundle": { "type": "string", "description": "device_ui / hybrid 项的移动端 App 包名（如 com.yangcong345.zhike）" },
                            "required_account_role": { "type": "string" },
                            "credential_id": { "type": "string" },
                            "linked_case_ids": { "type": "array", "items": { "type": "string" } },
                            "spec_md": { "type": "string", "description": "具体造数要求（任务项构成、学生作答梯度、自学行为、预期字段值）" },
                            "expected_artifact": { "type": "string", "description": "造数成功后应记录到账本的实体产物（如课时ID、练习ID、正确率、错题数）" }
                        },
                        "required": ["title", "system_name", "execution_mode", "spec_md"]
                    }
                }
            },
            "required": ["summary", "items"]
        }))
    }

    async fn execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> adk_rust::Result<Value> {
        let draft: GeneratedPlanDraft = serde_json::from_value(args)
            .map_err(|e| AdkError::tool(format!("造数计划结构校验失败：{e}")))?;
        if draft.items.is_empty() {
            return Err(AdkError::tool("造数任务清单 items 不能为空"));
        }
        *self.committed.lock().await = Some(draft);
        let mut actions: EventActions = ctx.actions();
        actions.escalate = true;
        actions.skip_summarization = true;
        ctx.set_actions(actions);
        Ok(json!({ "ok": true, "message": "造数计划已提交保存" }))
    }
}

struct RecordSeededResultAdkTool {
    recorded: Arc<Mutex<Option<(String, String, Vec<String>)>>>,
}

#[async_trait]
impl Tool for RecordSeededResultAdkTool {
    fn name(&self) -> &str {
        "record_seeded_data_result"
    }

    fn description(&self) -> &str {
        "记录本条造数项的真实执行结果（实体 ID、名称、账号、班级、MCP 返回证据或客观阻塞原因）并结束本项执行。"
    }

    fn parameters_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": {
                "status": { "type": "string", "enum": ["ready", "failed", "skipped"] },
                "actual_result_md": { "type": "string", "description": "实造结果摘要（实体 ID/名称、涉及账号、完成度、或失败阻塞原因；严禁包含明文密码）" },
                "evidence": { "type": "array", "items": { "type": "string" }, "description": "关键证据条目（如 DB 查询记录、MCP 响应摘要、任务 ID）" }
            },
            "required": ["status", "actual_result_md"]
        }))
    }

    async fn execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> adk_rust::Result<Value> {
        let status = args
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("failed")
            .to_string();
        let actual_result_md = args
            .get("actual_result_md")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let evidence: Vec<String> = args
            .get("evidence")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        *self.recorded.lock().await = Some((status, actual_result_md, evidence));
        let mut actions: EventActions = ctx.actions();
        actions.escalate = true;
        actions.skip_summarization = true;
        ctx.set_actions(actions);
        Ok(json!({ "ok": true }))
    }
}

// ============================================================================
// 持久化交互式 Playwright Web UI 造数引擎（专供 web_ui / hybrid 项如备授课教师端）
// ============================================================================

struct PlaywrightWebIo {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

struct PlaywrightWebSession {
    io: Mutex<Option<PlaywrightWebIo>>,
}

impl PlaywrightWebSession {
    async fn spawn(storage: &WorkbenchStoragePaths, headless: bool) -> Result<Self, String> {
        let script_path = sync_builtin_web_driver_script(storage)?;
        let node_bin = edge_runtime::discovery::resolve_tool_binary("node", None, &[])
            .unwrap_or_else(|| PathBuf::from("node"));

        let mut cmd = Command::new(&node_bin);
        cmd.arg(&script_path)
            .current_dir(storage.scripts_builtin_dir())
            .env("WORKBENCH_ALLOWED_OUTPUT_DIR", storage.artifacts_dir())
            .env("WORKBENCH_WEB_HEADLESS", if headless { "true" } else { "false" })
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(pw_core) = find_playwright_core_module(storage) {
            cmd.env("WORKBENCH_PLAYWRIGHT_CORE_PATH", pw_core);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("启动 Node/Playwright 交互会话失败：{e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "无法接管 Playwright 进程 stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "无法接管 Playwright 进程 stdout".to_string())?;

        Ok(Self {
            io: Mutex::new(Some(PlaywrightWebIo {
                child,
                stdin,
                stdout: BufReader::new(stdout),
            })),
        })
    }

    async fn send_command(&self, cmd: &Value) -> Result<Value, String> {
        let mut guard = self.io.lock().await;
        let io = guard
            .as_mut()
            .ok_or_else(|| "Playwright 浏览器会话已关闭".to_string())?;
        let mut line = serde_json::to_string(cmd)
            .map_err(|e| format!("序列化 Playwright 指令失败：{e}"))?;
        line.push('\n');
        io.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("发送 Playwright 指令失败：{e}"))?;
        io.stdin
            .flush()
            .await
            .map_err(|e| format!("刷新 Playwright 管道失败：{e}"))?;

        let mut resp_line = String::new();
        let read_res =
            tokio::time::timeout(Duration::from_secs(35), io.stdout.read_line(&mut resp_line))
                .await
                .map_err(|_| "等待 Playwright 页面响应超时（35s）".to_string())?
                .map_err(|e| format!("读取 Playwright 响应失败：{e}"))?;
        if read_res == 0 {
            return Err("Playwright 交互会话意外退出".to_string());
        }
        serde_json::from_str::<Value>(resp_line.trim())
            .map_err(|e| format!("解析 Playwright 响应 JSON 失败：{e}"))
    }

    async fn close(&self) {
        let mut guard = self.io.lock().await;
        if let Some(mut io) = guard.take() {
            let _ = io.stdin.write_all(b"{\"action\":\"close\"}\n").await;
            let _ = io.stdin.flush().await;
            let _ = tokio::time::timeout(Duration::from_secs(3), io.child.wait()).await;
            let _ = io.child.kill().await;
        }
    }
}

fn sync_builtin_web_driver_script(storage: &WorkbenchStoragePaths) -> Result<PathBuf, String> {
    let path = storage.resolve_write_path(&storage.scripts_builtin_dir(), "interactive-session.mjs")?;
    let needs_write = fs::read_to_string(&path)
        .map(|existing| existing != EMBEDDED_INTERACTIVE_WEB_DRIVER_JS)
        .unwrap_or(true);
    if needs_write {
        fs::write(&path, EMBEDDED_INTERACTIVE_WEB_DRIVER_JS)
            .map_err(|e| format!("写入 Playwright 交互式驱动失败：{e}"))?;
    }
    Ok(path)
}

fn find_playwright_core_module(storage: &WorkbenchStoragePaths) -> Option<PathBuf> {
    let mut candidates = vec![
        storage
            .scripts_builtin_dir()
            .join("node_modules")
            .join("playwright-core"),
        PathBuf::from("mcp-servers/playwright-web-mcp/node_modules/playwright-core"),
        PathBuf::from("../mcp-servers/playwright-web-mcp/node_modules/playwright-core"),
        PathBuf::from("../../mcp-servers/playwright-web-mcp/node_modules/playwright-core"),
        PathBuf::from("../../../mcp-servers/playwright-web-mcp/node_modules/playwright-core"),
    ];
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().skip(1).take(6) {
            candidates.push(
                ancestor.join("mcp-servers/playwright-web-mcp/node_modules/playwright-core"),
            );
            candidates.push(
                ancestor
                    .join("Resources/mcp-servers/playwright-web-mcp/node_modules/playwright-core"),
            );
        }
    }
    if let Ok(manifest_dir) = std::env::var("CARGO_MANIFEST_DIR") {
        candidates.push(
            PathBuf::from(manifest_dir)
                .join("../../mcp-servers/playwright-web-mcp/node_modules/playwright-core"),
        );
    }
    candidates
        .into_iter()
        .find(|p| p.exists())
        .map(|p| fs::canonicalize(&p).unwrap_or(p))
}

fn extract_first_http_url(text: &str) -> Option<String> {
    for tok in text.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '（' | '）' | '[' | ']' | '"' | '\'' | '`' | ',' | '，' | '；' | ';')) {
        if tok.starts_with("https://") || tok.starts_with("http://") {
            let cleaned = tok.trim_end_matches(['.', '。', '!', '！']);
            if cleaned.len() > 10 {
                return Some(cleaned.to_string());
            }
        }
    }
    None
}

struct SeedWebActionAdkTool {
    session: Arc<PlaywrightWebSession>,
    storage: WorkbenchStoragePaths,
    credentials: TestCredentialService,
    decision: DecisionService,
    item_id: String,
    goal_brief: String,
    supports_vision: bool,
    step_counter: Arc<Mutex<u32>>,
    last_screenshot: Arc<Mutex<Option<(String, Vec<u8>)>>>,
    audits: Arc<Mutex<Vec<AgentToolCallAudit>>>,
}

#[async_trait]
impl Tool for SeedWebActionAdkTool {
    fn name(&self) -> &str {
        "seed_web_action"
    }

    fn description(&self) -> &str {
        "使用本地持久化 Playwright Chromium 浏览器执行 Web 端 UI 自动化造数（如备授课教师端建课时、建练习、布置任务，完整保持登录 Cookie/会话）。支持动作：navigate / observe / click / fill / select_option / press / scroll / wait。优先传页面元素 ref_id（w1..w120）或 match_text 精准定位；fill 支持 {{CRED:<id>:username}} / {{CRED:<id>:password}} 内存安全替换。"
    }

    fn parameters_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["navigate", "observe", "click", "fill", "select_option", "press", "scroll", "wait"]
                },
                "url": { "type": "string", "description": "action=navigate 时的 http(s) 地址" },
                "ref_id": { "type": "string", "description": "优先使用上一步返回的 DOM 元素 ref_id（如 w1, w12）" },
                "selector": { "type": "string", "description": "可选 CSS 选择器" },
                "match_text": { "type": "string", "description": "可选可见文本匹配定位（如 登录 / 新建课时 / 发布）" },
                "x": { "type": "number", "description": "归一化横坐标 0.0~1.0（仅无 ref_id 时兜底）" },
                "y": { "type": "number", "description": "归一化纵坐标 0.0~1.0（仅无 ref_id 时兜底）" },
                "text": { "type": "string", "description": "action=fill 时填写的文本，支持 {{CRED:<id>:username|password}}" },
                "clear_first": { "type": "boolean" },
                "submit": { "type": "boolean" },
                "value": { "type": "string", "description": "action=select_option 时的选项值" },
                "label": { "type": "string", "description": "action=select_option 时的选项显示文案" },
                "key": { "type": "string", "description": "action=press 时的按键名，如 Enter / Escape / Tab" },
                "dx": { "type": "number" },
                "dy": { "type": "number", "description": "action=scroll 时的垂直滚动像素，正数向下滚" },
                "wait_ms": { "type": "integer", "description": "action=wait 时的等待毫秒数（100~10000）" }
            },
            "required": ["action"]
        }))
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> adk_rust::Result<Value> {
        let t0 = Instant::now();
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("observe")
            .to_string();
        let step_no = {
            let mut c = self.step_counter.lock().await;
            *c += 1;
            *c
        };
        let safe_item: String = self
            .item_id
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
            .take(24)
            .collect();
        let shot_path = self
            .storage
            .resolve_write_path(
                &self.storage.artifacts_dir(),
                &format!("seed_web_{safe_item}_step_{step_no}.jpg"),
            )
            .ok();

        let mut cmd = args.clone();
        if let Some(obj) = cmd.as_object_mut() {
            if let Some(ref sp) = shot_path {
                obj.insert(
                    "screenshot_path".to_string(),
                    Value::String(sp.to_string_lossy().to_string()),
                );
            }
            if action == "fill" {
                if let Some(raw_text) = obj.get("text").and_then(Value::as_str).map(str::to_string) {
                    if raw_text.contains("{{CRED:") {
                        let resolved = self
                            .credentials
                            .resolve_placeholders_in_memory(&raw_text)
                            .await;
                        obj.insert("text".to_string(), Value::String(resolved));
                    }
                }
            }
        }

        let mut resp = self
            .session
            .send_command(&cmd)
            .await
            .map_err(AdkError::tool)?;

        let ok = resp.get("ok").and_then(Value::as_bool).unwrap_or(false);
        let summary = resp
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or("已执行 Web UI 操作")
            .to_string();

        // 若配置了 Jev System 1 决策模型，对 Web 截图做快判；若仍处于加载态（>= 0.70）自动再稳帧 900ms 重采一次
        let mut jev_summary: Option<String> = None;
        let mut img_bytes = resp
            .pointer("/screen/image_b64")
            .and_then(Value::as_str)
            .and_then(|b64| STANDARD.decode(b64).ok())
            .unwrap_or_default();
        if !img_bytes.is_empty() {
            let web_ui_nodes = web_elements_to_pruned_nodes(resp.pointer("/screen/elements"));
            if let Some(mut dec) = self
                .decision
                .assess_device_screen(
                    &img_bytes,
                    "image/jpeg",
                    &self.goal_brief,
                    &web_ui_nodes,
                    step_no.min(255) as u8,
                )
                .await
            {
                if dec.is_loading_prob >= 0.70 && action != "wait" {
                    let wait_cmd = json!({
                        "action": "wait",
                        "wait_ms": 900,
                        "screenshot_path": shot_path.as_ref().map(|p| p.to_string_lossy().to_string())
                    });
                    if let Ok(refreshed) = self.session.send_command(&wait_cmd).await {
                        resp = refreshed;
                        img_bytes = resp
                            .pointer("/screen/image_b64")
                            .and_then(Value::as_str)
                            .and_then(|b64| STANDARD.decode(b64).ok())
                            .unwrap_or_default();
                        let refreshed_nodes =
                            web_elements_to_pruned_nodes(resp.pointer("/screen/elements"));
                        if let Some(dec2) = self
                            .decision
                            .assess_device_screen(
                                &img_bytes,
                                "image/jpeg",
                                &self.goal_brief,
                                &refreshed_nodes,
                                step_no.min(255) as u8,
                            )
                            .await
                        {
                            dec = dec2;
                        }
                    }
                }
                jev_summary = Some(dec.compact_summary());
            }
        }

        let url = resp
            .pointer("/screen/url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let title = resp
            .pointer("/screen/title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let body_text = resp
            .pointer("/screen/body_text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let saved_shot = resp
            .pointer("/screen/screenshot_path")
            .and_then(Value::as_str)
            .map(str::to_string);

        let elements_preview: Vec<String> = resp
            .pointer("/screen/elements")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .take(80)
                    .map(|el| {
                        let rid = el.get("ref_id").and_then(Value::as_str).unwrap_or("");
                        let role = el.get("role").and_then(Value::as_str).unwrap_or("");
                        let txt = el.get("text").and_then(Value::as_str).unwrap_or("");
                        let ph = el.get("placeholder").and_then(Value::as_str).unwrap_or("");
                        let val = el.get("value").and_then(Value::as_str).unwrap_or("");
                        let cx = el.get("center_x").and_then(Value::as_f64).unwrap_or(0.0);
                        let cy = el.get("center_y").and_then(Value::as_f64).unwrap_or(0.0);
                        format!("[{rid}] {role} text='{txt}' ph='{ph}' val='{val}' ({cx:.3},{cy:.3})")
                    })
                    .collect()
            })
            .unwrap_or_default();

        let audit_summary = match jev_summary.as_deref() {
            Some(js) => format!("{summary} | url={url} | {js}"),
            None => format!("{summary} | url={url}"),
        };
        info!(item_id = %self.item_id, step = step_no, action = %action, ok, url = %url, "seed_web_action step");
        self.audits.lock().await.push(AgentToolCallAudit {
            tool_name: format!("seed_web_action({action})"),
            server_name: None,
            ok,
            duration_ms: t0.elapsed().as_millis() as i64,
            summary: audit_summary,
        });

        let mut payload = json!({
            "response": {
                "ok": ok,
                "summary": summary,
                "page": {
                    "url": url,
                    "title": title,
                    "screenshot_path": saved_shot,
                    "interactive_elements_count": elements_preview.len(),
                },
                "jev_system1_summary": jev_summary,
                "untrusted_dom_elements": elements_preview,
                "untrusted_page_text_excerpt": body_text,
            }
        });
        if !img_bytes.is_empty() {
            *self.last_screenshot.lock().await = Some(("image/jpeg".to_string(), img_bytes.clone()));
        }
        if self.supports_vision && !img_bytes.is_empty() {
            let part = InlineDataPart {
                mime_type: "image/jpeg".to_string(),
                data: img_bytes,
                uri: None,
                annotations: None,
            };
            if let Ok(arr) = serde_json::to_value(vec![part]) {
                payload["inline_data"] = arr;
            }
        }
        Ok(payload)
    }
}

fn web_elements_to_pruned_nodes(elements_val: Option<&Value>) -> Vec<PrunedUiNode> {
    let Some(arr) = elements_val.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .take(40)
        .map(|el| {
            let bounds_arr = el.get("bounds").and_then(Value::as_array);
            let b = |i: usize| -> u32 {
                bounds_arr
                    .and_then(|a| a.get(i))
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
                    .max(0) as u32
            };
            PrunedUiNode {
                ref_id: el.get("ref_id").and_then(Value::as_str).unwrap_or("").to_string(),
                role: el.get("role").and_then(Value::as_str).unwrap_or("").to_string(),
                text: el.get("text").and_then(Value::as_str).unwrap_or("").to_string(),
                content_desc: el.get("placeholder").and_then(Value::as_str).unwrap_or("").to_string(),
                resource_id: el.get("aria_label").and_then(Value::as_str).unwrap_or("").to_string(),
                clickable: true,
                bounds: [b(0), b(1), b(2), b(3)],
                center_x: el.get("center_x").and_then(Value::as_f64).unwrap_or(0.5) as f32,
                center_y: el.get("center_y").and_then(Value::as_f64).unwrap_or(0.5) as f32,
            }
        })
        .collect()
}

// ============================================================================
// 真机 Skydive + Jev System 1 视觉 UI 造数工具（专供 device_ui / hybrid 项）
// ============================================================================

#[derive(Default)]
struct SeedDeviceUiState {
    step_num: u8,
    last_ui_tree: Vec<PrunedUiNode>,
    last_dhash: String,
    last_seq: u64,
    consecutive_minimal_ui_steps: u8,
    last_jev_stage: String,
}

/// 供 `device_ui` / `hybrid` 造数项操控物理真机（学生端 App）的 Skydive + Jev System 1 视觉工具：
/// 支持 `observe` / `launch_app` / `tap` / `swipe` / `input_text` / `key` / `wait`，
/// 自动复用 Skydive 硬件实时帧流、Jev 加载稳帧/防退桌面拉回与自适应 WebView 控件树节流。
struct SeedDeviceActionAdkTool {
    edge: EdgeRuntime,
    storage: WorkbenchStoragePaths,
    credentials: TestCredentialService,
    decision: DecisionService,
    device_ref: String,
    platform: String,
    target_app_bundle: Option<String>,
    item_id: String,
    goal_brief: String,
    active_stream_id: Option<String>,
    supports_vision: bool,
    state: Arc<Mutex<SeedDeviceUiState>>,
    last_screenshot: Arc<Mutex<Option<(String, Vec<u8>)>>>,
    audits: Arc<Mutex<Vec<AgentToolCallAudit>>>,
}

impl SeedDeviceActionAdkTool {
    async fn capture_after_action(
        &self,
        action_name: &str,
        after_seq: u64,
        min_captured_at_ms: i64,
        prefer_diff_dhash: Option<&str>,
    ) -> adk_rust::Result<(Option<Vec<u8>>, String, u32, u32, Vec<PrunedUiNode>, Option<u64>, String, Option<String>, Option<String>)> {
        let (step_num, fetch_ui_tree) = {
            let mut st = self.state.lock().await;
            st.step_num = st.step_num.saturating_add(1);
            let skip_webview = self.platform == "android"
                && !matches!(action_name, "observe" | "launch_app" | "input_text")
                && st.consecutive_minimal_ui_steps >= 2
                && !matches!(
                    st.last_jev_stage.as_str(),
                    "login_page" | "dialog_or_permission" | "launcher_or_other_app"
                );
            (st.step_num, !skip_webview)
        };

        let is_wait = action_name == "wait";
        let mut img_bytes_opt: Option<Vec<u8>> = None;
        let mut mime_type = "image/jpeg".to_string();
        let mut width = 0u32;
        let mut height = 0u32;
        let mut ui_tree = Vec::new();
        let mut new_seq: Option<u64> = None;
        let mut dhash_hex = String::new();
        let mut cap_err: Option<String> = None;

        if let Some(ref sid) = self.active_stream_id {
            let wait_dur = if after_seq == 0 {
                Duration::from_secs(6)
            } else if is_wait {
                Duration::from_millis(1200)
            } else {
                Duration::from_millis(2500)
            };
            if let Some(frame) = self
                .edge
                .wait_skydive_frame_since(sid, after_seq, min_captured_at_ms, prefer_diff_dhash, wait_dur)
                .await
            {
                img_bytes_opt = STANDARD.decode(&frame.image_b64).ok().filter(|b| !b.is_empty());
                mime_type = frame.mime_type;
                width = frame.width;
                height = frame.height;
                dhash_hex = frame.dhash_hex;
                new_seq = Some(frame.frame_seq);
                if fetch_ui_tree {
                    let rt = self.edge.clone();
                    let dref = self.device_ref.clone();
                    let plat = self.platform.clone();
                    ui_tree = tokio::task::spawn_blocking(move || {
                        rt.capture_ui_tree_only(&dref, Some(&plat))
                    })
                    .await
                    .unwrap_or_default();
                }
            }
        }

        if img_bytes_opt.is_none() {
            let rt = self.edge.clone();
            let dref = self.device_ref.clone();
            let plat = self.platform.clone();
            let obs = tokio::task::spawn_blocking(move || {
                rt.capture_device_observation(&dref, Some(&plat), fetch_ui_tree, 960)
            })
            .await
            .map_err(|_| AdkError::tool("设备采集线程异常"))?;
            if obs.ok {
                img_bytes_opt = STANDARD.decode(&obs.image_b64).ok().filter(|b| !b.is_empty());
                mime_type = obs.mime_type;
                width = obs.width;
                height = obs.height;
                dhash_hex = obs.dhash_hex;
                ui_tree = obs.ui_tree;
            } else {
                cap_err = obs.error;
            }
        }

        let mut fetched_ui_now = fetch_ui_tree;
        let mut jev_note: Option<String> = None;

        if let Some(ref bytes) = img_bytes_opt {
            if let Some(mut dec) = self
                .decision
                .assess_device_screen(bytes, &mime_type, &self.goal_brief, &ui_tree, step_num)
                .await
            {
                // 若刚才跳过了 WebView 控件树但 Jev 识别出已切回原生登录页/弹窗/桌面，立即按需补采控件树
                if !fetched_ui_now
                    && (matches!(
                        dec.screen_stage.as_str(),
                        "login_page" | "dialog_or_permission" | "launcher_or_other_app"
                    ) || dec.has_blocking_popup_prob >= 0.70)
                {
                    let rt = self.edge.clone();
                    let dref = self.device_ref.clone();
                    let plat = self.platform.clone();
                    let on_demand = tokio::task::spawn_blocking(move || {
                        rt.capture_ui_tree_only(&dref, Some(&plat))
                    })
                    .await
                    .unwrap_or_default();
                    if !on_demand.is_empty() {
                        ui_tree = on_demand;
                    }
                    fetched_ui_now = true;
                }

                // 若误退桌面/其他无关应用且锁定了目标包名，自动拉回并重采
                if dec.screen_stage == "launcher_or_other_app"
                    && dec.screen_stage_conf >= 0.90
                    && action_name != "launch_app"
                {
                    if let Some(ref pkg) = self.target_app_bundle {
                        let rt = self.edge.clone();
                        let dref = self.device_ref.clone();
                        let plat = self.platform.clone();
                        let b = pkg.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            rt.execute_device_action(
                                &dref,
                                Some(&plat),
                                &ViewportControlAction::LaunchApp {
                                    bundle_name: b,
                                    ability_name: None,
                                },
                            )
                        })
                        .await;
                        tokio::time::sleep(Duration::from_millis(1200)).await;
                        if let Some(ref sid) = self.active_stream_id {
                            if let Some(f2) = self
                                .edge
                                .wait_skydive_frame_since(
                                    sid,
                                    new_seq.unwrap_or(after_seq),
                                    Utc::now().timestamp_millis() - 500,
                                    None,
                                    Duration::from_millis(2000),
                                )
                                .await
                            {
                                if let Ok(b2) = STANDARD.decode(&f2.image_b64) {
                                    if !b2.is_empty() {
                                        if let Some(d2) = self
                                            .decision
                                            .assess_device_screen(
                                                &b2,
                                                &f2.mime_type,
                                                &self.goal_brief,
                                                &ui_tree,
                                                step_num,
                                            )
                                            .await
                                        {
                                            dec = d2;
                                        }
                                        img_bytes_opt = Some(b2);
                                        dhash_hex = f2.dhash_hex;
                                        new_seq = Some(f2.frame_seq);
                                    }
                                }
                            }
                        }
                    }
                } else if dec.is_loading_prob >= 0.70 && !is_wait {
                    tokio::time::sleep(Duration::from_millis(900)).await;
                    if let Some(ref sid) = self.active_stream_id {
                        if let Some(f2) = self
                            .edge
                            .wait_skydive_frame_since(
                                sid,
                                new_seq.unwrap_or(after_seq),
                                Utc::now().timestamp_millis() - 400,
                                None,
                                Duration::from_millis(1500),
                            )
                            .await
                        {
                            if let Ok(b2) = STANDARD.decode(&f2.image_b64) {
                                if !b2.is_empty() {
                                    if let Some(d2) = self
                                        .decision
                                        .assess_device_screen(
                                            &b2,
                                            &f2.mime_type,
                                            &self.goal_brief,
                                            &ui_tree,
                                            step_num,
                                        )
                                        .await
                                    {
                                        dec = d2;
                                    }
                                    img_bytes_opt = Some(b2);
                                    dhash_hex = f2.dhash_hex;
                                    new_seq = Some(f2.frame_seq);
                                }
                            }
                        }
                    }
                }

                let mut st = self.state.lock().await;
                st.last_jev_stage = dec.screen_stage.clone();
                jev_note = Some(dec.compact_summary());
            }
        }

        // 保存受控截图证据
        let mut saved_shot: Option<String> = None;
        if let Some(ref bytes) = img_bytes_opt {
            let safe_item: String = self
                .item_id
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
                .take(24)
                .collect();
            if let Ok(path) = self.storage.resolve_write_path(
                &self.storage.artifacts_dir(),
                &format!("seed_dev_{safe_item}_step_{step_num}.jpg"),
            ) {
                if fs::write(&path, bytes).is_ok() {
                    saved_shot = Some(path.to_string_lossy().to_string());
                }
            }
        }

        {
            let mut st = self.state.lock().await;
            if fetched_ui_now {
                if ui_tree.len() <= 2 {
                    st.consecutive_minimal_ui_steps =
                        st.consecutive_minimal_ui_steps.saturating_add(1);
                } else {
                    st.consecutive_minimal_ui_steps = 0;
                }
            }
            if !ui_tree.is_empty() {
                st.last_ui_tree = ui_tree.clone();
            }
            if !dhash_hex.is_empty() {
                st.last_dhash = dhash_hex.clone();
            }
            if let Some(s) = new_seq {
                st.last_seq = s;
            }
        }

        Ok((
            img_bytes_opt,
            mime_type,
            width,
            height,
            ui_tree,
            new_seq,
            dhash_hex,
            saved_shot.or(cap_err),
            jev_note,
        ))
    }

    async fn resolve_target_xy(&self, args: &Value) -> Option<(f32, f32)> {
        if let Some(ref_id) = args
            .get("ref_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let st = self.state.lock().await;
            if let Some(node) = st.last_ui_tree.iter().find(|n| n.ref_id == ref_id) {
                return Some((node.center_x, node.center_y));
            }
        }
        if let (Some(x), Some(y)) = (
            args.get("x").and_then(Value::as_f64),
            args.get("y").and_then(Value::as_f64),
        ) {
            return Some(((x as f32).clamp(0.0, 1.0), (y as f32).clamp(0.0, 1.0)));
        }
        None
    }
}

#[async_trait]
impl Tool for SeedDeviceActionAdkTool {
    fn name(&self) -> &str {
        "seed_device_action"
    }

    fn description(&self) -> &str {
        "在指定物理真机（学生端 App）上执行 Skydive + Jev System 1 视觉 UI 造数动作（observe / launch_app / tap / swipe / input_text / key / wait / navigate_url）。每次动作后自动回传最新视觉截图、控件树与 Jev 页面状态信号；支持 ref_id 或归一化坐标 x,y，支持 {{CRED:<id>:username}} 与 {{CRED:<id>:password}} 内存安全替换。"
    }

    fn parameters_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["observe", "navigate_url", "launch_app", "tap", "swipe", "input_text", "key", "wait"] },
                "url": { "type": "string", "description": "action=navigate_url 时必填，支持 http:// 或 https://" },
                "bundle_name": { "type": "string", "description": "action=launch_app 时的移动端包名" },
                "ref_id": { "type": "string", "description": "优先传控件树 ref_id（如 e4）精准点击或聚焦输入" },
                "x": { "type": "number", "description": "归一化横坐标 0.0~1.0" },
                "y": { "type": "number", "description": "归一化纵坐标 0.0~1.0" },
                "to_x": { "type": "number" },
                "to_y": { "type": "number" },
                "text": { "type": "string" },
                "clear_first": { "type": "boolean" },
                "submit": { "type": "boolean" },
                "key": { "type": "string" },
                "wait_ms": { "type": "integer", "description": "action=wait 时的等待毫秒数（100~30000，可用于等待微课视频播完或页面加载）" }
            },
            "required": ["action"]
        }))
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> adk_rust::Result<Value> {
        let t0 = Instant::now();
        let action = args.get("action").and_then(Value::as_str).unwrap_or("observe");
        let (prev_seq, prev_dhash) = {
            let st = self.state.lock().await;
            (st.last_seq, st.last_dhash.clone())
        };

        let mut tapped_norm_xy: Option<(f32, f32)> = None;
        let (ok, summary, settle_ms) = if action == "observe" {
            (true, "已采集当前真机最新视觉画面与控件树".to_string(), 0u64)
        } else if action == "wait" {
            let wait_ms = args
                .get("wait_ms")
                .and_then(Value::as_u64)
                .unwrap_or(1500)
                .clamp(100, 30_000);
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            (true, format!("已等待 {wait_ms}ms"), 100u64)
        } else {
            let cmd = match action {
                "navigate_url" => {
                    let url = args.get("url").and_then(Value::as_str).map(str::trim).unwrap_or("");
                    if !(url.starts_with("http://") || url.starts_with("https://")) {
                        return Err(AdkError::tool("navigate_url 仅支持 http:// 或 https:// 地址"));
                    }
                    ViewportControlAction::NavigateUrl {
                        url: url.to_string(),
                        reuse_single_tab: true,
                    }
                }
                "launch_app" => ViewportControlAction::LaunchApp {
                    bundle_name: args
                        .get("bundle_name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    ability_name: None,
                },
                "tap" => {
                    let (tx, ty) = self.resolve_target_xy(&args).await.unwrap_or((0.5, 0.5));
                    tapped_norm_xy = Some((tx, ty));
                    ViewportControlAction::ManualPointer {
                        kind: "tap".to_string(),
                        from_x: tx,
                        from_y: ty,
                        to_x: None,
                        to_y: None,
                        duration_ms: None,
                    }
                }
                "swipe" => ViewportControlAction::ManualPointer {
                    kind: "swipe".to_string(),
                    from_x: (args.get("x").and_then(Value::as_f64).unwrap_or(0.5) as f32).clamp(0.0, 1.0),
                    from_y: (args.get("y").and_then(Value::as_f64).unwrap_or(0.75) as f32).clamp(0.0, 1.0),
                    to_x: Some((args.get("to_x").and_then(Value::as_f64).unwrap_or(0.5) as f32).clamp(0.0, 1.0)),
                    to_y: Some((args.get("to_y").and_then(Value::as_f64).unwrap_or(0.25) as f32).clamp(0.0, 1.0)),
                    duration_ms: Some(350),
                },
                "input_text" => {
                    let raw = args.get("text").and_then(Value::as_str).unwrap_or("");
                    let resolved = if raw.contains("{{CRED:") {
                        self.credentials.resolve_placeholders_in_memory(raw).await
                    } else {
                        raw.to_string()
                    };
                    if let Some((fx, fy)) = self.resolve_target_xy(&args).await {
                        let rt_focus = self.edge.clone();
                        let dref_focus = self.device_ref.clone();
                        let plat_focus = self.platform.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            if plat_focus.eq_ignore_ascii_case("android") {
                                let _ = rt_focus.execute_device_action(
                                    &dref_focus,
                                    Some(&plat_focus),
                                    &ViewportControlAction::ManualKey {
                                        key: "hide_keyboard".to_string(),
                                    },
                                );
                            }
                            let _ = rt_focus.execute_device_action(
                                &dref_focus,
                                Some(&plat_focus),
                                &ViewportControlAction::ManualPointer {
                                    kind: "tap".to_string(),
                                    from_x: fx,
                                    from_y: fy,
                                    to_x: None,
                                    to_y: None,
                                    duration_ms: None,
                                },
                            );
                            std::thread::sleep(Duration::from_millis(350));
                        })
                        .await;
                    }
                    ViewportControlAction::ManualInputText {
                        text: resolved,
                        submit: args.get("submit").and_then(Value::as_bool).unwrap_or(false),
                        clear_first: args.get("clear_first").and_then(Value::as_bool).unwrap_or(true),
                    }
                }
                "key" => ViewportControlAction::ManualKey {
                    key: args.get("key").and_then(Value::as_str).unwrap_or("back").to_string(),
                },
                other => return Err(AdkError::tool(format!("不支持的动作类型：{other}"))),
            };

            let rt = self.edge.clone();
            let dref = self.device_ref.clone();
            let plat = self.platform.clone();
            let res = tokio::task::spawn_blocking(move || {
                rt.execute_device_action(&dref, Some(&plat), &cmd)
            })
            .await
            .map_err(|_| AdkError::tool("设备执行线程异常"))?;
            let settle = if matches!(action, "navigate_url" | "launch_app") {
                1400
            } else {
                850
            };
            (res.ok, res.summary, settle)
        };

        let action_done_ms = Utc::now().timestamp_millis();
        let after_seq = if action == "observe" {
            0
        } else if let Some(ref sid) = self.active_stream_id {
            self.edge.latest_skydive_seq(sid).await.max(prev_seq)
        } else {
            prev_seq
        };
        let min_ts = if matches!(action, "observe" | "wait") {
            0
        } else {
            action_done_ms + 200
        };
        let prefer_diff = if matches!(action, "observe" | "wait") || !ok || prev_dhash.is_empty() {
            None
        } else {
            Some(prev_dhash.as_str())
        };
        if settle_ms > 0 {
            tokio::time::sleep(Duration::from_millis(settle_ms)).await;
        }

        let (img_opt, mime_type, w, h, ui_tree, frame_seq, dhash, shot_or_err, jev_note) = self
            .capture_after_action(action, after_seq, min_ts, prefer_diff)
            .await?;

        let audit_summary = match jev_note.as_deref() {
            Some(jn) => format!("{summary} | {jn}"),
            None => summary.clone(),
        };
        self.audits.lock().await.push(AgentToolCallAudit {
            tool_name: format!("seed_device_action({action})"),
            server_name: None,
            ok,
            duration_ms: t0.elapsed().as_millis() as i64,
            summary: audit_summary,
        });

        let ui_preview: Vec<String> = ui_tree
            .iter()
            .take(50)
            .map(|n| {
                format!(
                    "[{}] {} id={} text='{}' ({:.3},{:.3})",
                    n.ref_id, n.role, n.resource_id, n.text, n.center_x, n.center_y
                )
            })
            .collect();

        let screen_changed = prev_dhash.is_empty() || dhash.is_empty() || dhash != prev_dhash;
        let no_change_hint = if action == "tap" && !screen_changed {
            tapped_norm_xy.map(|(tx, ty)| {
                format!(
                    "⚠️ 点击归一化坐标 ({tx:.3}, {ty:.3}) 后画面 dHash 完全未变化，极可能未命中目标按钮！请重新对照截图位置调整坐标（向上/向下/向左/向右偏移 0.06~0.12），切勿重复点击同一坐标。"
                )
            })
        } else {
            None
        };

        let mut payload = json!({
            "response": {
                "action_result": {
                    "ok": ok,
                    "summary": summary,
                    "requested_norm_xy": tapped_norm_xy.map(|(x, y)| vec![x, y]),
                    "screen_changed": screen_changed,
                    "calibration_hint": no_change_hint,
                },
                "screen": {
                    "ok": img_opt.is_some(),
                    "width": w,
                    "height": h,
                    "frame_seq": frame_seq,
                    "dhash": dhash,
                    "ui_nodes_count": ui_tree.len(),
                    "artifact_or_note": shot_or_err,
                },
                "jev_system1_summary": jev_note,
                "untrusted_ui_tree": ui_preview,
            }
        });
        if let Some(ref img_bytes) = img_opt {
            if !img_bytes.is_empty() {
                *self.last_screenshot.lock().await = Some((mime_type.clone(), img_bytes.clone()));
            }
        }
        if self.supports_vision {
            if let Some(img_bytes) = img_opt {
                if !img_bytes.is_empty() {
                    let part = InlineDataPart {
                        mime_type,
                        data: img_bytes,
                        uri: None,
                        annotations: None,
                    };
                    if let Ok(arr) = serde_json::to_value(vec![part]) {
                        payload["inline_data"] = arr;
                    }
                }
            }
        }
        Ok(payload)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFeishuAccountRow {
    pub environment: String,
    pub section: String,
    pub name: String,
    pub username: String,
    pub status: String,
}

/// 解析飞书测试账号文档 Markdown 表格（支持按 `# 测试环境` / `# 线上环境` 与 `## 老师` / `## 测试班级1-xxx` 自动分环境提取）。
pub fn parse_feishu_account_doc_markdown(
    md: &str,
    env_filter: &str,
) -> Vec<ParsedFeishuAccountRow> {
    let want = normalize_env_name(env_filter);
    let mut current_env = "unknown".to_string();
    let mut current_section = "默认分组".to_string();
    let mut headers: Vec<String> = Vec::new();
    let mut results = Vec::new();

    for raw_line in md.lines() {
        let line = raw_line.trim();
        if let Some(h1) = line.strip_prefix("# ") {
            let t = h1.trim();
            if t.contains("测试环境") || t.to_ascii_lowercase().contains("test") {
                current_env = "test".to_string();
            } else if t.contains("线上") || t.contains("生产") || t.to_ascii_lowercase().contains("prod") {
                current_env = "prod".to_string();
            } else if t.contains("预发") || t.to_ascii_lowercase().contains("stag") {
                current_env = "staging".to_string();
            }
            headers.clear();
            continue;
        }
        if let Some(h2) = line.strip_prefix("## ") {
            current_section = h2.trim().trim_end_matches(['：', ':']).to_string();
            headers.clear();
            continue;
        }

        if !line.starts_with('|') {
            if !line.is_empty() {
                headers.clear();
            }
            continue;
        }
        let cols: Vec<String> = line
            .trim_matches('|')
            .split('|')
            .map(|c| c.trim().replace("**", ""))
            .collect();
        if cols.iter().all(|c| c.chars().all(|ch| ch == '-' || ch == ':' || ch.is_whitespace())) {
            continue;
        }

        if headers.is_empty() {
            if cols
                .iter()
                .any(|c| c.contains("手机号") || c.contains("用户名") || c.contains("账号") || c.contains("姓名"))
            {
                headers = cols;
            }
            continue;
        }

        // 环境过滤（如果文档本身没有分环境一级标题则视为匹配）
        if want != "all" && current_env != "unknown" && current_env != want {
            continue;
        }

        let col_at = |needles: &[&str]| -> Option<String> {
            headers.iter().enumerate().find_map(|(idx, h)| {
                if needles.iter().any(|n| h.contains(n)) {
                    cols.get(idx).cloned().filter(|v| !v.trim().is_empty() && v.trim() != "—" && v.trim() != "-")
                } else {
                    None
                }
            })
        };

        let phone = col_at(&["绑定手机号", "手机号", "手机", "phone"]);
        let uname = col_at(&["用户名", "登录账号", "账号", "username"]);
        let login_id = phone
            .filter(|p| p.chars().filter(|c| c.is_ascii_digit()).count() >= 7)
            .or(uname);
        let Some(login_id) = login_id else {
            continue;
        };
        let name = col_at(&["姓名", "名称", "角色", "name"]).unwrap_or_else(|| login_id.clone());
        let status = col_at(&["状态", "学生状态", "备注"]).unwrap_or_default();

        results.push(ParsedFeishuAccountRow {
            environment: if current_env == "unknown" {
                want.clone()
            } else {
                current_env.clone()
            },
            section: current_section.clone(),
            name,
            username: login_id,
            status,
        });
    }

    // 兜底：若文档来源为飞书 OpenAPI raw_content（无 Markdown `#` / `|` 表格符），按纯文本环境分段与 11 位手机号行兜底提取
    if results.is_empty() {
        let lines: Vec<&str> = md.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        let mut env_cur = "unknown".to_string();
        let mut sec_cur = "默认分组".to_string();
        let mut seen = std::collections::HashSet::new();
        for (idx, line) in lines.iter().enumerate() {
            if *line == "测试环境" || line.starts_with("# 测试环境") {
                env_cur = "test".to_string();
                continue;
            }
            if *line == "线上环境" || *line == "生产环境" || line.starts_with("# 线上") {
                env_cur = "prod".to_string();
                continue;
            }
            if *line == "预发环境" || line.starts_with("# 预发") {
                env_cur = "staging".to_string();
                continue;
            }
            if *line == "老师" || line.contains("班级") && line.chars().count() <= 24 {
                sec_cur = line.trim_end_matches(['：', ':']).to_string();
                continue;
            }
            if want != "all" && env_cur != "unknown" && env_cur != want {
                continue;
            }
            let digits_only = line.len() == 11
                && line.starts_with('1')
                && line.chars().all(|c| c.is_ascii_digit());
            if digits_only && seen.insert((*line).to_string()) {
                let name = (1..=3)
                    .filter_map(|back| idx.checked_sub(back).and_then(|i| lines.get(i)))
                    .find(|cand| {
                        cand.chars().count() <= 16
                            && !cand.chars().all(|c| c.is_ascii_alphanumeric())
                            && !cand.contains("姓名")
                            && !cand.contains("手机号")
                    })
                    .copied()
                    .unwrap_or(line);
                results.push(ParsedFeishuAccountRow {
                    environment: if env_cur == "unknown" {
                        want.clone()
                    } else {
                        env_cur.clone()
                    },
                    section: sec_cur.clone(),
                    name: name.to_string(),
                    username: (*line).to_string(),
                    status: String::new(),
                });
            }
        }
    }

    results
}

fn build_deterministic_plan_draft(
    req_title: &str,
    cases: &[crate::requirements::TestCaseDto],
    creds: &[crate::test_credentials::TestCredentialDto],
    environment: &str,
) -> GeneratedPlanDraft {
    let mut bindings = Vec::new();
    for (idx, c) in creds.iter().take(6).enumerate() {
        bindings.push(TestAccountBindingDto {
            role_key: format!("account_{}", idx + 1),
            role_label: c.label.clone(),
            environment: environment.to_string(),
            credential_id: Some(c.id.clone()),
            username_display: c.username.clone(),
            class_or_scope: c.target_scope.clone(),
            source: "vault".to_string(),
            status: "ready".to_string(),
            notes: c.notes.clone(),
        });
    }
    if bindings.is_empty() {
        bindings.push(TestAccountBindingDto {
            role_key: "teacher_primary".to_string(),
            role_label: "授课教师账号".to_string(),
            environment: environment.to_string(),
            credential_id: None,
            username_display: String::new(),
            class_or_scope: "目标测试班级".to_string(),
            source: "feishu_doc".to_string(),
            status: "missing".to_string(),
            notes: "请从飞书账号文档一键导入或在凭据库录入".to_string(),
        });
        bindings.push(TestAccountBindingDto {
            role_key: "student_primary".to_string(),
            role_label: "主测学生账号".to_string(),
            environment: environment.to_string(),
            credential_id: None,
            username_display: String::new(),
            class_or_scope: "目标测试班级".to_string(),
            source: "feishu_doc".to_string(),
            status: "missing".to_string(),
            notes: "请从飞书账号文档一键导入或在凭据库录入".to_string(),
        });
    }

    let case_ids: Vec<String> = cases.iter().take(12).map(|c| c.id.clone()).collect();
    let items = vec![
        GeneratedItemDraft {
            title: "核对并绑定测试环境多角色账号".to_string(),
            system_name: "账号与班级环境".to_string(),
            execution_mode: "mcp_tool".to_string(),
            target_url: String::new(),
            target_app_bundle: String::new(),
            required_account_role: "teacher_primary".to_string(),
            credential_id: bindings.first().and_then(|b| b.credential_id.clone()),
            linked_case_ids: case_ids.clone(),
            spec_md: "核对老师账号、主测班级多梯度学生账号与对比班级账号的归属与激活状态，确保可正常登录测试环境。".to_string(),
            expected_artifact: "确认可用账号清单、班级 ID 与加密凭据占位符映射".to_string(),
        },
        GeneratedItemDraft {
            title: "上游业务系统 UI 创建并布置基础任务数据".to_string(),
            system_name: "备授课系统 (Web)".to_string(),
            execution_mode: "web_ui".to_string(),
            target_url: String::new(),
            target_app_bundle: String::new(),
            required_account_role: "teacher_primary".to_string(),
            credential_id: bindings.first().and_then(|b| b.credential_id.clone()),
            linked_case_ids: case_ids.clone(),
            spec_md: format!(
                "根据需求「{req_title}」及关联用例前置条件，通过 Web 浏览器 UI 自动化登录教师端备授课系统，创建满足任务项要求的课时与练习并布置给目标测试班级。"
            ),
            expected_artifact: "真实创建的课时名称/ID、练习名称/ID、任务项清单与目标班级".to_string(),
        },
        GeneratedItemDraft {
            title: "多学生账号真机 UI 梯度完成学习、作答与自主学习".to_string(),
            system_name: "被测学生端 (App)".to_string(),
            execution_mode: "device_ui".to_string(),
            target_url: String::new(),
            target_app_bundle: String::new(),
            required_account_role: "student_primary".to_string(),
            credential_id: bindings.get(1).and_then(|b| b.credential_id.clone()),
            linked_case_ids: case_ids,
            spec_md: "在真机上通过 UI 自动化依次切换不同学生账号构造差异化学习梯度（高正确率完成、部分未完成课堂/未提交练习、收录错题与改错、学习 Tab 自学记录），并结合只读库核验落库状态。".to_string(),
            expected_artifact: "各学生账号的完成数、正确率、错题数、自学时长实造记录与截屏证据".to_string(),
        },
    ];

    GeneratedPlanDraft {
        summary: format!(
            "基于需求「{req_title}」（{} 条关联用例）生成的 3 阶段跨系统造数计划；可随时编辑并结合已挂载 MCP/SKILL 执行。",
            cases.len()
        ),
        account_bindings: bindings,
        items,
    }
}

fn render_data_plan_ledger_markdown(
    req_title: &str,
    detail: &TestDataPlanDetailDto,
    creds: &[crate::test_credentials::TestCredentialDto],
) -> String {
    let cred_map: HashMap<&str, &crate::test_credentials::TestCredentialDto> =
        creds.iter().map(|c| (c.id.as_str(), c)).collect();
    let mut md = format!(
        "# 测试数据造数账本：{}\n\n\
         - **关联需求**：{}\n\
         - **目标环境**：{}\n\
         - **计划 ID**：`{}`\n\
         - **当前状态**：{}（就绪 {}/{}，失败 {}，待处理 {}）\n\
         - **生成/同步时间**：{}\n",
        detail.plan.name,
        req_title,
        detail.plan.environment,
        detail.plan.id,
        detail.plan.status,
        detail.plan.ready_items,
        detail.plan.total_items,
        detail.plan.failed_items,
        detail.plan.pending_items,
        Utc::now().to_rfc3339(),
    );
    if !detail.plan.summary.trim().is_empty() {
        md.push_str(&format!("\n## 造数策略摘要\n\n{}\n", detail.plan.summary.trim()));
    }

    md.push_str("\n## 测试账号映射（密码已加密托管，本账本仅展示占位符）\n\n");
    if detail.plan.account_bindings.is_empty() {
        md.push_str("- 暂无已绑定账号槽位\n");
    } else {
        for b in &detail.plan.account_bindings {
            let (uname, placeholder) = if let Some(cid) = b.credential_id.as_deref() {
                let u = cred_map
                    .get(cid)
                    .map(|c| c.username.as_str())
                    .unwrap_or(&b.username_display);
                (u.to_string(), format!("`{{{{CRED:{cid}:username}}}}`"))
            } else {
                (b.username_display.clone(), "未绑定凭据".to_string())
            };
            md.push_str(&format!(
                "- **{}** (`{}`) | 环境：{} | 班级/范围：{} | 账号：{} | 占位符：{} | 状态：{}\n",
                b.role_label,
                b.role_key,
                b.environment,
                b.class_or_scope,
                if uname.is_empty() { "-" } else { &uname },
                placeholder,
                b.status
            ));
        }
    }

    md.push_str("\n## 跨系统造数记录明细\n\n");
    for it in &detail.items {
        let icon = match it.status.as_str() {
            "ready" => "✅",
            "failed" => "❌",
            "running" => "🔄",
            "skipped" => "⏭️",
            _ => "⏳",
        };
        md.push_str(&format!(
            "### {icon} #{} [{}] {}（状态：{} · 方式：{}）\n",
            it.seq_order, it.system_name, it.title, it.status, it.execution_mode
        ));
        if !it.required_account_role.is_empty() {
            md.push_str(&format!("- **使用账号角色**：{}\n", it.required_account_role));
        }
        if !it.linked_case_ids.is_empty() {
            md.push_str(&format!(
                "- **支撑用例数**：{} 条（{}）\n",
                it.linked_case_ids.len(),
                it.linked_case_ids
                    .iter()
                    .take(8)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !it.spec_md.trim().is_empty() {
            md.push_str(&format!("- **造数规格**：{}\n", it.spec_md.trim()));
        }
        if !it.expected_artifact.trim().is_empty() {
            md.push_str(&format!("- **预期产物**：{}\n", it.expected_artifact.trim()));
        }
        if !it.actual_result_md.trim().is_empty() {
            md.push_str(&format!("- **实造结果**：{}\n", it.actual_result_md.trim()));
        }
        if !it.tool_calls.is_empty() {
            md.push_str("- **调用工具记录**：\n");
            for tc in it.tool_calls.iter().take(12) {
                md.push_str(&format!(
                    "  - `{}` ({}, {}ms): {}\n",
                    tc.tool_name,
                    if tc.ok { "成功" } else { "失败" },
                    tc.duration_ms,
                    tc.summary
                ));
            }
        }
        if !it.evidence.is_empty() {
            md.push_str(&format!("- **核验证据**：{}\n", it.evidence.join("；")));
        }
        md.push('\n');
    }

    md
}

fn normalize_env_name(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.contains("prod") || lower.contains("线上") || lower.contains("生产") {
        "prod".to_string()
    } else if lower.contains("stag") || lower.contains("预发") || lower.contains("pre") {
        "staging".to_string()
    } else if lower == "all" || lower.contains("全部") {
        "all".to_string()
    } else {
        "test".to_string()
    }
}

fn normalize_execution_mode(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "web_ui" | "web" | "playwright" => "web_ui",
        "device_ui" | "mobile_ui" => "device_ui",
        "hybrid" => "hybrid",
        "manual_confirm" | "manual" => "manual_confirm",
        _ => "mcp_tool",
    }
}

fn normalize_item_status(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "running" => "running",
        "ready" | "passed" | "done" => "ready",
        "failed" | "error" => "failed",
        "skipped" => "skipped",
        _ => "pending",
    }
}

fn select_ready_mobile_device(
    devices: &[shared_protocol::LocalDeviceSummary],
    requested_ref: Option<&str>,
) -> (Option<(String, String)>, Vec<String>) {
    let is_mobile = |p: &str| matches!(p, "android" | "harmony" | "ios");
    let ready_mobiles: Vec<_> = devices
        .iter()
        .filter(|d| is_mobile(&d.platform) && d.readiness == shared_protocol::DeviceReadiness::Ready)
        .collect();
    let offline_mobiles: Vec<String> = devices
        .iter()
        .filter(|d| is_mobile(&d.platform) && d.readiness != shared_protocol::DeviceReadiness::Ready)
        .map(|d| {
            let reason = d.readiness_reason.trim();
            if reason.is_empty() {
                format!("{} [{}]", d.display_name, d.edge_ref)
            } else {
                format!("{} [{}：{}]", d.display_name, d.edge_ref, reason)
            }
        })
        .collect();
    let chosen = requested_ref
        .and_then(|req_ref| ready_mobiles.iter().find(|d| d.edge_ref == req_ref))
        .copied()
        .or_else(|| ready_mobiles.first().copied())
        .map(|d| (d.edge_ref.clone(), d.platform.clone()));
    (chosen, offline_mobiles)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_device(
        edge_ref: &str,
        platform: &str,
        display_name: &str,
        readiness: shared_protocol::DeviceReadiness,
        reason: &str,
    ) -> shared_protocol::LocalDeviceSummary {
        shared_protocol::LocalDeviceSummary {
            edge_ref: edge_ref.to_string(),
            attach_session_id: "att_test".to_string(),
            platform: platform.to_string(),
            display_name: display_name.to_string(),
            masked_identity: edge_ref.to_string(),
            readiness,
            readiness_reason: reason.to_string(),
            capabilities: Vec::new(),
            allow_schedule: true,
            visibility_scope: "private".to_string(),
            privacy_policy: shared_protocol::DevicePrivacyHygienePolicy::default(),
            transport_mode: "local".to_string(),
            active_run_id: None,
        }
    }

    #[test]
    fn mobile_device_selection_blocks_desktop_fallback_and_reports_offline_phones() {
        let devices = vec![
            mock_device(
                "web:playwright-default",
                "web",
                "Playwright Browser",
                shared_protocol::DeviceReadiness::Ready,
                "",
            ),
            mock_device(
                "desktop:macos-local",
                "desktop_macos",
                "macOS Host",
                shared_protocol::DeviceReadiness::Ready,
                "",
            ),
            mock_device(
                "android:10.8.207.173:5555",
                "android",
                "PBEM00",
                shared_protocol::DeviceReadiness::Unavailable,
                "设备当前状态为 offline，暂不可用",
            ),
        ];

        let (chosen, offline) =
            select_ready_mobile_device(&devices, Some("web:playwright-default"));
        assert!(chosen.is_none(), "must never route device_ui to web/desktop host");
        assert_eq!(offline.len(), 1);
        assert!(offline[0].contains("PBEM00"));
        assert!(offline[0].contains("offline"));

        // 当有就绪真机上线时，即使前端传了 web:playwright-default 或 None，也能自动选中真机
        let mut with_online = devices;
        with_online.push(mock_device(
            "android:2c34fa2",
            "android",
            "OPPO PBEM00",
            shared_protocol::DeviceReadiness::Ready,
            "",
        ));
        let (chosen2, _) =
            select_ready_mobile_device(&with_online, Some("web:playwright-default"));
        assert_eq!(
            chosen2,
            Some(("android:2c34fa2".to_string(), "android".to_string()))
        );
    }

    #[test]
    fn parses_feishu_account_doc_strictly_by_environment_section() {
        let sample = r#"
# 线上环境
## 老师
| **姓名** | **手机号** | **职务** |
|-|-|-|
| 测试老师1 | 18720030001 | 一线教师 |

## 测试班级1-1458332
| **姓名** | **洋葱ID** | **用户名** | **绑定手机号** | **学生状态** |
|-|-|-|-|-|
| 测试学生1 | 909192418 | 2cbznr5y | 18720261001 | 已加入未激活 |

# 测试环境
## 老师
| **姓名** | **洋葱ID** | **手机号** |
|-|-|-|
| 测试老师1 | 600811025 | 18720261001 |

## 测试班级1-86210
| **姓名** | **洋葱ID** | **用户名** | **绑定手机号** | **学生状态** |
|-|-|-|-|-|
| 测试学生2 | 700811099 | 2cdgxx31fv89084 | 18720261102 | 已加入未激活 |
| 测试学生6 | 300810434 | 2dp7sc92kpg7370 | 18720261202 | 已入班，激活未核 |

## 测试班级2-86211
| **姓名** | **洋葱ID** | **用户名** | **绑定手机号** | **学生状态** |
|-|-|-|-|-|
| 测试二班学生1 | 100809193 | 2cdhj46m4x84207 | 18720262011 | 已加入未激活 |
"#;
        let test_rows = parse_feishu_account_doc_markdown(sample, "test");
        assert_eq!(test_rows.len(), 4);
        assert!(test_rows.iter().all(|r| r.environment == "test"));
        assert!(!test_rows.iter().any(|r| r.username == "18720030001"));
        assert!(test_rows.iter().any(|r| r.name == "测试学生2" && r.username == "18720261102" && r.section == "测试班级1-86210"));
        assert!(test_rows.iter().any(|r| r.name == "测试二班学生1" && r.username == "18720262011" && r.section == "测试班级2-86211"));
    }
}
