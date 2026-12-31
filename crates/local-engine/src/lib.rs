pub mod adk_runtime;
pub mod agent_runtime;
pub mod agents;
pub mod case_edit;
pub mod chat;
pub mod crypto;
pub mod db;
pub mod decision;
pub mod error;
pub mod feishu_bots;
pub mod mcp;
pub mod models;
pub mod requirements;
pub mod skills;
pub mod test_credentials;
pub mod test_data;
pub mod test_runs;
pub mod wasm_assertions;

use std::fs;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use edge_runtime::EdgeRuntime;
use serde::{Deserialize, Serialize};
use shared_protocol::{StoragePathsInfo, WorkbenchStoragePaths};
use sqlx::SqlitePool;
use tokio::sync::broadcast;

use crate::agents::AgentService;
use crate::case_edit::CaseEditService;
use crate::chat::AgentChatService;
use crate::crypto::SecretCipher;
use crate::db::{open_in_memory_pool, open_sqlite_pool, seed_builtin_defaults};
use crate::decision::DecisionService;
use crate::error::{EngineError, EngineResult};
use crate::feishu_bots::{
    FeishuAgentDispatcher, FeishuBotConnStatusDto, FeishuBotService, FeishuIncomingMessage,
};
use crate::mcp::McpService;
use crate::models::ModelService;
use crate::requirements::RequirementService;
use crate::skills::SkillService;
use crate::test_credentials::TestCredentialService;
use crate::test_data::TestDataService;
use crate::test_runs::TestRunService;

/// 提前安装 rustls ring CryptoProvider，确保 reqwest 与 tokio-tungstenite TLS 握手稳定。
#[allow(deprecated)]
pub fn init_tls_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineEvent {
    ChatUpdated {
        agent_id: String,
    },
    FeishuBotStatus {
        status: FeishuBotConnStatusDto,
    },
    DataChanged {
        domain: String,
    },
    TestDataPlanProgress {
        requirement_id: String,
        stage: String,
        percent: i32,
        message: String,
        detail: Option<String>,
    },
}

struct BoundAgentFeishuDispatcher {
    agents: AgentService,
    chat: AgentChatService,
}

#[async_trait]
impl FeishuAgentDispatcher for BoundAgentFeishuDispatcher {
    async fn handle_feishu_message(&self, msg: FeishuIncomingMessage) -> String {
        let bound_agent = match self.agents.get_agent_by_feishu_bot(&msg.bot_id).await {
            Ok(Some(a)) => a,
            Ok(None) => {
                return "当前飞书机器人尚未绑定到任何 Agent。\n请在 AI Workbench 桌面客户端的「飞书机器人管理」或「Agent 管理」中将其绑定到对应功能的 Agent 后再开始对话。".to_string();
            }
            Err(err) => {
                return format!("查询机器人绑定的 Agent 失败：{err}");
            }
        };

        if !bound_agent.enabled {
            return format!(
                "当前绑定的 Agent「{}」已停用，请先在桌面客户端启用后再试。",
                bound_agent.name
            );
        }

        let sender_label = msg
            .sender_open_id
            .as_deref()
            .map(|oid| {
                if oid.len() > 8 {
                    format!("飞书用户({}…{})", &oid[..4], &oid[oid.len() - 4..])
                } else {
                    "飞书用户".to_string()
                }
            })
            .unwrap_or_else(|| "飞书用户".to_string());

        match self
            .chat
            .send_message(
                &bound_agent.id,
                &msg.text,
                "feishu",
                Some(&msg.chat_id),
                Some(&sender_label),
            )
            .await
        {
            Ok(res) => {
                let mut reply = res.assistant_message.content;
                if !res.assistant_message.tool_calls.is_empty() {
                    let tool_lines: Vec<String> = res
                        .assistant_message
                        .tool_calls
                        .iter()
                        .map(|t| {
                            let mark = if t.ok { "✅" } else { "⚠️" };
                            format!("{mark} [{}] {}", t.tool_name, t.summary)
                        })
                        .collect();
                    reply = format!("{}\n\n执行摘要：\n{}", reply, tool_lines.join("\n"));
                }
                reply
            }
            Err(err) => format!("Agent「{}」处理失败：{err}", bound_agent.name),
        }
    }
}

/// 纯本地桌面端核心引擎：封装 SQLite 持久化、设备运行时、模型/SKILL/MCP/Agent/需求/自动化测试与多飞书机器人长连接。
#[derive(Clone)]
pub struct LocalEngine {
    pub storage: WorkbenchStoragePaths,
    pub pool: SqlitePool,
    pub edge: EdgeRuntime,
    pub models: ModelService,
    pub decision: DecisionService,
    pub skills: SkillService,
    pub mcps: McpService,
    pub agents: AgentService,
    pub feishu_bots: FeishuBotService,
    pub requirements: RequirementService,
    pub case_edit: CaseEditService,
    pub test_credentials: TestCredentialService,
    pub test_data: TestDataService,
    pub test_runs: TestRunService,
    pub chat: AgentChatService,
    events: broadcast::Sender<EngineEvent>,
}

impl LocalEngine {
    /// 以统一受控存储根目录（默认 `~/ai-workbench`）启动本地核心引擎。
    /// `key_fallback_dir` 仅用于在无系统钥匙串环境下兜底保存主密钥文件，与 `~/ai-workbench` 物理隔离。
    pub async fn open(
        storage: WorkbenchStoragePaths,
        key_fallback_dir: &Path,
        edge: EdgeRuntime,
    ) -> EngineResult<Self> {
        load_dotenv_best_effort();
        storage.clean_tmp_dir();
        let db_path = storage.db_path();
        let pool = open_sqlite_pool(&db_path).await?;
        let cipher = SecretCipher::load_or_create(key_fallback_dir, edge.credential_store().as_ref());
        seed_builtin_defaults(&pool, &cipher).await?;
        Ok(Self::from_parts(storage, pool, edge, cipher))
    }

    pub async fn open_in_memory(
        storage: WorkbenchStoragePaths,
        edge: EdgeRuntime,
        master_secret: &str,
    ) -> EngineResult<Self> {
        let pool = open_in_memory_pool().await?;
        let cipher = SecretCipher::from_master_material(master_secret);
        seed_builtin_defaults(&pool, &cipher).await?;
        Ok(Self::from_parts(storage, pool, edge, cipher))
    }

    fn from_parts(
        storage: WorkbenchStoragePaths,
        pool: SqlitePool,
        edge: EdgeRuntime,
        cipher: SecretCipher,
    ) -> Self {
        let (events, _) = broadcast::channel(256);
        let models = ModelService::new(pool.clone(), cipher.clone());
        let decision = DecisionService::new(models.clone());
        let skills = SkillService::new(pool.clone(), storage.clone());
        let mcps = McpService::new(pool.clone(), cipher.clone());
        let agents = AgentService::new(pool.clone());
        let feishu_bots = FeishuBotService::new(pool.clone(), cipher.clone(), events.clone());
        let test_credentials = TestCredentialService::new(pool.clone(), cipher);
        let requirements = RequirementService::new(
            pool.clone(),
            storage.clone(),
            models.clone(),
            skills.clone(),
            mcps.clone(),
            feishu_bots.clone(),
            events.clone(),
        );
        let case_edit = CaseEditService::new(pool.clone(), models.clone(), requirements.clone());
        let test_data = TestDataService::new(
            pool.clone(),
            storage.clone(),
            edge.clone(),
            requirements.clone(),
            models.clone(),
            skills.clone(),
            mcps.clone(),
            test_credentials.clone(),
            feishu_bots.clone(),
            events.clone(),
        );
        let test_runs = TestRunService::new(
            pool.clone(),
            storage.clone(),
            edge.clone(),
            requirements.clone(),
            models.clone(),
            skills.clone(),
            mcps.clone(),
            test_credentials.clone(),
            test_data.clone(),
            feishu_bots.clone(),
            events.clone(),
        );
        let chat = AgentChatService::new(
            pool.clone(),
            storage.clone(),
            agents.clone(),
            skills.clone(),
            mcps.clone(),
            models.clone(),
            requirements.clone(),
            test_data.clone(),
            test_runs.clone(),
            feishu_bots.clone(),
            edge.clone(),
            events.clone(),
        );

        feishu_bots.set_dispatcher(Arc::new(BoundAgentFeishuDispatcher {
            agents: agents.clone(),
            chat: chat.clone(),
        }));

        Self {
            storage,
            pool,
            edge,
            models,
            decision,
            skills,
            mcps,
            agents,
            feishu_bots,
            requirements,
            case_edit,
            test_credentials,
            test_data,
            test_runs,
            chat,
            events,
        }
    }

    pub fn storage_info(&self) -> StoragePathsInfo {
        self.storage.info()
    }

    /// 导出文件（如思维导图 `.mm`、测试报告），严格限制写入 `~/ai-workbench/exports/`。
    pub fn export_file(&self, filename: &str, content: &str) -> EngineResult<String> {
        let target = self
            .storage
            .resolve_export_file(filename)
            .map_err(EngineError::BadRequest)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| EngineError::Internal(format!("无法创建导出目录: {e}")))?;
        }
        fs::write(&target, content)
            .map_err(|e| EngineError::Internal(format!("写入导出文件失败: {e}")))?;
        Ok(target.to_string_lossy().to_string())
    }

    /// 保存自定义脚本，严格限制写入 `~/ai-workbench/scripts/custom/`。
    pub fn save_custom_script(&self, relative_path: &str, content: &str) -> EngineResult<String> {
        let target = self
            .storage
            .resolve_custom_script(relative_path)
            .map_err(EngineError::BadRequest)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| EngineError::Internal(format!("无法创建脚本目录: {e}")))?;
        }
        fs::write(&target, content)
            .map_err(|e| EngineError::Internal(format!("写入脚本文件失败: {e}")))?;
        Ok(target.to_string_lossy().to_string())
    }

    /// 写入工作区文件，严格限制在 `~/ai-workbench/workspace/`。
    pub fn write_workspace_file(&self, relative_path: &str, content: &str) -> EngineResult<String> {
        let target = self
            .storage
            .resolve_workspace_file(relative_path)
            .map_err(EngineError::BadRequest)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| EngineError::Internal(format!("无法创建工作区子目录: {e}")))?;
        }
        fs::write(&target, content)
            .map_err(|e| EngineError::Internal(format!("写入工作区文件失败: {e}")))?;
        Ok(target.to_string_lossy().to_string())
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<EngineEvent> {
        self.events.subscribe()
    }

    pub async fn start_background_services(&self) {
        self.feishu_bots.sync_all_connections().await;
    }

    /// 通过指定或默认飞书机器人拉取飞书 Docx/Wiki 正文后拆分为思维导图与多平台测试用例并保存。
    pub async fn split_feishu_requirement(
        &self,
        doc_url_or_token: &str,
        default_platform: &str,
        platforms: Vec<String>,
        default_target_url: &str,
        feishu_bot_id: Option<&str>,
        agent_id: Option<&str>,
    ) -> EngineResult<crate::requirements::RequirementDto> {
        let (title, content) = self
            .feishu_bots
            .fetch_feishu_doc_content(doc_url_or_token, feishu_bot_id)
            .await?;

        let (model_id, prompt) = if let Some(aid) = agent_id.filter(|s| !s.trim().is_empty()) {
            match self.agents.get_agent(aid).await {
                Ok(a) => (a.model_id, Some(a.system_prompt)),
                Err(_) => (None, None),
            }
        } else {
            (None, None)
        };

        let saved = self
            .requirements
            .split_and_save_requirement(
                crate::requirements::SplitRequirementRequest {
                    title,
                    content_md: content,
                    source_type: "feishu_docx".to_string(),
                    source_uri: Some(doc_url_or_token.trim().to_string()),
                    default_platform: default_platform.to_string(),
                    platforms,
                    default_target_url: default_target_url.to_string(),
                    agent_id: agent_id.map(str::to_string),
                },
                model_id.as_deref(),
                prompt.as_deref(),
            )
            .await?;
        let _ = self.events.send(EngineEvent::DataChanged {
            domain: "requirements".to_string(),
        });
        Ok(saved)
    }

    /// 供测试与飞书模拟分发直接调用同一条机器人 -> Agent 路由链路。
    pub async fn simulate_feishu_incoming_message(
        &self,
        bot_id: &str,
        chat_id: &str,
        text: &str,
    ) -> String {
        let dispatcher = BoundAgentFeishuDispatcher {
            agents: self.agents.clone(),
            chat: self.chat.clone(),
        };
        dispatcher
            .handle_feishu_message(FeishuIncomingMessage {
                bot_id: bot_id.to_string(),
                event_id: format!("sim_{}", ulid::Ulid::generate()),
                message_id: format!("sim_msg_{}", ulid::Ulid::generate()),
                chat_id: chat_id.to_string(),
                chat_type: "p2p".to_string(),
                sender_open_id: Some("ou_test_feishu_user".to_string()),
                text: text.to_string(),
            })
            .await
    }
}

fn load_dotenv_best_effort() {
    if dotenvy::dotenv().is_ok() {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().skip(1).take(6) {
            let candidate = ancestor.join(".env");
            if candidate.is_file() {
                let _ = dotenvy::from_path(candidate);
                return;
            }
        }
    }
}
