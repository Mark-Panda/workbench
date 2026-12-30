use std::collections::HashMap;
use std::fs;
use std::sync::Arc;
use std::time::Duration;

use adk_rust::agent::LlmAgentBuilder;
use adk_rust::futures::StreamExt;
use adk_rust::runner::Runner;
use adk_rust::session::{CreateRequest, InMemorySessionService, SessionService};
use adk_rust::{
    Content, RunConfig, SessionId, StreamingMode, Tool, ToolContext, ToolExecutionStrategy, UserId,
};
use async_trait::async_trait;
use chrono::Utc;
use edge_runtime::EdgeRuntime;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use shared_protocol::{ViewportControlAction, WorkbenchStoragePaths};
use sqlx::SqlitePool;
use tokio::sync::{broadcast, Mutex};

use crate::adk_runtime::{build_intra_compaction_config, InstrumentedLlmEventSummarizer};
use crate::agent_runtime::resolve_agent_capabilities;
use crate::agents::{AgentDto, AgentService};
use crate::error::{EngineError, EngineResult};
use crate::feishu_bots::FeishuBotService;
use crate::mcp::{McpService, ResolvedMcpServer};
use crate::models::{LlmToolSpec, ModelService};
use crate::requirements::{RequirementService, SplitRequirementRequest};
use crate::skills::SkillService;
use crate::test_data::{
    ExecuteTestDataPlanRequest, GenerateTestDataPlanRequest, ImportFeishuAccountsRequest,
    PublishDataPlanFeishuRequest, TestDataService,
};
use crate::test_runs::{ExecuteDeviceTestRequest, ExecuteWebTestRequest, TestRunService};
use crate::EngineEvent;

const CHAT_ADK_APP_NAME: &str = "ai-workbench-chat";
const CHAT_COMPACTION_THRESHOLD_TOKENS: u64 = 12_000;
const CHAT_COMPACTION_OVERLAP_EVENTS: usize = 4;

struct WorkbenchAdkTool {
    spec: LlmToolSpec,
    chat_svc: AgentChatService,
    agent: AgentDto,
    mcp_routes: Arc<HashMap<String, (ResolvedMcpServer, String)>>,
    records: Arc<Mutex<Vec<ToolExecutionRecord>>>,
}

#[async_trait]
impl Tool for WorkbenchAdkTool {
    fn name(&self) -> &str {
        &self.spec.name
    }

    fn description(&self) -> &str {
        &self.spec.description
    }

    fn parameters_schema(&self) -> Option<Value> {
        Some(self.spec.parameters.clone())
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> adk_rust::Result<Value> {
        let (rec, output_str) = self
            .chat_svc
            .dispatch_tool(&self.agent, &self.spec.name, &args, &self.mcp_routes)
            .await;
        let ok = rec.ok;
        self.records.lock().await.push(rec);
        match serde_json::from_str::<Value>(&output_str) {
            Ok(v) if v.is_object() => Ok(v),
            Ok(v) => Ok(json!({ "ok": ok, "data": v })),
            Err(_) => Ok(json!({ "ok": ok, "output": output_str })),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolExecutionRecord {
    pub tool_name: String,
    pub arguments: Value,
    pub ok: bool,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub navigate_target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_data_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessageDto {
    pub id: String,
    pub agent_id: String,
    pub role: String, // "user" | "assistant"
    pub content: String,
    pub source: String, // "desktop" | "feishu"
    pub feishu_chat_id: Option<String>,
    pub feishu_sender_name: Option<String>,
    pub tool_calls: Vec<ToolExecutionRecord>,
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SendChatMessageRequest {
    pub agent_id: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendChatMessageResponse {
    pub user_message: ChatMessageDto,
    pub assistant_message: ChatMessageDto,
}

#[derive(sqlx::FromRow)]
struct ChatRow {
    id: String,
    agent_id: String,
    role: String,
    content: String,
    source: String,
    feishu_chat_id: Option<String>,
    feishu_sender_name: Option<String>,
    tool_calls_json: Option<String>,
    created_at: String,
}

impl From<ChatRow> for ChatMessageDto {
    fn from(r: ChatRow) -> Self {
        Self {
            id: r.id,
            agent_id: r.agent_id,
            role: r.role,
            content: r.content,
            source: r.source,
            feishu_chat_id: r.feishu_chat_id,
            feishu_sender_name: r.feishu_sender_name,
            tool_calls: r
                .tool_calls_json
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default(),
            created_at: r.created_at,
        }
    }
}

#[derive(Clone)]
pub struct AgentChatService {
    pool: SqlitePool,
    storage: WorkbenchStoragePaths,
    agents: AgentService,
    skills: SkillService,
    mcps: McpService,
    models: ModelService,
    requirements: RequirementService,
    test_data: TestDataService,
    test_runs: TestRunService,
    feishu_bots: FeishuBotService,
    edge: EdgeRuntime,
    events: broadcast::Sender<EngineEvent>,
}

impl AgentChatService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        pool: SqlitePool,
        storage: WorkbenchStoragePaths,
        agents: AgentService,
        skills: SkillService,
        mcps: McpService,
        models: ModelService,
        requirements: RequirementService,
        test_data: TestDataService,
        test_runs: TestRunService,
        feishu_bots: FeishuBotService,
        edge: EdgeRuntime,
        events: broadcast::Sender<EngineEvent>,
    ) -> Self {
        Self {
            pool,
            storage,
            agents,
            skills,
            mcps,
            models,
            requirements,
            test_data,
            test_runs,
            feishu_bots,
            edge,
            events,
        }
    }

    pub async fn list_messages(&self, agent_id: &str) -> EngineResult<Vec<ChatMessageDto>> {
        let rows: Vec<ChatRow> = sqlx::query_as(
            "SELECT id, agent_id, role, content, source, feishu_chat_id, feishu_sender_name, tool_calls_json, created_at
             FROM agent_chat_messages
             WHERE agent_id = ?
             ORDER BY created_at ASC
             LIMIT 200",
        )
        .bind(agent_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn clear_messages(&self, agent_id: &str) -> EngineResult<()> {
        sqlx::query("DELETE FROM agent_chat_messages WHERE agent_id = ?")
            .bind(agent_id)
            .execute(&self.pool)
            .await?;
        let _ = self.events.send(EngineEvent::ChatUpdated {
            agent_id: agent_id.to_string(),
        });
        Ok(())
    }

    /// 统一对话执行入口（桌面端全局 Agent 对话框 & 飞书绑定机器人对话完全复用同一套执行内核）。
    pub async fn send_message(
        &self,
        agent_id: &str,
        content: &str,
        source: &str,
        feishu_chat_id: Option<&str>,
        feishu_sender_name: Option<&str>,
    ) -> EngineResult<SendChatMessageResponse> {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Err(EngineError::BadRequest("发送消息内容不能为空".to_string()));
        }
        let agent = self.agents.get_agent(agent_id).await?;
        if !agent.enabled {
            return Err(EngineError::BadRequest(format!(
                "Agent「{}」当前已停用，请先在 Agent 管理中启用",
                agent.name
            )));
        }

        let user_msg = self
            .insert_message(
                agent_id,
                "user",
                trimmed,
                source,
                feishu_chat_id,
                feishu_sender_name,
                &[],
            )
            .await?;
        let _ = self.events.send(EngineEvent::ChatUpdated {
            agent_id: agent_id.to_string(),
        });

        let (reply_text, tool_records) = self
            .run_agent_turn(&agent, trimmed, &user_msg.id)
            .await;

        let assistant_msg = self
            .insert_message(
                agent_id,
                "assistant",
                &reply_text,
                source,
                feishu_chat_id,
                None,
                &tool_records,
            )
            .await?;
        let _ = self.events.send(EngineEvent::ChatUpdated {
            agent_id: agent_id.to_string(),
        });

        Ok(SendChatMessageResponse {
            user_message: user_msg,
            assistant_message: assistant_msg,
        })
    }

    /// 统一使用官方 `adk-rust 3.1`（`LlmAgentBuilder` + `Runner` + `InMemorySessionService`
    /// + `IntraCompactionConfig` + `LlmEventSummarizer` + `Tool`）驱动全局对话 Agent 与飞书绑定机器人。
    async fn run_agent_turn(
        &self,
        agent: &AgentDto,
        user_input: &str,
        current_user_msg_id: &str,
    ) -> (String, Vec<ToolExecutionRecord>) {
        let caps = resolve_agent_capabilities(
            &self.pool,
            &self.skills,
            &self.mcps,
            Some(&agent.id),
            &agent.category,
            true,
        )
        .await;
        let bound_skills = caps.skills.clone();

        let mut tools = build_builtin_tools_for_category(&agent.category);
        let mut mcp_tool_route: HashMap<String, (ResolvedMcpServer, String)> = HashMap::new();
        for item in &caps.mcp_tools {
            tools.push(LlmToolSpec {
                name: item.exposed_name.clone(),
                description: format!("[MCP:{}] {}", item.server.dto.name, item.tool.description),
                parameters: item.tool.input_schema.clone(),
            });
            mcp_tool_route.insert(
                item.exposed_name.clone(),
                (item.server.clone(), item.tool.name.clone()),
            );
        }

        let resolved_adk = self
            .models
            .resolve_adk_llm(agent.model_id.as_deref())
            .await
            .ok()
            .flatten();

        let Some((llm_cfg, adk_llm)) = resolved_adk else {
            return self
                .run_deterministic_fallback(agent, user_input, &bound_skills)
                .await;
        };

        let mut system_sections = vec![
            format!(
                "你的身份：{}（功能分类：{}，底层运行框架：adk-rust 3.1）。",
                agent.name, agent.category
            ),
            agent.system_prompt.clone(),
            format!(
                "规则：请优先通过提供的真实工具完成需求拆分、测试用例查询、自动化测试、本机设备发现/自动调试或 MCP 调用；所有脚本与产出文件只能保存在受控目录 {} 下（自定义脚本放 scripts/custom，工作文件放 workspace），严禁尝试写入受控目录之外或 data/ 目录；必须严格基于工具真实返回值回答，不得编造结果。",
                self.storage.root_dir().display()
            ),
        ];
        let caps_hint = caps.build_instruction_block(
            "请在对话与任务执行过程中主动调用上述挂载的 MCP 工具和 SKILL 规范",
        );
        if !caps_hint.trim().is_empty() {
            system_sections.push(caps_hint);
        }

        // 取出本次消息之前的最近 12 条持久化对话历史，通过 ADK history_processor 注入多轮上下文
        let all_history = self.list_messages(&agent.id).await.unwrap_or_default();
        let prior_contents: Vec<Content> = all_history
            .into_iter()
            .filter(|m| m.id != current_user_msg_id)
            .rev()
            .take(12)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|m| {
                let role = if m.role == "user" { "user" } else { "model" };
                Content::new(role).with_text(m.content)
            })
            .collect();

        let executed_records: Arc<Mutex<Vec<ToolExecutionRecord>>> = Arc::new(Mutex::new(Vec::new()));
        let mcp_routes_arc = Arc::new(mcp_tool_route);
        let adk_agent_name = sanitize_adk_agent_name(&agent.name, &agent.id);

        let prior_for_proc = Arc::new(prior_contents);
        let mut builder = LlmAgentBuilder::new(&adk_agent_name)
            .description(if agent.description.trim().is_empty() {
                format!("AI Workbench Local Agent ({})", agent.category)
            } else {
                agent.description.clone()
            })
            .static_instruction(system_sections.join("\n\n"))
            .model(Arc::clone(&adk_llm))
            .temperature(agent.temperature.clamp(0.0, 1.0))
            .max_output_tokens(3072)
            .max_iterations((agent.max_steps as u32).clamp(2, 16))
            .tool_execution_strategy(ToolExecutionStrategy::Sequential)
            .history_processor(Box::new(move |_cb_ctx, mut contents| {
                let prior = Arc::clone(&prior_for_proc);
                Box::pin(async move {
                    if !prior.is_empty() {
                        let mut merged = Vec::with_capacity(prior.len() + contents.len());
                        merged.extend(prior.iter().cloned());
                        merged.append(&mut contents);
                        Ok(merged)
                    } else {
                        Ok(contents)
                    }
                })
            }));

        for spec in tools {
            builder = builder.tool(Arc::new(WorkbenchAdkTool {
                spec,
                chat_svc: self.clone(),
                agent: agent.clone(),
                mcp_routes: Arc::clone(&mcp_routes_arc),
                records: Arc::clone(&executed_records),
            }));
        }

        let built_agent = match builder.build() {
            Ok(a) => a,
            Err(err) => {
                return (
                    format!("构建 ADK-Rust Agent 失败：{err}"),
                    Vec::new(),
                );
            }
        };

        let session_id_str = format!("chat_{}", ulid::Ulid::generate());
        let session_service: Arc<dyn SessionService> = Arc::new(InMemorySessionService::new());
        if let Err(err) = session_service
            .create(CreateRequest {
                app_name: CHAT_ADK_APP_NAME.to_string(),
                user_id: "local_user".to_string(),
                session_id: Some(session_id_str.clone()),
                state: HashMap::new(),
            })
            .await
        {
            return (format!("初始化 ADK 会话失败：{err}"), Vec::new());
        }

        let summarizer = Arc::new(InstrumentedLlmEventSummarizer::new(Arc::clone(&adk_llm), None));
        let compaction_cfg = build_intra_compaction_config(
            CHAT_COMPACTION_THRESHOLD_TOKENS,
            CHAT_COMPACTION_OVERLAP_EVENTS,
        );

        let runner = match Runner::builder()
            .app_name(CHAT_ADK_APP_NAME)
            .agent(Arc::new(built_agent))
            .session_service(session_service)
            .intra_compaction_config(compaction_cfg)
            .intra_compaction_summarizer(summarizer)
            .build()
        {
            Ok(r) => r,
            Err(err) => {
                return (format!("构建 ADK Runner 失败：{err}"), Vec::new());
            }
        };

        let Ok(user_id) = UserId::try_from("local_user") else {
            return ("内部 ADK user_id 非法".to_string(), Vec::new());
        };
        let Ok(session_id) = SessionId::try_from(session_id_str.as_str()) else {
            return ("内部 ADK session_id 非法".to_string(), Vec::new());
        };
        let run_cfg = RunConfig::builder()
            .streaming_mode(StreamingMode::None)
            .build();

        let invocation = match runner
            .start_with_config(
                user_id,
                session_id,
                Content::new("user").with_text(user_input),
                Some(run_cfg),
            )
            .await
        {
            Ok(inv) => inv,
            Err(err) => {
                return (
                    format!(
                        "调用模型「{}」失败（ADK-Rust）：{err}。\n请检查「模型配置」中的 API 地址、密钥和模型名称是否可用。",
                        llm_cfg.name
                    ),
                    Vec::new(),
                );
            }
        };

        let mut stream = invocation.into_events();
        let mut last_assistant_text = String::new();
        let mut stream_err: Option<String> = None;

        let run_res = tokio::time::timeout(Duration::from_secs(240), async {
            while let Some(item) = stream.next().await {
                match item {
                    Ok(ev) => {
                        if ev.llm_response.partial {
                            continue;
                        }
                        if let Some(ref emsg) = ev.llm_response.error_message {
                            stream_err = Some(emsg.clone());
                            break;
                        }
                        if ev.author != "user" {
                            if let Some(ref content) = ev.llm_response.content {
                                if !content.has_function_calls() {
                                    let joined = content
                                        .parts
                                        .iter()
                                        .filter_map(|p| p.text())
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                    if !joined.is_empty() {
                                        last_assistant_text = joined;
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        stream_err = Some(e.to_string());
                        break;
                    }
                }
            }
        })
        .await;

        let records = executed_records.lock().await.clone();
        if run_res.is_err() {
            return (
                "本次 ADK Agent 多轮执行超时（240s），请查看上方已执行的工具结果。".to_string(),
                records,
            );
        }
        if let Some(err) = stream_err {
            return (
                format!(
                    "调用模型「{}」失败（ADK-Rust）：{err}。\n请检查「模型配置」中的 API 地址、密钥和模型名称是否可用。",
                    llm_cfg.name
                ),
                records,
            );
        }
        if last_assistant_text.is_empty() {
            if records.is_empty() {
                ("已完成处理。".to_string(), records)
            } else {
                ("已完成工具调用，请查看上方工具执行详情。".to_string(), records)
            }
        } else {
            (last_assistant_text, records)
        }
    }

    async fn dispatch_tool(
        &self,
        agent: &AgentDto,
        tool_name: &str,
        args: &Value,
        mcp_routes: &HashMap<String, (ResolvedMcpServer, String)>,
    ) -> (ToolExecutionRecord, String) {
        if let Some((srv, real_tool)) = mcp_routes.get(tool_name) {
            return match self.mcps.call_tool(srv, real_tool, args).await {
                Ok(text) => (
                    ToolExecutionRecord {
                        tool_name: format!("{}:{}", srv.dto.name, real_tool),
                        arguments: args.clone(),
                        ok: true,
                        summary: text.chars().take(240).collect(),
                        navigate_target: Some("mcp-servers".to_string()),
                        image_data_url: None,
                    },
                    text,
                ),
                Err(err) => (
                    ToolExecutionRecord {
                        tool_name: format!("{}:{}", srv.dto.name, real_tool),
                        arguments: args.clone(),
                        ok: false,
                        summary: err.clone(),
                        navigate_target: Some("mcp-servers".to_string()),
                        image_data_url: None,
                    },
                    err,
                ),
            };
        }

        match tool_name {
            "list_local_devices" => {
                let rt = self.edge.clone();
                let devices = tokio::task::spawn_blocking(move || rt.list_local_devices())
                    .await
                    .unwrap_or_default();
                let summary = format!("发现 {} 台本机可用设备", devices.len());
                let output = serde_json::to_string_pretty(&devices).unwrap_or_default();
                (
                    ToolExecutionRecord {
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        ok: true,
                        summary,
                        navigate_target: Some("devices".to_string()),
                        image_data_url: None,
                    },
                    output,
                )
            }
            "list_device_apps" => {
                let device_ref = args
                    .get("device_ref")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let rt = self.edge.clone();
                let dref = device_ref.clone();
                let apps = tokio::task::spawn_blocking(move || rt.list_device_apps(&dref, None))
                    .await
                    .unwrap_or_default();
                let summary = format!("共枚举到 {} 个已安装应用包名", apps.len());
                let output = serde_json::to_string_pretty(&apps).unwrap_or_default();
                (
                    ToolExecutionRecord {
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        ok: !apps.is_empty(),
                        summary,
                        navigate_target: Some("devices".to_string()),
                        image_data_url: None,
                    },
                    output,
                )
            }
            "auto_debug_devices" => {
                let install_missing = args
                    .get("install_missing")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let platforms: Vec<String> = args
                    .get("platforms")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let rt = self.edge.clone();
                let report = tokio::task::spawn_blocking(move || {
                    rt.auto_provision_and_debug(install_missing, &platforms)
                })
                .await
                .ok();
                match report {
                    Some(r) => {
                        let output = serde_json::to_string_pretty(&r).unwrap_or_default();
                        (
                            ToolExecutionRecord {
                                tool_name: tool_name.to_string(),
                                arguments: args.clone(),
                                ok: r.all_connected_ready,
                                summary: r.summary,
                                navigate_target: Some("devices".to_string()),
                                image_data_url: None,
                            },
                            output,
                        )
                    }
                    None => (
                        ToolExecutionRecord {
                            tool_name: tool_name.to_string(),
                            arguments: args.clone(),
                            ok: false,
                            summary: "宿主机依赖检测与自动调试任务异常".to_string(),
                            navigate_target: Some("devices".to_string()),
                            image_data_url: None,
                        },
                        "宿主机依赖检测与自动调试任务异常".to_string(),
                    ),
                }
            }
            "run_env_doctor" => {
                let rt = self.edge.clone();
                let items = tokio::task::spawn_blocking(move || rt.run_env_doctor())
                    .await
                    .unwrap_or_default();
                let ok_count = items.iter().filter(|i| i.status == "ok").count();
                let summary = format!("环境检测完成：{ok_count}/{} 项就绪", items.len());
                let output = serde_json::to_string_pretty(&items).unwrap_or_default();
                (
                    ToolExecutionRecord {
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        ok: true,
                        summary,
                        navigate_target: Some("devices".to_string()),
                        image_data_url: None,
                    },
                    output,
                )
            }
            "capture_device_screen" => {
                let device_ref = args
                    .get("device_ref")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let rt = self.edge.clone();
                let dref = device_ref.clone();
                let obs = tokio::task::spawn_blocking(move || {
                    rt.capture_device_observation(&dref, None, true, 800)
                })
                .await
                .ok();
                match obs {
                    Some(o) if o.ok => {
                        let data_url = (!o.image_b64.is_empty())
                            .then(|| format!("data:{};base64,{}", o.mime_type, o.image_b64));
                        let ui_preview: Vec<Value> = o
                            .ui_tree
                            .iter()
                            .take(30)
                            .map(|n| {
                                json!({
                                    "ref_id": n.ref_id,
                                    "role": n.role,
                                    "text": n.text,
                                    "center": [n.center_x, n.center_y],
                                    "clickable": n.clickable
                                })
                            })
                            .collect();
                        let summary = format!(
                            "已截取 {} 画面 ({}x{}，识别 {} 个控件)",
                            device_ref,
                            o.width,
                            o.height,
                            o.ui_tree.len()
                        );
                        let output = json!({
                            "ok": true,
                            "device_ref": device_ref,
                            "width": o.width,
                            "height": o.height,
                            "ui_tree": ui_preview
                        })
                        .to_string();
                        (
                            ToolExecutionRecord {
                                tool_name: tool_name.to_string(),
                                arguments: args.clone(),
                                ok: true,
                                summary,
                                navigate_target: Some("devices".to_string()),
                                image_data_url: data_url,
                            },
                            output,
                        )
                    }
                    other => {
                        let err = other
                            .and_then(|o| o.error)
                            .unwrap_or_else(|| "设备截屏失败".to_string());
                        (
                            ToolExecutionRecord {
                                tool_name: tool_name.to_string(),
                                arguments: args.clone(),
                                ok: false,
                                summary: err.clone(),
                                navigate_target: Some("devices".to_string()),
                                image_data_url: None,
                            },
                            err,
                        )
                    }
                }
            }
            "control_device" => {
                let device_ref = args
                    .get("device_ref")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let action_type = args
                    .get("action_type")
                    .and_then(Value::as_str)
                    .unwrap_or("tap");
                let cmd = match action_type {
                    "swipe" => ViewportControlAction::ManualPointer {
                        kind: "swipe".to_string(),
                        from_x: args.get("x").and_then(Value::as_f64).unwrap_or(0.5) as f32,
                        from_y: args.get("y").and_then(Value::as_f64).unwrap_or(0.7) as f32,
                        to_x: Some(args.get("to_x").and_then(Value::as_f64).unwrap_or(0.5) as f32),
                        to_y: Some(args.get("to_y").and_then(Value::as_f64).unwrap_or(0.3) as f32),
                        duration_ms: Some(300),
                    },
                    "input_text" => ViewportControlAction::ManualInputText {
                        text: args
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        submit: args.get("submit").and_then(Value::as_bool).unwrap_or(false),
                        clear_first: false,
                    },
                    "key" => ViewportControlAction::ManualKey {
                        key: args
                            .get("key")
                            .and_then(Value::as_str)
                            .unwrap_or("enter")
                            .to_string(),
                    },
                    "navigate_url" => ViewportControlAction::NavigateUrl {
                        url: args
                            .get("url")
                            .and_then(Value::as_str)
                            .unwrap_or("https://example.com")
                            .to_string(),
                        reuse_single_tab: true,
                    },
                    "launch_app" => ViewportControlAction::LaunchApp {
                        bundle_name: args
                            .get("bundle_name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        ability_name: args
                            .get("ability_name")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    },
                    _ => ViewportControlAction::ManualPointer {
                        kind: "tap".to_string(),
                        from_x: args.get("x").and_then(Value::as_f64).unwrap_or(0.5) as f32,
                        from_y: args.get("y").and_then(Value::as_f64).unwrap_or(0.5) as f32,
                        to_x: None,
                        to_y: None,
                        duration_ms: None,
                    },
                };
                let rt = self.edge.clone();
                let dref = device_ref.clone();
                let res = tokio::task::spawn_blocking(move || {
                    rt.execute_device_action(&dref, None, &cmd)
                })
                .await
                .ok();
                match res {
                    Some(r) => (
                        ToolExecutionRecord {
                            tool_name: tool_name.to_string(),
                            arguments: args.clone(),
                            ok: r.ok,
                            summary: r.summary.clone(),
                            navigate_target: Some("devices".to_string()),
                            image_data_url: None,
                        },
                        serde_json::to_string(&r).unwrap_or(r.summary),
                    ),
                    None => (
                        ToolExecutionRecord {
                            tool_name: tool_name.to_string(),
                            arguments: args.clone(),
                            ok: false,
                            summary: "设备操控执行失败".to_string(),
                            navigate_target: Some("devices".to_string()),
                            image_data_url: None,
                        },
                        "设备操控执行失败".to_string(),
                    ),
                }
            }
            "list_requirements" => match self.requirements.list_requirements().await {
                Ok(reqs) => {
                    let brief: Vec<Value> = reqs
                        .iter()
                        .map(|r| {
                            json!({
                                "id": r.id,
                                "title": r.title,
                                "source_type": r.source_type,
                                "cases_count": r.cases.len(),
                                "updated_at": r.updated_at
                            })
                        })
                        .collect();
                    let summary = format!("共查询到 {} 份需求文档", reqs.len());
                    (
                        ToolExecutionRecord {
                            tool_name: tool_name.to_string(),
                            arguments: args.clone(),
                            ok: true,
                            summary,
                            navigate_target: Some("requirements".to_string()),
                            image_data_url: None,
                        },
                        serde_json::to_string_pretty(&brief).unwrap_or_default(),
                    )
                }
                Err(e) => (
                    ToolExecutionRecord {
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        ok: false,
                        summary: e.to_string(),
                        navigate_target: Some("requirements".to_string()),
                        image_data_url: None,
                    },
                    e.to_string(),
                ),
            },
            "list_test_cases" => {
                let req_id = args.get("requirement_id").and_then(Value::as_str);
                match self.requirements.list_test_cases(req_id).await {
                    Ok(cases) => {
                        let summary = format!("共查询到 {} 条测试用例", cases.len());
                        (
                            ToolExecutionRecord {
                                tool_name: tool_name.to_string(),
                                arguments: args.clone(),
                                ok: true,
                                summary,
                                navigate_target: Some("requirements".to_string()),
                                image_data_url: None,
                            },
                            serde_json::to_string_pretty(&cases).unwrap_or_default(),
                        )
                    }
                    Err(e) => (
                        ToolExecutionRecord {
                            tool_name: tool_name.to_string(),
                            arguments: args.clone(),
                            ok: false,
                            summary: e.to_string(),
                            navigate_target: Some("requirements".to_string()),
                            image_data_url: None,
                        },
                        e.to_string(),
                    ),
                }
            }
            "split_requirement_to_cases" => {
                let feishu_url = args
                    .get("feishu_doc_url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let mut title = args
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let mut content = args
                    .get("requirement_text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let mut source_type = "manual".to_string();
                let mut source_uri = None;

                if let Some(url) = feishu_url {
                    match self
                        .feishu_bots
                        .fetch_feishu_doc_content(url, agent.feishu_bot_id.as_deref())
                        .await
                    {
                        Ok((fetched_title, fetched_content)) => {
                            if title.is_empty() {
                                title = fetched_title;
                            }
                            content = fetched_content;
                            source_type = "feishu_docx".to_string();
                            source_uri = Some(url.to_string());
                        }
                        Err(err) => {
                            return (
                                ToolExecutionRecord {
                                    tool_name: tool_name.to_string(),
                                    arguments: args.clone(),
                                    ok: false,
                                    summary: err.to_string(),
                                    navigate_target: Some("requirements".to_string()),
                                    image_data_url: None,
                                },
                                err.to_string(),
                            );
                        }
                    }
                }

                let platform = args
                    .get("platform")
                    .and_then(Value::as_str)
                    .unwrap_or("web")
                    .to_string();
                let platforms: Vec<String> = args
                    .get("platforms")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let target_url = args
                    .get("target_url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();

                match self
                    .requirements
                    .split_and_save_requirement(
                        SplitRequirementRequest {
                            title,
                            content_md: content,
                            source_type,
                            source_uri,
                            default_platform: platform,
                            platforms,
                            default_target_url: target_url,
                            agent_id: Some(agent.id.clone()),
                        },
                        agent.model_id.as_deref(),
                        Some(&agent.system_prompt),
                    )
                    .await
                {
                    Ok(saved) => {
                        let _ = self.events.send(EngineEvent::DataChanged {
                            domain: "requirements".to_string(),
                        });
                        let summary = format!(
                            "已将需求「{}」拆解并保存 {} 条测试用例",
                            saved.title,
                            saved.cases.len()
                        );
                        (
                            ToolExecutionRecord {
                                tool_name: tool_name.to_string(),
                                arguments: args.clone(),
                                ok: true,
                                summary,
                                navigate_target: Some("requirements".to_string()),
                                image_data_url: None,
                            },
                            serde_json::to_string_pretty(&saved).unwrap_or_default(),
                        )
                    }
                    Err(err) => (
                        ToolExecutionRecord {
                            tool_name: tool_name.to_string(),
                            arguments: args.clone(),
                            ok: false,
                            summary: err.to_string(),
                            navigate_target: Some("requirements".to_string()),
                            image_data_url: None,
                        },
                        err.to_string(),
                    ),
                }
            }
            "run_web_test" => {
                let test_case_ids = args
                    .get("test_case_id")
                    .and_then(Value::as_str)
                    .map(|s| vec![s.to_string()])
                    .unwrap_or_default();
                let req = ExecuteWebTestRequest {
                    name: args.get("name").and_then(Value::as_str).map(str::to_string),
                    requirement_id: args
                        .get("requirement_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    test_case_ids,
                    target_url: args
                        .get("target_url")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    assertion: args
                        .get("assertion")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    agent_id: Some(agent.id.clone()),
                    data_plan_id: args
                        .get("data_plan_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                };
                match self.test_runs.execute_web_test(req).await {
                    Ok(detail) => {
                        let _ = self.events.send(EngineEvent::DataChanged {
                            domain: "test_runs".to_string(),
                        });
                        let first_shot = detail
                            .steps
                            .iter()
                            .find_map(|s| s.screenshot_data_url.clone());
                        let summary = format!(
                            "Web 自动化完成 [{}]：{}",
                            detail.run.status, detail.run.verdict
                        );
                        let compact = json!({
                            "run_id": detail.run.id,
                            "status": detail.run.status,
                            "verdict": detail.run.verdict,
                            "steps": detail.steps.iter().map(|s| json!({
                                "title": s.title,
                                "outcome": s.outcome,
                                "detail": s.detail
                            })).collect::<Vec<_>>()
                        })
                        .to_string();
                        (
                            ToolExecutionRecord {
                                tool_name: tool_name.to_string(),
                                arguments: args.clone(),
                                ok: detail.run.status == "passed",
                                summary,
                                navigate_target: Some("test-runs".to_string()),
                                image_data_url: first_shot,
                            },
                            compact,
                        )
                    }
                    Err(err) => (
                        ToolExecutionRecord {
                            tool_name: tool_name.to_string(),
                            arguments: args.clone(),
                            ok: false,
                            summary: err.to_string(),
                            navigate_target: Some("test-runs".to_string()),
                            image_data_url: None,
                        },
                        err.to_string(),
                    ),
                }
            }
            "run_device_test" => {
                let device_ref = args
                    .get("device_ref")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let req = ExecuteDeviceTestRequest {
                    name: args.get("name").and_then(Value::as_str).map(str::to_string),
                    device_ref,
                    test_case_id: args
                        .get("test_case_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    goal: args
                        .get("goal")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    target_url: args
                        .get("target_url")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    target_app_bundle: args
                        .get("target_app_bundle")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    data_plan_id: args
                        .get("data_plan_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    agent_id: Some(agent.id.clone()),
                    mode: args
                        .get("mode")
                        .and_then(Value::as_str)
                        .unwrap_or("turn_based")
                        .to_string(),
                    max_steps: args.get("max_steps").and_then(Value::as_u64).unwrap_or(6) as u8,
                    stream_fps: args.get("stream_fps").and_then(Value::as_u64).unwrap_or(3) as u8,
                    dhash_threshold: args
                        .get("dhash_threshold")
                        .and_then(Value::as_u64)
                        .unwrap_or(4) as u8,
                    hybrid_ui_tree: args.get("hybrid_ui_tree").and_then(Value::as_bool),
                };
                match self
                    .test_runs
                    .execute_device_test(req, agent.model_id.as_deref())
                    .await
                {
                    Ok(detail) => {
                        let _ = self.events.send(EngineEvent::DataChanged {
                            domain: "test_runs".to_string(),
                        });
                        let last_shot = detail
                            .steps
                            .iter()
                            .rev()
                            .find_map(|s| s.screenshot_data_url.clone());
                        let summary = format!(
                            "设备测试完成 [{}]：{}",
                            detail.run.status, detail.run.verdict
                        );
                        let compact = json!({
                            "run_id": detail.run.id,
                            "status": detail.run.status,
                            "verdict": detail.run.verdict,
                            "steps": detail.steps.iter().map(|s| json!({
                                "title": s.title,
                                "outcome": s.outcome,
                                "detail": s.detail
                            })).collect::<Vec<_>>()
                        })
                        .to_string();
                        (
                            ToolExecutionRecord {
                                tool_name: tool_name.to_string(),
                                arguments: args.clone(),
                                ok: detail.run.status == "passed",
                                summary,
                                navigate_target: Some("test-runs".to_string()),
                                image_data_url: last_shot,
                            },
                            compact,
                        )
                    }
                    Err(err) => (
                        ToolExecutionRecord {
                            tool_name: tool_name.to_string(),
                            arguments: args.clone(),
                            ok: false,
                            summary: err.to_string(),
                            navigate_target: Some("test-runs".to_string()),
                            image_data_url: None,
                        },
                        err.to_string(),
                    ),
                }
            }
            "list_test_data_plans" => {
                let req_id = args.get("requirement_id").and_then(Value::as_str);
                match self.test_data.list_plans(req_id).await {
                    Ok(plans) => {
                        let summary = format!("共查询到 {} 份测试数据造数计划", plans.len());
                        (
                            ToolExecutionRecord {
                                tool_name: tool_name.to_string(),
                                arguments: args.clone(),
                                ok: true,
                                summary,
                                navigate_target: Some("requirements".to_string()),
                                image_data_url: None,
                            },
                            serde_json::to_string_pretty(&plans).unwrap_or_default(),
                        )
                    }
                    Err(e) => (
                        ToolExecutionRecord {
                            tool_name: tool_name.to_string(),
                            arguments: args.clone(),
                            ok: false,
                            summary: e.to_string(),
                            navigate_target: Some("requirements".to_string()),
                            image_data_url: None,
                        },
                        e.to_string(),
                    ),
                }
            }
            "import_feishu_test_accounts" => {
                let req = ImportFeishuAccountsRequest {
                    doc_url_or_token: args
                        .get("doc_url_or_token")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    environment: args
                        .get("environment")
                        .and_then(Value::as_str)
                        .unwrap_or("test")
                        .to_string(),
                    default_password: args
                        .get("default_password")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    target_scope_prefix: args
                        .get("target_scope_prefix")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    feishu_bot_id: agent.feishu_bot_id.clone(),
                };
                match self.test_data.import_accounts_from_feishu_doc(req).await {
                    Ok(res) => {
                        let summary = format!(
                            "已从飞书文档「{}」解析 {} 个{}环境账号（新增加密 {}，复用 {}）",
                            res.doc_title, res.parsed_count, res.environment, res.created_count, res.reused_count
                        );
                        (
                            ToolExecutionRecord {
                                tool_name: tool_name.to_string(),
                                arguments: json!({
                                    "doc_url_or_token": args.get("doc_url_or_token"),
                                    "environment": args.get("environment")
                                }),
                                ok: true,
                                summary,
                                navigate_target: Some("requirements".to_string()),
                                image_data_url: None,
                            },
                            serde_json::to_string_pretty(&res).unwrap_or_default(),
                        )
                    }
                    Err(e) => (
                        ToolExecutionRecord {
                            tool_name: tool_name.to_string(),
                            arguments: json!({ "doc_url_or_token": args.get("doc_url_or_token") }),
                            ok: false,
                            summary: e.to_string(),
                            navigate_target: Some("requirements".to_string()),
                            image_data_url: None,
                        },
                        e.to_string(),
                    ),
                }
            }
            "generate_test_data_plan" => {
                let req = GenerateTestDataPlanRequest {
                    requirement_id: args
                        .get("requirement_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    name: args.get("name").and_then(Value::as_str).map(str::to_string),
                    environment: args
                        .get("environment")
                        .and_then(Value::as_str)
                        .unwrap_or("test")
                        .to_string(),
                    account_source_doc_url: args
                        .get("account_source_doc_url")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    default_password: args
                        .get("default_password")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    test_case_ids: args
                        .get("test_case_ids")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                    agent_id: Some(agent.id.clone()),
                    extra_instructions: args
                        .get("extra_instructions")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                };
                match self.test_data.generate_plan_for_requirement(req).await {
                    Ok(detail) => {
                        let summary = format!(
                            "已生成造数计划「{}」（{} 条造数任务，{} 个账号角色）",
                            detail.plan.name,
                            detail.items.len(),
                            detail.plan.account_bindings.len()
                        );
                        (
                            ToolExecutionRecord {
                                tool_name: tool_name.to_string(),
                                arguments: json!({
                                    "requirement_id": args.get("requirement_id"),
                                    "environment": args.get("environment")
                                }),
                                ok: true,
                                summary,
                                navigate_target: Some("requirements".to_string()),
                                image_data_url: None,
                            },
                            serde_json::to_string_pretty(&detail).unwrap_or_default(),
                        )
                    }
                    Err(e) => (
                        ToolExecutionRecord {
                            tool_name: tool_name.to_string(),
                            arguments: json!({ "requirement_id": args.get("requirement_id") }),
                            ok: false,
                            summary: e.to_string(),
                            navigate_target: Some("requirements".to_string()),
                            image_data_url: None,
                        },
                        e.to_string(),
                    ),
                }
            }
            "execute_test_data_plan" => {
                let req = ExecuteTestDataPlanRequest {
                    plan_id: args
                        .get("plan_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    item_ids: args
                        .get("item_ids")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                    web_target_url: args
                        .get("web_target_url")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    web_headless: args.get("web_headless").and_then(Value::as_bool),
                    device_ref: args
                        .get("device_ref")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    target_app_bundle: args
                        .get("target_app_bundle")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    agent_id: Some(agent.id.clone()),
                    auto_sync_feishu: args
                        .get("auto_sync_feishu")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    feishu_bot_id: agent.feishu_bot_id.clone(),
                };
                match self.test_data.execute_plan(req).await {
                    Ok(detail) => {
                        let summary = format!(
                            "造数执行完成 [{}]：就绪 {}/{} 项",
                            detail.plan.status, detail.plan.ready_items, detail.plan.total_items
                        );
                        (
                            ToolExecutionRecord {
                                tool_name: tool_name.to_string(),
                                arguments: args.clone(),
                                ok: detail.plan.failed_items == 0,
                                summary,
                                navigate_target: Some("requirements".to_string()),
                                image_data_url: None,
                            },
                            serde_json::to_string_pretty(&detail).unwrap_or_default(),
                        )
                    }
                    Err(e) => (
                        ToolExecutionRecord {
                            tool_name: tool_name.to_string(),
                            arguments: args.clone(),
                            ok: false,
                            summary: e.to_string(),
                            navigate_target: Some("requirements".to_string()),
                            image_data_url: None,
                        },
                        e.to_string(),
                    ),
                }
            }
            "publish_data_plan_to_feishu" => {
                let req = PublishDataPlanFeishuRequest {
                    plan_id: args
                        .get("plan_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    feishu_bot_id: agent.feishu_bot_id.clone(),
                    existing_doc_token: args
                        .get("existing_doc_token")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    title: args.get("title").and_then(Value::as_str).map(str::to_string),
                };
                match self.test_data.publish_plan_to_feishu(req).await {
                    Ok(res) => (
                        ToolExecutionRecord {
                            tool_name: tool_name.to_string(),
                            arguments: args.clone(),
                            ok: res.synced_to_feishu,
                            summary: res.message.clone(),
                            navigate_target: Some("requirements".to_string()),
                            image_data_url: None,
                        },
                        serde_json::to_string_pretty(&res).unwrap_or_default(),
                    ),
                    Err(e) => (
                        ToolExecutionRecord {
                            tool_name: tool_name.to_string(),
                            arguments: args.clone(),
                            ok: false,
                            summary: e.to_string(),
                            navigate_target: Some("requirements".to_string()),
                            image_data_url: None,
                        },
                        e.to_string(),
                    ),
                }
            }
            "list_test_runs" => match self.test_runs.list_runs(10).await {
                Ok(runs) => {
                    let summary = format!("共查询到最近 {} 条自动化测试记录", runs.len());
                    (
                        ToolExecutionRecord {
                            tool_name: tool_name.to_string(),
                            arguments: args.clone(),
                            ok: true,
                            summary,
                            navigate_target: Some("test-runs".to_string()),
                            image_data_url: None,
                        },
                        serde_json::to_string_pretty(&runs).unwrap_or_default(),
                    )
                }
                Err(e) => (
                    ToolExecutionRecord {
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        ok: false,
                        summary: e.to_string(),
                        navigate_target: Some("test-runs".to_string()),
                        image_data_url: None,
                    },
                    e.to_string(),
                ),
            },
            "save_custom_script" => {
                let rel = args
                    .get("relative_path")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let content = args.get("content").and_then(Value::as_str).unwrap_or("");
                match self.storage.resolve_custom_script(rel) {
                    Ok(target) => {
                        let write_res = target
                            .parent()
                            .map(fs::create_dir_all)
                            .transpose()
                            .and_then(|_| fs::write(&target, content));
                        match write_res {
                            Ok(()) => {
                                let p = target.to_string_lossy().to_string();
                                let summary = format!("已保存脚本到受控目录：{p}");
                                (
                                    ToolExecutionRecord {
                                        tool_name: tool_name.to_string(),
                                        arguments: args.clone(),
                                        ok: true,
                                        summary: summary.clone(),
                                        navigate_target: None,
                                        image_data_url: None,
                                    },
                                    summary,
                                )
                            }
                            Err(err) => {
                                let msg = format!("写入脚本失败：{err}");
                                (
                                    ToolExecutionRecord {
                                        tool_name: tool_name.to_string(),
                                        arguments: args.clone(),
                                        ok: false,
                                        summary: msg.clone(),
                                        navigate_target: None,
                                        image_data_url: None,
                                    },
                                    msg,
                                )
                            }
                        }
                    }
                    Err(err) => (
                        ToolExecutionRecord {
                            tool_name: tool_name.to_string(),
                            arguments: args.clone(),
                            ok: false,
                            summary: err.clone(),
                            navigate_target: None,
                            image_data_url: None,
                        },
                        err,
                    ),
                }
            }
            "write_workspace_file" => {
                let rel = args
                    .get("relative_path")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let content = args.get("content").and_then(Value::as_str).unwrap_or("");
                match self.storage.resolve_workspace_file(rel) {
                    Ok(target) => {
                        let write_res = target
                            .parent()
                            .map(fs::create_dir_all)
                            .transpose()
                            .and_then(|_| fs::write(&target, content));
                        match write_res {
                            Ok(()) => {
                                let p = target.to_string_lossy().to_string();
                                let summary = format!("已写入工作区文件：{p}");
                                (
                                    ToolExecutionRecord {
                                        tool_name: tool_name.to_string(),
                                        arguments: args.clone(),
                                        ok: true,
                                        summary: summary.clone(),
                                        navigate_target: None,
                                        image_data_url: None,
                                    },
                                    summary,
                                )
                            }
                            Err(err) => {
                                let msg = format!("写入工作区文件失败：{err}");
                                (
                                    ToolExecutionRecord {
                                        tool_name: tool_name.to_string(),
                                        arguments: args.clone(),
                                        ok: false,
                                        summary: msg.clone(),
                                        navigate_target: None,
                                        image_data_url: None,
                                    },
                                    msg,
                                )
                            }
                        }
                    }
                    Err(err) => (
                        ToolExecutionRecord {
                            tool_name: tool_name.to_string(),
                            arguments: args.clone(),
                            ok: false,
                            summary: err.clone(),
                            navigate_target: None,
                            image_data_url: None,
                        },
                        err,
                    ),
                }
            }
            _ => (
                ToolExecutionRecord {
                    tool_name: tool_name.to_string(),
                    arguments: args.clone(),
                    ok: false,
                    summary: format!("未知工具: {tool_name}"),
                    navigate_target: None,
                    image_data_url: None,
                },
                format!("未知工具: {tool_name}"),
            ),
        }
    }

    /// 当用户尚未配置大模型 API Key 时，按当前 Agent 功能与指令意图直接执行本地真实功能工具，保证开箱即用。
    async fn run_deterministic_fallback(
        &self,
        agent: &AgentDto,
        user_input: &str,
        bound_skills: &[crate::skills::SkillDto],
    ) -> (String, Vec<ToolExecutionRecord>) {
        let empty_mcp = HashMap::new();
        let lower = user_input.to_ascii_lowercase();

        // 1. 设备扫描 / 诊断意图
        if lower.contains("环境") || lower.contains("doctor") || lower.contains("诊断") {
            let (rec, _) = self
                .dispatch_tool(agent, "run_env_doctor", &json!({}), &empty_mcp)
                .await;
            return (
                format!(
                    "【{}】已执行本机环境诊断：{}\n（提示：前往「模型配置」添加大模型后可解锁完整自然语言多轮编排。）",
                    agent.name, rec.summary
                ),
                vec![rec],
            );
        }

        if agent.category == "device"
            || lower.contains("设备")
            || lower.contains("手机")
            || lower.contains("扫描")
        {
            let rt = self.edge.clone();
            let devices = tokio::task::spawn_blocking(move || rt.list_local_devices())
                .await
                .unwrap_or_default();
            let list_text = if devices.is_empty() {
                "当前未检测到在线设备。".to_string()
            } else {
                devices
                    .iter()
                    .map(|d| format!("- {} ({}) [{}]", d.display_name, d.platform, d.edge_ref))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let rec = ToolExecutionRecord {
                tool_name: "list_local_devices".to_string(),
                arguments: json!({}),
                ok: true,
                summary: format!("发现 {} 台本机设备", devices.len()),
                navigate_target: Some("devices".to_string()),
                image_data_url: None,
            };
            return (
                format!(
                    "【{}】已扫描本机设备：\n{list_text}\n\n提示：在「模型配置」配置大模型后，可直接用自然语言控制设备点击、输入和自动化巡检。",
                    agent.name
                ),
                vec![rec],
            );
        }

        // 2. 需求拆分 Agent 意图：直接拆分并落库
        if agent.category == "prd"
            || user_input.contains("拆分")
            || user_input.contains("需求")
            || user_input.contains("生成用例")
        {
            if lower.contains("查看需求") || lower.contains("需求列表") {
                let (rec, raw) = self
                    .dispatch_tool(agent, "list_requirements", &json!({}), &empty_mcp)
                    .await;
                return (format!("【{}】{}\n```json\n{}\n```", agent.name, rec.summary, raw), vec![rec]);
            }
            let feishu_url = extract_first_http_url(user_input)
                .filter(|u| u.contains("feishu") || u.contains("lark"));
            let args = if let Some(url) = feishu_url {
                json!({ "feishu_doc_url": url, "platform": "web" })
            } else {
                json!({
                    "title": user_input.lines().next().unwrap_or("新需求").chars().take(36).collect::<String>(),
                    "requirement_text": user_input,
                    "platform": "web"
                })
            };
            let (rec, _) = self
                .dispatch_tool(agent, "split_requirement_to_cases", &args, &empty_mcp)
                .await;
            return (
                format!(
                    "【{}】{}\n已写入本地「需求拆分与用例」模块，可点击卡片直接查看思维导图与用例详情。\n（当前为离线结构化拆分模式，配置大模型后可获得更细粒度的 AI 拆解。）",
                    agent.name, rec.summary
                ),
                vec![rec],
            );
        }

        // 3. 测试自动化 Agent 意图：直接跑 URL 或查询最近运行记录
        if agent.category == "test" || user_input.contains("测试") || user_input.contains("运行") {
            if let Some(url) = extract_first_http_url(user_input) {
                let (rec, _) = self
                    .dispatch_tool(
                        agent,
                        "run_web_test",
                        &json!({ "target_url": url, "assertion": "status_ok" }),
                        &empty_mcp,
                    )
                    .await;
                return (
                    format!("【{}】已对 `{url}` 执行本地 Playwright 自动化测试：\n{}", agent.name, rec.summary),
                    vec![rec],
                );
            }
            let (rec, _) = self
                .dispatch_tool(agent, "list_test_runs", &json!({}), &empty_mcp)
                .await;
            return (
                format!(
                    "【{}】{}\n你可以直接发送一个 `http(s)://...` 网址让我立刻执行 Playwright 自动化测试，或先前往「模型配置」配置大模型以启用全自动用例编排。",
                    agent.name, rec.summary
                ),
                vec![rec],
            );
        }

        let skill_names: Vec<&str> = bound_skills.iter().map(|s| s.name.as_str()).collect();
        (
            format!(
                "【{}】已收到你的消息！\n当前客户端尚未配置大模型（已加载 SKILL：{}）。\n你可以：\n1. 前往左侧「模型配置」添加 OpenAI / DeepSeek / Anthropic / Gemini / Ollama 模型开启完整 AI 对话与 MCP 工具调用；\n2. 或直接对我发送快捷指令：如「扫描设备」「环境诊断」「拆分需求：...」「测试 https://example.com」。",
                agent.name,
                if skill_names.is_empty() {
                    "无".to_string()
                } else {
                    skill_names.join("、")
                }
            ),
            Vec::new(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    async fn insert_message(
        &self,
        agent_id: &str,
        role: &str,
        content: &str,
        source: &str,
        feishu_chat_id: Option<&str>,
        feishu_sender_name: Option<&str>,
        tool_calls: &[ToolExecutionRecord],
    ) -> EngineResult<ChatMessageDto> {
        let id = format!("msg_{}", ulid::Ulid::generate());
        let now = Utc::now().to_rfc3339();
        let tc_json = if tool_calls.is_empty() {
            None
        } else {
            Some(serde_json::to_string(tool_calls).unwrap_or_else(|_| "[]".to_string()))
        };

        sqlx::query(
            "INSERT INTO agent_chat_messages
             (id, agent_id, role, content, source, feishu_chat_id, feishu_sender_name, tool_calls_json, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(agent_id)
        .bind(role)
        .bind(content)
        .bind(source)
        .bind(feishu_chat_id)
        .bind(feishu_sender_name)
        .bind(&tc_json)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        Ok(ChatMessageDto {
            id,
            agent_id: agent_id.to_string(),
            role: role.to_string(),
            content: content.to_string(),
            source: source.to_string(),
            feishu_chat_id: feishu_chat_id.map(str::to_string),
            feishu_sender_name: feishu_sender_name.map(str::to_string),
            tool_calls: tool_calls.to_vec(),
            created_at: now,
        })
    }
}

fn build_builtin_tools_for_category(category: &str) -> Vec<LlmToolSpec> {
    let tool_list_devices = LlmToolSpec {
        name: "list_local_devices".to_string(),
        description: "扫描并列出本机在线的 Android/HarmonyOS 真机、宿主机桌面 PC 及浏览器设备。".to_string(),
        parameters: json!({ "type": "object", "properties": {} }),
    };
    let tool_env_doctor = LlmToolSpec {
        name: "run_env_doctor".to_string(),
        description: "检测本机 adb、hdc、ffmpeg、scrcpy、node 等依赖工具链状态。".to_string(),
        parameters: json!({ "type": "object", "properties": {} }),
    };
    let tool_auto_debug = LlmToolSpec {
        name: "auto_debug_devices".to_string(),
        description: "检测宿主机自动化测试所需工具包是否齐备，可按已连接设备自动安装缺失依赖（如 hdc/adb/chromium/ffmpeg/scrcpy）并自动调试设备通讯（截屏/控件树/包管理验证）。".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "install_missing": { "type": "boolean", "description": "是否自动安装缺失的自动化工具包" },
                "platforms": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "可选：额外指定要检查/准备的平台（如 harmony, android, web, ios）"
                }
            }
        }),
    };
    let tool_capture = LlmToolSpec {
        name: "capture_device_screen".to_string(),
        description: "采集指定本机设备的实时屏幕画面与剪枝控件树。".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "device_ref": { "type": "string", "description": "设备标识 edge_ref，可先调用 list_local_devices 获取" }
            },
            "required": ["device_ref"]
        }),
    };
    let tool_list_device_apps = LlmToolSpec {
        name: "list_device_apps".to_string(),
        description: "枚举指定 HarmonyOS / Android 真机上已安装的应用包名（第三方应用排在前面）。".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "device_ref": { "type": "string", "description": "目标设备 edge_ref，如 harmony:3AP022..." }
            },
            "required": ["device_ref"]
        }),
    };
    let tool_control = LlmToolSpec {
        name: "control_device".to_string(),
        description: "对本机指定设备执行点击(tap)、滑动(swipe)、输入文本(input_text)、按键(key)、打开链接(navigate_url)或启动应用(launch_app)。".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "device_ref": { "type": "string" },
                "action_type": { "type": "string", "enum": ["tap", "swipe", "input_text", "key", "navigate_url", "launch_app"] },
                "x": { "type": "number" },
                "y": { "type": "number" },
                "to_x": { "type": "number" },
                "to_y": { "type": "number" },
                "text": { "type": "string" },
                "submit": { "type": "boolean" },
                "key": { "type": "string" },
                "url": { "type": "string" },
                "bundle_name": { "type": "string", "description": "launch_app 时的应用包名，如 com.yangcong345.math" },
                "ability_name": { "type": "string", "description": "可选：鸿蒙主入口 Ability 名称，留空自动识别" }
            },
            "required": ["device_ref", "action_type"]
        }),
    };
    let tool_list_reqs = LlmToolSpec {
        name: "list_requirements".to_string(),
        description: "查询本地已保存的所有需求文档及关联测试用例数量。".to_string(),
        parameters: json!({ "type": "object", "properties": {} }),
    };
    let tool_list_cases = LlmToolSpec {
        name: "list_test_cases".to_string(),
        description: "查询本地测试用例列表，可按 requirement_id 筛选。".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "requirement_id": { "type": "string" }
            }
        }),
    };
    let tool_split_req = LlmToolSpec {
        name: "split_requirement_to_cases".to_string(),
        description: "将产品需求正文、Markdown 或飞书文档链接拆分为思维导图和多平台结构化测试用例并保存到本地工作台。".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "title": { "type": "string", "description": "需求标题" },
                "requirement_text": { "type": "string", "description": "需求正文内容（若传 feishu_doc_url 可留空）" },
                "feishu_doc_url": { "type": "string", "description": "可选：飞书 Docx 或 Wiki 链接" },
                "platform": { "type": "string", "enum": ["web", "android", "harmony", "ios", "desktop_macos", "desktop_windows", "desktop_linux"] },
                "platforms": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "多选目标测试平台，例如 [\"web\", \"harmony\", \"android\"]"
                },
                "target_url": { "type": "string", "description": "可选：Web 测试目标 URL" }
            }
        }),
    };
    let tool_run_web = LlmToolSpec {
        name: "run_web_test".to_string(),
        description: "调用本地 Chromium + Playwright 执行 Web 测试用例自动化测试并截图留证。".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "test_case_id": { "type": "string", "description": "单条测试用例 ID" },
                "requirement_id": { "type": "string", "description": "批量运行某需求下所有用例" },
                "target_url": { "type": "string", "description": "待测 URL（http/https）" },
                "assertion": { "type": "string", "description": "断言：status_ok / title_equals:... / visible_text:... / url_contains:..." }
            }
        }),
    };
    let tool_run_device = LlmToolSpec {
        name: "run_device_test".to_string(),
        description: "在指定本机真机或桌面 PC 设备上通过 ADK-Rust Agent-Loop 执行自动化测试，支持屏幕截图+控件树(turn_based)与 Skydive 混合实时流(realtime_stream)双模式。".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "device_ref": { "type": "string", "description": "目标设备 edge_ref" },
                "test_case_id": { "type": "string" },
                "goal": { "type": "string", "description": "自然语言测试目标" },
                "target_url": { "type": "string" },
                "mode": { "type": "string", "enum": ["turn_based", "realtime_stream"], "description": "感知模式：turn_based(屏幕截图+控件树) 或 realtime_stream(Skydive 实时流)" },
                "max_steps": { "type": "integer" },
                "stream_fps": { "type": "integer" },
                "dhash_threshold": { "type": "integer" }
            },
            "required": ["device_ref"]
        }),
    };
    let tool_list_runs = LlmToolSpec {
        name: "list_test_runs".to_string(),
        description: "查看最近执行的自动化测试运行记录与通过/失败结论。".to_string(),
        parameters: json!({ "type": "object", "properties": {} }),
    };

    let tool_save_script = LlmToolSpec {
        name: "save_custom_script".to_string(),
        description: "将生成的自动化或辅助脚本安全保存到 ~/ai-workbench/scripts/custom/ 下（仅接受相对路径，严禁越界）。".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "relative_path": { "type": "string", "description": "相对路径，例如 my_check.mjs" },
                "content": { "type": "string", "description": "脚本文本内容" }
            },
            "required": ["relative_path", "content"]
        }),
    };
    let tool_write_ws = LlmToolSpec {
        name: "write_workspace_file".to_string(),
        description: "在受控沙箱 ~/ai-workbench/workspace/ 下写入文件或报告（仅接受相对路径，严禁越界）。".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "relative_path": { "type": "string", "description": "相对路径，例如 reports/summary.md" },
                "content": { "type": "string", "description": "文件内容" }
            },
            "required": ["relative_path", "content"]
        }),
    };

    let tool_list_data_plans = LlmToolSpec {
        name: "list_test_data_plans".to_string(),
        description: "查询本地已保存的测试数据造数计划与就绪进度（可按 requirement_id 过滤）。".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "requirement_id": { "type": "string" }
            }
        }),
    };
    let tool_import_feishu_accounts = LlmToolSpec {
        name: "import_feishu_test_accounts".to_string(),
        description: "从飞书测试账号文档（Docx/Wiki）解析指定环境（如 test）的账号清单，并使用 AES-256-GCM 批量加密入库本地测试凭据库。".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "doc_url_or_token": { "type": "string", "description": "飞书测试账号文档链接或 token" },
                "environment": { "type": "string", "enum": ["test", "staging", "prod", "all"] },
                "default_password": { "type": "string", "description": "统一默认密码（将立即加密落库，绝不明文落日志）" },
                "target_scope_prefix": { "type": "string" }
            },
            "required": ["doc_url_or_token", "default_password"]
        }),
    };
    let tool_gen_data_plan = LlmToolSpec {
        name: "generate_test_data_plan".to_string(),
        description: "依据需求与测试用例，调用当前挂载的 MCP/SKILL 规划跨系统造数步骤（备授课建课布置、多梯度学生作答/自学等）与加密账号角色映射。".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "requirement_id": { "type": "string" },
                "environment": { "type": "string" },
                "account_source_doc_url": { "type": "string" },
                "extra_instructions": { "type": "string" }
            },
            "required": ["requirement_id"]
        }),
    };
    let tool_exec_data_plan = LlmToolSpec {
        name: "execute_test_data_plan".to_string(),
        description: "驱动测试数据构造 Agent 通过已挂载的 MCP 工具、SKILL 与可选真机操作执行造数计划，并记录实造实体与证据。".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "plan_id": { "type": "string" },
                "item_ids": { "type": "array", "items": { "type": "string" } },
                "device_ref": { "type": "string" },
                "target_app_bundle": { "type": "string" },
                "auto_sync_feishu": { "type": "boolean" }
            },
            "required": ["plan_id"]
        }),
    };
    let tool_publish_data_feishu = LlmToolSpec {
        name: "publish_data_plan_to_feishu".to_string(),
        description: "将实造测试数据账本（脱敏账号映射 + 跨系统造数明细 + 实体 ID 证据）落档到飞书云文档并同步本地备份。".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "plan_id": { "type": "string" },
                "existing_doc_token": { "type": "string" },
                "title": { "type": "string" }
            },
            "required": ["plan_id"]
        }),
    };

    match category {
        "prd" => vec![
            tool_split_req,
            tool_list_reqs,
            tool_list_cases,
            tool_list_data_plans,
            tool_write_ws,
        ],
        "data_prep" => vec![
            tool_list_reqs,
            tool_list_cases,
            tool_import_feishu_accounts,
            tool_gen_data_plan,
            tool_list_data_plans,
            tool_exec_data_plan,
            tool_publish_data_feishu,
            tool_list_devices,
            tool_write_ws,
        ],
        "test" => vec![
            tool_list_reqs,
            tool_list_cases,
            tool_list_data_plans,
            tool_list_devices,
            tool_list_device_apps,
            tool_auto_debug,
            tool_run_web,
            tool_run_device,
            tool_list_runs,
            tool_save_script,
            tool_write_ws,
        ],
        "device" | "ops" => vec![
            tool_list_devices,
            tool_list_device_apps,
            tool_capture,
            tool_control,
            tool_env_doctor,
            tool_auto_debug,
            tool_run_device,
            tool_save_script,
        ],
        _ => vec![
            tool_list_devices,
            tool_list_device_apps,
            tool_capture,
            tool_control,
            tool_env_doctor,
            tool_auto_debug,
            tool_list_reqs,
            tool_list_cases,
            tool_split_req,
            tool_import_feishu_accounts,
            tool_gen_data_plan,
            tool_list_data_plans,
            tool_exec_data_plan,
            tool_publish_data_feishu,
            tool_run_web,
            tool_run_device,
            tool_list_runs,
            tool_save_script,
            tool_write_ws,
        ],
    }
}

fn sanitize_adk_agent_name(display_name: &str, agent_id: &str) -> String {
    let slug: String = display_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(28)
        .collect();
    let trimmed = slug.trim_matches('_');
    if !trimmed.is_empty() && trimmed.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        return trimmed.to_string();
    }
    let suffix: String = agent_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(12)
        .collect();
    format!("workbench_agent_{suffix}")
}

fn extract_first_http_url(text: &str) -> Option<String> {
    for part in text.split_whitespace() {
        let trimmed = part.trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | '(' | ')' | '（' | '）' | ',' | '，' | '。'));
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return Some(trimmed.to_string());
        }
    }
    None
}
