use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use std::time::Duration;

use adk_rust::agent::LlmAgentBuilder;
use adk_rust::futures::StreamExt;
use adk_rust::runner::Runner;
use adk_rust::session::{CreateRequest, InMemorySessionService, SessionService};
use adk_rust::{
    Content, FinishReason, GenerateContentConfig, RunConfig, SessionId, StreamingMode,
    ToolExecutionStrategy, UserId,
};
use chrono::Utc;
use futures_util::{stream, TryStreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use shared_protocol::WorkbenchStoragePaths;
use sqlx::SqlitePool;
use tokio::sync::{broadcast, Mutex};
use tracing::{info, warn};

use crate::adk_runtime::structured_json_generation_config;
use crate::agent_runtime::{
    resolve_agent_capabilities, AgentCapabilityBundle, AgentToolCallAudit, McpProxyAdkTool,
    ReadSkillReferenceAdkTool,
};
use crate::decision::DecisionService;
use crate::error::{EngineError, EngineResult};
use crate::feishu_bots::FeishuBotService;
use crate::mcp::McpService;
use crate::models::{ModelService, ResolvedLlmConfig};
use crate::skills::SkillService;
use crate::EngineEvent;

const SECTION_CHARS: usize = 3_800;
const SINGLE_PASS_MAX_CHARS: usize = 4_000;
const POINTS_PER_BATCH: usize = 6;
const PARALLEL_REQUESTS: usize = 5;
const SUPPORTED_WEB_ASSERTION_PREFIXES: &[&str] =
    &["title_equals:", "visible_text:", "url_contains:"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TestStepSpec {
    pub action: String,
    #[serde(default)]
    pub expected: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MindmapLeafCase {
    pub acceptance_id: String,
    pub title: String,
    #[serde(default = "default_web_platform")]
    pub platform: String,
    #[serde(default = "default_priority")]
    pub priority: String,
    #[serde(default)]
    pub test_case_id: Option<String>,
    #[serde(default)]
    pub base_record_id: Option<String>,
}

fn default_web_platform() -> String {
    "web".to_string()
}

fn default_priority() -> String {
    "P1".to_string()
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrdCoveragePoint {
    pub acceptance_id: String,
    pub source_section: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_line: Option<usize>,
    pub source_excerpt: String,
    #[serde(default)]
    pub source_acceptance_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrdSourceCoverage {
    pub section_count: usize,
    pub sections_without_testable_requirements: usize,
    #[serde(default)]
    pub points: Vec<PrdCoveragePoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrdMindmapTree {
    pub root: String,
    #[serde(default)]
    pub modules: Vec<MindmapModule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_coverage: Option<PrdSourceCoverage>,
}

impl PrdMindmapTree {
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
                        "**** [{}][{}] {}",
                        clean(&c.acceptance_id),
                        clean(&c.platform),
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
pub struct TestCaseDto {
    pub id: String,
    pub requirement_id: Option<String>,
    pub acceptance_id: String,
    pub module_path: String,
    pub title: String,
    pub platform: String,
    pub priority: String,
    pub preconditions: String,
    pub target_url: String,
    pub steps: Vec<TestStepSpec>,
    pub assertion_spec: String,
    pub review_status: String,
    pub revision: i32,
    pub archived: bool,
    pub base_app_token: Option<String>,
    pub base_table_id: Option<String>,
    pub base_record_id: Option<String>,
    pub feishu_record_url: Option<String>,
    pub sync_state: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestCaseRevisionDto {
    pub id: String,
    pub test_case_id: String,
    pub revision: i32,
    pub title: String,
    pub acceptance_id: String,
    pub module_path: String,
    pub platform: String,
    pub priority: String,
    pub preconditions: String,
    pub target_url: String,
    pub steps: Vec<TestStepSpec>,
    pub assertion_spec: String,
    pub source: String,
    pub change_reason: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightIssueDto {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CasePreflightResultDto {
    pub executable: bool,
    pub normalized_assertion: Option<String>,
    pub errors: Vec<PreflightIssueDto>,
    pub warnings: Vec<PreflightIssueDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequirementDto {
    pub id: String,
    pub title: String,
    pub source_type: String,
    pub source_uri: Option<String>,
    pub source_revision: String,
    pub split_agent_id: Option<String>,
    pub split_agent_name: Option<String>,
    #[serde(default)]
    pub split_mcp_audits: Vec<AgentToolCallAudit>,
    pub mindmap_feishu_url: Option<String>,
    pub content_md: String,
    pub mindmap: Option<PrdMindmapTree>,
    pub status: String,
    pub cases: Vec<TestCaseDto>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequirementBaselineDto {
    pub id: String,
    pub requirement_id: String,
    pub baseline_no: String,
    pub source_revision: String,
    pub status: String,
    pub base_app_token: String,
    pub base_table_id: String,
    pub withdraw_reason: Option<String>,
    pub approved_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncOperationDto {
    pub operation_key: String,
    pub requirement_id: Option<String>,
    pub test_case_id: Option<String>,
    pub connector_id: String,
    pub direction: String,
    pub state: String,
    pub attempts: i32,
    pub base_app_token: String,
    pub base_table_id: String,
    pub detail: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequirementImportJobDto {
    pub id: String,
    pub source_ref: String,
    pub source_type: String,
    pub revision: String,
    pub platforms: Vec<String>,
    #[serde(default)]
    pub default_target_url: String,
    #[serde(default)]
    pub feishu_bot_id: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    pub state: String,
    pub stage: String,
    #[serde(default)]
    pub progress_message: String,
    #[serde(default)]
    pub progress_current: i32,
    #[serde(default)]
    pub progress_total: i32,
    #[serde(default)]
    pub progress_percent: i32,
    pub error_message: Option<String>,
    pub requirement_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SplitRequirementRequest {
    pub title: String,
    #[serde(default)]
    pub content_md: String,
    #[serde(default = "default_source_type")]
    pub source_type: String,
    #[serde(default)]
    pub source_uri: Option<String>,
    #[serde(default = "default_web_platform")]
    pub default_platform: String,
    /// 支持多选目标测试平台（如 `["web", "harmony", "android"]`）；非空时覆盖单选 `default_platform`
    #[serde(default)]
    pub platforms: Vec<String>,
    #[serde(default)]
    pub default_target_url: String,
    #[serde(default)]
    pub agent_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ResplitRequirementRequest {
    pub requirement_id: String,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub platforms: Vec<String>,
    #[serde(default)]
    pub publish_feishu_mindmap: bool,
    #[serde(default)]
    pub feishu_bot_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct QueueImportJobRequest {
    pub doc_url_or_token: String,
    #[serde(default = "default_revision")]
    pub revision: String,
    #[serde(default = "default_web_platform")]
    pub default_platform: String,
    #[serde(default)]
    pub platforms: Vec<String>,
    #[serde(default)]
    pub default_target_url: String,
    #[serde(default)]
    pub feishu_bot_id: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub publish_feishu_mindmap: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApproveBaselineRequest {
    pub requirement_id: String,
    pub baseline_no: String,
    #[serde(default)]
    pub case_ids: Vec<String>,
    #[serde(default)]
    pub base_app_token: String,
    #[serde(default)]
    pub base_table_id: String,
    #[serde(default)]
    pub feishu_bot_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApproveBaselineResultDto {
    pub baseline: RequirementBaselineDto,
    pub synced_count: usize,
    pub failed_count: usize,
    pub sync_operations: Vec<SyncOperationDto>,
}

fn default_source_type() -> String {
    "manual".to_string()
}

fn default_revision() -> String {
    "rev-1".to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertTestCaseRequest {
    #[serde(default)]
    pub requirement_id: Option<String>,
    #[serde(default)]
    pub acceptance_id: String,
    #[serde(default)]
    pub module_path: String,
    pub title: String,
    #[serde(default = "default_web_platform")]
    pub platform: String,
    #[serde(default = "default_priority")]
    pub priority: String,
    #[serde(default)]
    pub preconditions: String,
    #[serde(default)]
    pub target_url: String,
    #[serde(default)]
    pub steps: Vec<TestStepSpec>,
    #[serde(default = "default_assertion")]
    pub assertion_spec: String,
    #[serde(default = "default_draft")]
    pub review_status: String,
    #[serde(default)]
    pub expected_revision: Option<i32>,
    #[serde(default)]
    pub change_reason: Option<String>,
}

fn default_assertion() -> String {
    "status_ok".to_string()
}

fn default_draft() -> String {
    "draft".to_string()
}

#[derive(sqlx::FromRow)]
struct RequirementRow {
    id: String,
    title: String,
    source_type: String,
    source_uri: Option<String>,
    source_revision: String,
    split_agent_id: Option<String>,
    split_agent_name: Option<String>,
    split_mcp_audit_json: String,
    mindmap_feishu_url: Option<String>,
    content_md: String,
    mindmap_json: Option<String>,
    status: String,
    created_at: String,
    updated_at: String,
}

#[derive(sqlx::FromRow)]
struct TestCaseRow {
    id: String,
    requirement_id: Option<String>,
    acceptance_id: String,
    module_path: String,
    title: String,
    platform: String,
    priority: String,
    preconditions: String,
    target_url: String,
    steps_json: String,
    assertion_spec: String,
    review_status: String,
    revision: i64,
    archived: i64,
    base_app_token: Option<String>,
    base_table_id: Option<String>,
    base_record_id: Option<String>,
    feishu_record_url: Option<String>,
    sync_state: Option<String>,
    created_at: String,
    updated_at: String,
}

impl From<TestCaseRow> for TestCaseDto {
    fn from(r: TestCaseRow) -> Self {
        Self {
            id: r.id,
            requirement_id: r.requirement_id,
            acceptance_id: r.acceptance_id,
            module_path: r.module_path,
            title: r.title,
            platform: r.platform,
            priority: r.priority,
            preconditions: r.preconditions,
            target_url: r.target_url,
            steps: serde_json::from_str(&r.steps_json).unwrap_or_default(),
            assertion_spec: r.assertion_spec,
            review_status: r.review_status,
            revision: r.revision as i32,
            archived: r.archived != 0,
            base_app_token: r.base_app_token,
            base_table_id: r.base_table_id,
            base_record_id: r.base_record_id,
            feishu_record_url: r.feishu_record_url,
            sync_state: r.sync_state,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

#[derive(sqlx::FromRow)]
struct TestCaseRevisionRow {
    id: String,
    test_case_id: String,
    revision: i64,
    title: String,
    acceptance_id: String,
    module_path: String,
    platform: String,
    priority: String,
    preconditions: String,
    target_url: String,
    steps_json: String,
    assertion_spec: String,
    source: String,
    change_reason: Option<String>,
    created_at: String,
}

impl From<TestCaseRevisionRow> for TestCaseRevisionDto {
    fn from(r: TestCaseRevisionRow) -> Self {
        Self {
            id: r.id,
            test_case_id: r.test_case_id,
            revision: r.revision as i32,
            title: r.title,
            acceptance_id: r.acceptance_id,
            module_path: r.module_path,
            platform: r.platform,
            priority: r.priority,
            preconditions: r.preconditions,
            target_url: r.target_url,
            steps: serde_json::from_str(&r.steps_json).unwrap_or_default(),
            assertion_spec: r.assertion_spec,
            source: r.source,
            change_reason: r.change_reason,
            created_at: r.created_at,
        }
    }
}

#[derive(sqlx::FromRow)]
struct BaselineRow {
    id: String,
    requirement_id: String,
    baseline_no: String,
    source_revision: String,
    status: String,
    base_app_token: String,
    base_table_id: String,
    withdraw_reason: Option<String>,
    approved_at: String,
    updated_at: String,
}

impl From<BaselineRow> for RequirementBaselineDto {
    fn from(r: BaselineRow) -> Self {
        Self {
            id: r.id,
            requirement_id: r.requirement_id,
            baseline_no: r.baseline_no,
            source_revision: r.source_revision,
            status: r.status,
            base_app_token: r.base_app_token,
            base_table_id: r.base_table_id,
            withdraw_reason: r.withdraw_reason,
            approved_at: r.approved_at,
            updated_at: r.updated_at,
        }
    }
}

#[derive(sqlx::FromRow)]
struct SyncOpRow {
    operation_key: String,
    requirement_id: Option<String>,
    test_case_id: Option<String>,
    connector_id: String,
    direction: String,
    state: String,
    attempts: i64,
    base_app_token: String,
    base_table_id: String,
    detail: String,
    created_at: String,
    updated_at: String,
}

impl From<SyncOpRow> for SyncOperationDto {
    fn from(r: SyncOpRow) -> Self {
        Self {
            operation_key: r.operation_key,
            requirement_id: r.requirement_id,
            test_case_id: r.test_case_id,
            connector_id: r.connector_id,
            direction: r.direction,
            state: r.state,
            attempts: r.attempts as i32,
            base_app_token: r.base_app_token,
            base_table_id: r.base_table_id,
            detail: r.detail,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

#[derive(sqlx::FromRow)]
struct ImportJobRow {
    id: String,
    source_ref: String,
    source_type: String,
    revision: String,
    platforms_json: String,
    default_target_url: String,
    feishu_bot_id: Option<String>,
    agent_id: Option<String>,
    state: String,
    stage: String,
    progress_message: String,
    progress_current: i64,
    progress_total: i64,
    progress_percent: i64,
    error_message: Option<String>,
    requirement_id: Option<String>,
    created_at: String,
    updated_at: String,
}

impl From<ImportJobRow> for RequirementImportJobDto {
    fn from(r: ImportJobRow) -> Self {
        Self {
            id: r.id,
            source_ref: r.source_ref,
            source_type: r.source_type,
            revision: r.revision,
            platforms: serde_json::from_str(&r.platforms_json)
                .unwrap_or_else(|_| vec!["web".to_string()]),
            default_target_url: r.default_target_url,
            feishu_bot_id: r.feishu_bot_id,
            agent_id: r.agent_id,
            state: r.state,
            stage: r.stage,
            progress_message: r.progress_message,
            progress_current: r.progress_current as i32,
            progress_total: r.progress_total as i32,
            progress_percent: r.progress_percent as i32,
            error_message: r.error_message,
            requirement_id: r.requirement_id,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

#[derive(Clone)]
struct SplitJobTracker {
    pool: SqlitePool,
    events: broadcast::Sender<EngineEvent>,
    job_id: String,
}

impl SplitJobTracker {
    async fn report(
        &self,
        stage: &str,
        percent: i32,
        current: i32,
        total: i32,
        message: impl Into<String>,
    ) {
        let msg = message.into();
        let clamped = percent.clamp(0, 100);
        let _ = sqlx::query(
            "UPDATE requirement_import_jobs
             SET state = 'running', stage = ?, progress_percent = ?,
                 progress_current = ?, progress_total = ?, progress_message = ?,
                 updated_at = ?
             WHERE id = ?",
        )
        .bind(stage)
        .bind(clamped)
        .bind(current)
        .bind(total)
        .bind(&msg)
        .bind(Utc::now().to_rfc3339())
        .bind(&self.job_id)
        .execute(&self.pool)
        .await;
        let _ = self.events.send(EngineEvent::DataChanged {
            domain: "requirement_jobs".to_string(),
        });
    }
}

#[derive(Debug, Clone)]
struct GeneratedCaseDraft {
    acceptance_id: String,
    module_path: String,
    title: String,
    platform: String,
    priority: String,
    preconditions: String,
    target_url: String,
    steps: Vec<TestStepSpec>,
    assertion_spec: String,
}

#[derive(Clone)]
pub struct RequirementService {
    pool: SqlitePool,
    storage: WorkbenchStoragePaths,
    models: ModelService,
    decision: DecisionService,
    skills: SkillService,
    mcps: McpService,
    feishu_bots: FeishuBotService,
    events: broadcast::Sender<EngineEvent>,
}

impl RequirementService {
    pub fn new(
        pool: SqlitePool,
        storage: WorkbenchStoragePaths,
        models: ModelService,
        skills: SkillService,
        mcps: McpService,
        feishu_bots: FeishuBotService,
        events: broadcast::Sender<EngineEvent>,
    ) -> Self {
        let decision = DecisionService::new(models.clone());
        Self {
            pool,
            storage,
            models,
            decision,
            skills,
            mcps,
            feishu_bots,
            events,
        }
    }

    pub async fn list_requirements(&self) -> EngineResult<Vec<RequirementDto>> {
        let rows: Vec<RequirementRow> = sqlx::query_as(
            "SELECT id, title, source_type, source_uri, source_revision, split_agent_id,
                    split_agent_name, split_mcp_audit_json, mindmap_feishu_url, content_md,
                    mindmap_json, status, created_at, updated_at
             FROM requirements
             ORDER BY updated_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;

        let all_cases = self.list_test_cases(None).await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let cases: Vec<TestCaseDto> = all_cases
                .iter()
                .filter(|c| c.requirement_id.as_deref() == Some(r.id.as_str()))
                .cloned()
                .collect();
            let mindmap = r
                .mindmap_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<PrdMindmapTree>(s).ok());
            let split_mcp_audits = serde_json::from_str::<Vec<AgentToolCallAudit>>(
                &r.split_mcp_audit_json,
            )
            .unwrap_or_default();
            out.push(RequirementDto {
                id: r.id,
                title: r.title,
                source_type: r.source_type,
                source_uri: r.source_uri,
                source_revision: r.source_revision,
                split_agent_id: r.split_agent_id,
                split_agent_name: r.split_agent_name,
                split_mcp_audits,
                mindmap_feishu_url: r.mindmap_feishu_url,
                content_md: r.content_md,
                mindmap,
                status: r.status,
                cases,
                created_at: r.created_at,
                updated_at: r.updated_at,
            });
        }
        Ok(out)
    }

    pub async fn get_requirement(&self, id: &str) -> EngineResult<RequirementDto> {
        let row: Option<RequirementRow> = sqlx::query_as(
            "SELECT id, title, source_type, source_uri, source_revision, split_agent_id,
                    split_agent_name, split_mcp_audit_json, mindmap_feishu_url, content_md,
                    mindmap_json, status, created_at, updated_at
             FROM requirements WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(r) = row else {
            return Err(EngineError::NotFound("未找到指定的需求文档".to_string()));
        };
        let cases = self.list_test_cases(Some(id)).await?;
        let mindmap = r
            .mindmap_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<PrdMindmapTree>(s).ok());
        let split_mcp_audits = serde_json::from_str::<Vec<AgentToolCallAudit>>(
            &r.split_mcp_audit_json,
        )
        .unwrap_or_default();
        Ok(RequirementDto {
            id: r.id,
            title: r.title,
            source_type: r.source_type,
            source_uri: r.source_uri,
            source_revision: r.source_revision,
            split_agent_id: r.split_agent_id,
            split_agent_name: r.split_agent_name,
            split_mcp_audits,
            mindmap_feishu_url: r.mindmap_feishu_url,
            content_md: r.content_md,
            mindmap,
            status: r.status,
            cases,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }

    pub async fn delete_requirement(&self, id: &str) -> EngineResult<()> {
        let res = sqlx::query("DELETE FROM requirements WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(EngineError::NotFound("未找到指定的需求文档".to_string()));
        }
        Ok(())
    }

    pub async fn list_test_cases(&self, requirement_id: Option<&str>) -> EngineResult<Vec<TestCaseDto>> {
        let rows: Vec<TestCaseRow> = if let Some(rid) = requirement_id.filter(|s| !s.trim().is_empty()) {
            sqlx::query_as(
                "SELECT id, requirement_id, acceptance_id, module_path, title, platform, priority,
                        preconditions, target_url, steps_json, assertion_spec, review_status,
                        revision, archived, base_app_token, base_table_id, base_record_id,
                        feishu_record_url, sync_state, created_at, updated_at
                 FROM test_cases
                 WHERE requirement_id = ?
                 ORDER BY archived ASC, acceptance_id ASC, created_at ASC",
            )
            .bind(rid)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query_as(
                "SELECT id, requirement_id, acceptance_id, module_path, title, platform, priority,
                        preconditions, target_url, steps_json, assertion_spec, review_status,
                        revision, archived, base_app_token, base_table_id, base_record_id,
                        feishu_record_url, sync_state, created_at, updated_at
                 FROM test_cases
                 ORDER BY archived ASC, updated_at DESC",
            )
            .fetch_all(&self.pool)
            .await?
        };
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn get_test_case(&self, id: &str) -> EngineResult<TestCaseDto> {
        let row: Option<TestCaseRow> = sqlx::query_as(
            "SELECT id, requirement_id, acceptance_id, module_path, title, platform, priority,
                    preconditions, target_url, steps_json, assertion_spec, review_status,
                    revision, archived, base_app_token, base_table_id, base_record_id,
                    feishu_record_url, sync_state, created_at, updated_at
             FROM test_cases WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(Into::into)
            .ok_or_else(|| EngineError::NotFound("未找到指定的测试用例".to_string()))
    }

    pub async fn create_test_case(&self, req: UpsertTestCaseRequest) -> EngineResult<TestCaseDto> {
        self.create_test_case_with_source(req, "initial").await
    }

    pub async fn create_test_case_with_source(
        &self,
        req: UpsertTestCaseRequest,
        source: &str,
    ) -> EngineResult<TestCaseDto> {
        if req.title.trim().is_empty() {
            return Err(EngineError::BadRequest("测试用例标题不能为空".to_string()));
        }
        let id = format!("tc_{}", ulid::Ulid::generate());
        let now = Utc::now().to_rfc3339();
        let steps_json = serde_json::to_string(&req.steps).unwrap_or_else(|_| "[]".to_string());
        let req_id = req.requirement_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let ac_id = if req.acceptance_id.trim().is_empty() {
            "AC-MANUAL"
        } else {
            req.acceptance_id.trim()
        };
        let plat = normalize_platform(&req.platform);
        let prio = normalize_priority(&req.priority);
        let assertion = if req.assertion_spec.trim().is_empty() {
            "status_ok"
        } else {
            req.assertion_spec.trim()
        };
        let review_st = if req.review_status == "approved" {
            "approved"
        } else {
            "draft"
        };

        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO test_cases
             (id, requirement_id, acceptance_id, module_path, title, platform, priority, preconditions,
              target_url, steps_json, assertion_spec, review_status, revision, archived, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, 0, ?, ?)",
        )
        .bind(&id)
        .bind(req_id)
        .bind(ac_id)
        .bind(req.module_path.trim())
        .bind(req.title.trim())
        .bind(plat)
        .bind(prio)
        .bind(req.preconditions.trim())
        .bind(req.target_url.trim())
        .bind(&steps_json)
        .bind(assertion)
        .bind(review_st)
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO test_case_revisions
             (id, test_case_id, revision, title, acceptance_id, module_path, platform, priority,
              preconditions, target_url, steps_json, assertion_spec, source, change_reason, created_at)
             VALUES (?, ?, 1, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(format!("tcr_{}", ulid::Ulid::generate()))
        .bind(&id)
        .bind(req.title.trim())
        .bind(ac_id)
        .bind(req.module_path.trim())
        .bind(plat)
        .bind(prio)
        .bind(req.preconditions.trim())
        .bind(req.target_url.trim())
        .bind(&steps_json)
        .bind(assertion)
        .bind(source)
        .bind(req.change_reason.as_deref())
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        self.get_test_case(&id).await
    }

    pub async fn update_test_case(
        &self,
        id: &str,
        req: UpsertTestCaseRequest,
    ) -> EngineResult<TestCaseDto> {
        self.update_test_case_with_source(id, req, "human_edit").await
    }

    pub async fn update_test_case_with_source(
        &self,
        id: &str,
        req: UpsertTestCaseRequest,
        source: &str,
    ) -> EngineResult<TestCaseDto> {
        if req.title.trim().is_empty() {
            return Err(EngineError::BadRequest("测试用例标题不能为空".to_string()));
        }
        let existing = self.get_test_case(id).await?;
        if let Some(exp) = req.expected_revision {
            if exp != existing.revision {
                return Err(EngineError::Conflict(format!(
                    "用例修订版本冲突：期望 rev {}，但当前已是 rev {}",
                    exp, existing.revision
                )));
            }
        }

        let next_rev = existing.revision + 1;
        let now = Utc::now().to_rfc3339();
        let steps_json = serde_json::to_string(&req.steps).unwrap_or_else(|_| "[]".to_string());
        let plat = normalize_platform(&req.platform);
        let prio = normalize_priority(&req.priority);
        let assertion = if req.assertion_spec.trim().is_empty() {
            "status_ok"
        } else {
            req.assertion_spec.trim()
        };
        let review_st = if req.review_status == "approved" {
            "approved"
        } else {
            "draft"
        };
        let next_sync = if existing.base_record_id.is_some() {
            Some("pending")
        } else {
            existing.sync_state.as_deref()
        };

        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE test_cases
             SET acceptance_id = ?, module_path = ?, title = ?, platform = ?, priority = ?,
                 preconditions = ?, target_url = ?, steps_json = ?, assertion_spec = ?,
                 review_status = ?, revision = ?, sync_state = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(req.acceptance_id.trim())
        .bind(req.module_path.trim())
        .bind(req.title.trim())
        .bind(plat)
        .bind(prio)
        .bind(req.preconditions.trim())
        .bind(req.target_url.trim())
        .bind(&steps_json)
        .bind(assertion)
        .bind(review_st)
        .bind(i64::from(next_rev))
        .bind(next_sync)
        .bind(&now)
        .bind(id)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO test_case_revisions
             (id, test_case_id, revision, title, acceptance_id, module_path, platform, priority,
              preconditions, target_url, steps_json, assertion_spec, source, change_reason, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(format!("tcr_{}", ulid::Ulid::generate()))
        .bind(id)
        .bind(i64::from(next_rev))
        .bind(req.title.trim())
        .bind(req.acceptance_id.trim())
        .bind(req.module_path.trim())
        .bind(plat)
        .bind(prio)
        .bind(req.preconditions.trim())
        .bind(req.target_url.trim())
        .bind(&steps_json)
        .bind(assertion)
        .bind(source)
        .bind(req.change_reason.as_deref())
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        self.get_test_case(id).await
    }

    /// 归档或恢复归档测试用例（归档后保留审计与修订历史，但不进入后续测试执行）。
    pub async fn archive_test_case(
        &self,
        id: &str,
        archived: bool,
        expected_revision: Option<i32>,
        reason: Option<&str>,
        source: &str,
    ) -> EngineResult<TestCaseDto> {
        let existing = self.get_test_case(id).await?;
        if let Some(exp) = expected_revision {
            if exp != existing.revision {
                return Err(EngineError::Conflict(format!(
                    "用例修订版本冲突：期望 rev {}，但当前已是 rev {}",
                    exp, existing.revision
                )));
            }
        }
        let next_rev = existing.revision + 1;
        let now = Utc::now().to_rfc3339();
        let steps_json =
            serde_json::to_string(&existing.steps).unwrap_or_else(|_| "[]".to_string());
        let note = reason
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if archived {
                    "归档测试用例".to_string()
                } else {
                    "取消归档测试用例".to_string()
                }
            });

        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE test_cases SET archived = ?, revision = ?, updated_at = ? WHERE id = ?",
        )
        .bind(if archived { 1i64 } else { 0i64 })
        .bind(i64::from(next_rev))
        .bind(&now)
        .bind(id)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO test_case_revisions
             (id, test_case_id, revision, title, acceptance_id, module_path, platform, priority,
              preconditions, target_url, steps_json, assertion_spec, source, change_reason, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(format!("tcr_{}", ulid::Ulid::generate()))
        .bind(id)
        .bind(i64::from(next_rev))
        .bind(&existing.title)
        .bind(&existing.acceptance_id)
        .bind(&existing.module_path)
        .bind(&existing.platform)
        .bind(&existing.priority)
        .bind(&existing.preconditions)
        .bind(&existing.target_url)
        .bind(&steps_json)
        .bind(&existing.assertion_spec)
        .bind(source)
        .bind(&note)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        self.get_test_case(id).await
    }

    pub async fn list_test_case_revisions(
        &self,
        test_case_id: &str,
    ) -> EngineResult<Vec<TestCaseRevisionDto>> {
        let rows: Vec<TestCaseRevisionRow> = sqlx::query_as(
            "SELECT id, test_case_id, revision, title, acceptance_id, module_path, platform,
                    priority, preconditions, target_url, steps_json, assertion_spec, source,
                    change_reason, created_at
             FROM test_case_revisions
             WHERE test_case_id = ?
             ORDER BY revision DESC",
        )
        .bind(test_case_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// 用例执行前可执行性校验（对齐 main `preflight.rs`）：
    /// 校验步骤非空、断言格式合法、Web 确定性断言前缀及 URL 完整性。
    pub async fn preflight_test_case(&self, id: &str) -> EngineResult<CasePreflightResultDto> {
        let tc = self.get_test_case(id).await?;
        Ok(evaluate_case_preflight(&tc))
    }

    pub async fn delete_test_case(&self, id: &str) -> EngineResult<()> {
        let res = sqlx::query("DELETE FROM test_cases WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(EngineError::NotFound("未找到指定的测试用例".to_string()));
        }
        Ok(())
    }

    /// 将需求文档（手动输入/Markdown/飞书 Docx/Wiki/Mindnote）拆分为带原文覆盖证据的思维导图与多平台测试用例并落库。
    /// 长文档（>2800 字或含多个显式 AC-*）自动启用分段覆盖规划 + 独立查漏 + 分批并发生成；短文档走高效 ADK 拆解并自动回溯原文行号。
    pub async fn split_and_save_requirement(
        &self,
        req: SplitRequirementRequest,
        preferred_model_id: Option<&str>,
        custom_system_prompt: Option<&str>,
    ) -> EngineResult<RequirementDto> {
        let req_title_fallback = if req.title.trim().is_empty() {
            infer_title_from_markdown(&req.content_md)
        } else {
            req.title.trim().to_string()
        };
        let agent_id_opt = req.agent_id.clone();
        let res = self
            .split_and_save_requirement_with_tracker(
                req,
                preferred_model_id,
                custom_system_prompt,
                None,
            )
            .await;
        match &res {
            Ok(saved) => {
                self.feishu_bots.notify_agent_task_outcome(
                    agent_id_opt.as_deref(),
                    "prd",
                    format!("需求拆分「{}」", saved.title),
                    true,
                    format!(
                        "已完成需求拆解与落库，共生成 {} 条可执行测试用例。",
                        saved.cases.len()
                    ),
                );
            }
            Err(err) => {
                self.feishu_bots.notify_agent_task_outcome(
                    agent_id_opt.as_deref(),
                    "prd",
                    format!("需求拆分「{}」", req_title_fallback),
                    false,
                    format!("需求拆分失败：{err}"),
                );
            }
        }
        res
    }

    async fn split_and_save_requirement_with_tracker(
        &self,
        req: SplitRequirementRequest,
        preferred_model_id: Option<&str>,
        custom_system_prompt: Option<&str>,
        tracker: Option<&SplitJobTracker>,
    ) -> EngineResult<RequirementDto> {
        let content = req.content_md.trim();
        if content.is_empty() {
            return Err(EngineError::BadRequest("需求正文不能为空".to_string()));
        }
        let title = if req.title.trim().is_empty() {
            infer_title_from_markdown(content)
        } else {
            req.title.trim().to_string()
        };
        let target_platforms = normalize_platform_list(&req.platforms, &req.default_platform);
        let default_target_url = req.default_target_url.trim().to_string();

        let (split_agent_id, split_agent_name, effective_model_id, effective_prompt, caps) =
            self.resolve_split_agent_meta(
                req.agent_id.as_deref(),
                preferred_model_id,
                custom_system_prompt,
            )
            .await;

        if let Some(tr) = tracker {
            tr.report(
                "drafting",
                8,
                0,
                0,
                format!(
                    "已加载拆分 Agent「{}」（{} 个 SKILL / {} 个 MCP 工具），准备解析文档（{} 字）...",
                    split_agent_name.as_deref().unwrap_or("默认拆分引擎"),
                    caps.skills.len(),
                    caps.mcp_tools.len(),
                    content.chars().count()
                ),
            )
            .await;
        }

        let (mut mindmap, drafts, split_audits) = self
            .generate_mindmap_and_drafts_with_progress(
                &title,
                content,
                &target_platforms,
                &default_target_url,
                effective_model_id.as_deref(),
                effective_prompt.as_deref(),
                &caps,
                tracker,
            )
            .await?;

        let draft_count = drafts.len() as i32;
        if let Some(tr) = tracker {
            tr.report(
                "saving",
                92,
                draft_count,
                draft_count,
                format!("正在落库保存需求「{title}」、思维导图与 {draft_count} 条测试用例..."),
            )
            .await;
        }

        let req_id = format!("req_{}", ulid::Ulid::generate());
        let now = Utc::now().to_rfc3339();
        let split_audit_json =
            serde_json::to_string(&split_audits).unwrap_or_else(|_| "[]".to_string());

        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO requirements
             (id, title, source_type, source_uri, source_revision, split_agent_id, split_agent_name,
              split_mcp_audit_json, mindmap_feishu_url, content_md, mindmap_json, status, created_at, updated_at)
             VALUES (?, ?, ?, ?, 'rev-1', ?, ?, ?, NULL, ?, NULL, 'draft', ?, ?)",
        )
        .bind(&req_id)
        .bind(&title)
        .bind(req.source_type.trim())
        .bind(req.source_uri.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .bind(split_agent_id.as_deref())
        .bind(split_agent_name.as_deref())
        .bind(&split_audit_json)
        .bind(content)
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        let mut ac_to_id = HashMap::new();
        for draft in drafts {
            let tc_id = format!("tc_{}", ulid::Ulid::generate());
            ac_to_id.insert(draft.acceptance_id.clone(), tc_id.clone());
            let steps_json =
                serde_json::to_string(&draft.steps).unwrap_or_else(|_| "[]".to_string());
            let plat = normalize_platform(&draft.platform);
            let prio = normalize_priority(&draft.priority);
            sqlx::query(
                "INSERT INTO test_cases
                 (id, requirement_id, acceptance_id, module_path, title, platform, priority, preconditions,
                  target_url, steps_json, assertion_spec, review_status, revision, archived, created_at, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'draft', 1, 0, ?, ?)",
            )
            .bind(&tc_id)
            .bind(&req_id)
            .bind(&draft.acceptance_id)
            .bind(&draft.module_path)
            .bind(&draft.title)
            .bind(plat)
            .bind(prio)
            .bind(&draft.preconditions)
            .bind(&draft.target_url)
            .bind(&steps_json)
            .bind(&draft.assertion_spec)
            .bind(&now)
            .bind(&now)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "INSERT INTO test_case_revisions
                 (id, test_case_id, revision, title, acceptance_id, module_path, platform, priority,
                  preconditions, target_url, steps_json, assertion_spec, source, change_reason, created_at)
                 VALUES (?, ?, 1, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'draft_generation', '需求拆分初始生成', ?)",
            )
            .bind(format!("tcr_{}", ulid::Ulid::generate()))
            .bind(&tc_id)
            .bind(&draft.title)
            .bind(&draft.acceptance_id)
            .bind(&draft.module_path)
            .bind(plat)
            .bind(prio)
            .bind(&draft.preconditions)
            .bind(&draft.target_url)
            .bind(&steps_json)
            .bind(&draft.assertion_spec)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }

        for m in &mut mindmap.modules {
            for s in &mut m.scenarios {
                for c in &mut s.cases {
                    if let Some(tc_id) = ac_to_id.get(&c.acceptance_id) {
                        c.test_case_id = Some(tc_id.clone());
                    }
                }
            }
        }
        let mindmap_json =
            serde_json::to_string(&mindmap).map_err(|e| EngineError::Internal(e.to_string()))?;
        sqlx::query("UPDATE requirements SET mindmap_json = ? WHERE id = ?")
            .bind(&mindmap_json)
            .bind(&req_id)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        let _ = self.events.send(EngineEvent::DataChanged {
            domain: "requirements".to_string(),
        });
        self.get_requirement(&req_id).await
    }

    /// 用指定 Agent 对已有需求重新拆分思维导图与用例，递增 `source_revision` 并可选发布飞书白板思维导图。
    pub async fn resplit_requirement(
        &self,
        req: ResplitRequirementRequest,
    ) -> EngineResult<RequirementDto> {
        self.resplit_requirement_with_tracker(req, None).await
    }

    /// 异步提交已有需求的重新拆分任务（立即返回任务记录，后台按阶段写入实时进度并通过事件推送到前端）。
    pub async fn queue_resplit_job(
        &self,
        req: ResplitRequirementRequest,
    ) -> EngineResult<RequirementImportJobDto> {
        let existing = self.get_requirement(&req.requirement_id).await?;
        let active_existing: Option<(String,)> = sqlx::query_as(
            "SELECT id FROM requirement_import_jobs
             WHERE requirement_id = ? AND state IN ('queued', 'running')
             LIMIT 1",
        )
        .bind(&existing.id)
        .fetch_optional(&self.pool)
        .await?;
        if active_existing.is_some() {
            return Err(EngineError::Conflict(
                "当前需求已有正在执行的拆分任务，请在进度条中查看实时状态并等待完成".to_string(),
            ));
        }

        let existing_platforms: Vec<String> = existing
            .cases
            .iter()
            .filter(|c| !c.archived)
            .map(|c| c.platform.clone())
            .collect();
        let target_platforms = if !req.platforms.is_empty() {
            normalize_platform_list(&req.platforms, "web")
        } else if !existing_platforms.is_empty() {
            normalize_platform_list(&existing_platforms, "web")
        } else {
            vec!["web".to_string()]
        };
        let platforms_json =
            serde_json::to_string(&target_platforms).unwrap_or_else(|_| "[\"web\"]".to_string());
        let next_rev_str = bump_revision_label(&existing.source_revision);
        let id = format!("rsp_{}", ulid::Ulid::generate());
        let now = Utc::now().to_rfc3339();
        let init_msg = format!("已加入后台重新拆分队列（目标版本 {next_rev_str}）...");

        sqlx::query(
            "INSERT INTO requirement_import_jobs
             (id, source_ref, source_type, revision, platforms_json, default_target_url,
              feishu_bot_id, agent_id, state, stage, progress_message, progress_current,
              progress_total, progress_percent, error_message, requirement_id, created_at, updated_at)
             VALUES (?, ?, 'resplit', ?, ?, '', ?, ?, 'queued', 'queued', ?, 0, 0, 2, NULL, ?, ?, ?)",
        )
        .bind(&id)
        .bind(&existing.title)
        .bind(&next_rev_str)
        .bind(&platforms_json)
        .bind(req.feishu_bot_id.as_deref().filter(|s| !s.trim().is_empty()))
        .bind(
            req.agent_id
                .as_deref()
                .or(existing.split_agent_id.as_deref())
                .filter(|s| !s.trim().is_empty()),
        )
        .bind(&init_msg)
        .bind(&existing.id)
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        let _ = self.events.send(EngineEvent::DataChanged {
            domain: "requirement_jobs".to_string(),
        });

        let svc = self.clone();
        let job_id = id.clone();
        tokio::spawn(async move {
            svc.execute_resplit_job_background(job_id, req).await;
        });

        let row: ImportJobRow = sqlx::query_as(
            "SELECT id, source_ref, source_type, revision, platforms_json, default_target_url,
                    feishu_bot_id, agent_id, state, stage,
                    progress_message, progress_current, progress_total, progress_percent,
                    error_message, requirement_id, created_at, updated_at
             FROM requirement_import_jobs WHERE id = ?",
        )
        .bind(&id)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.into())
    }

    async fn execute_resplit_job_background(
        &self,
        job_id: String,
        req: ResplitRequirementRequest,
    ) {
        let tracker = SplitJobTracker {
            pool: self.pool.clone(),
            events: self.events.clone(),
            job_id: job_id.clone(),
        };
        tracker
            .report("drafting", 5, 0, 0, "正在初始化重新拆分任务与 Agent 能力...")
            .await;

        match self
            .resplit_requirement_with_tracker(req, Some(&tracker))
            .await
        {
            Ok(updated) => {
                let active_cases = updated.cases.iter().filter(|c| !c.archived).count() as i32;
                let done_msg = format!(
                    "重新拆分完成（{}），产出 {} 条测试用例{}",
                    updated.source_revision,
                    active_cases,
                    if updated.mindmap_feishu_url.is_some() {
                        "，已同步发布飞书白板导图"
                    } else {
                        ""
                    }
                );
                self.finish_import_job(
                    &job_id,
                    "succeeded",
                    "done",
                    100,
                    active_cases,
                    active_cases,
                    &done_msg,
                    None,
                    Some(&updated.id),
                )
                .await;
            }
            Err(err) => {
                let err_str = err.to_string();
                let fail_msg = format!("重新拆分失败：{err_str}");
                self.finish_import_job(
                    &job_id,
                    "failed",
                    "failed",
                    0,
                    0,
                    0,
                    &fail_msg,
                    Some(&err_str),
                    None,
                )
                .await;
            }
        }
    }

    async fn resplit_requirement_with_tracker(
        &self,
        req: ResplitRequirementRequest,
        tracker: Option<&SplitJobTracker>,
    ) -> EngineResult<RequirementDto> {
        let existing = self.get_requirement(&req.requirement_id).await?;
        let existing_platforms: Vec<String> = existing
            .cases
            .iter()
            .filter(|c| !c.archived)
            .map(|c| c.platform.clone())
            .collect();
        let target_platforms = if !req.platforms.is_empty() {
            normalize_platform_list(&req.platforms, "web")
        } else if !existing_platforms.is_empty() {
            normalize_platform_list(&existing_platforms, "web")
        } else {
            vec!["web".to_string()]
        };
        let default_url = existing
            .cases
            .iter()
            .find(|c| !c.target_url.trim().is_empty())
            .map(|c| c.target_url.clone())
            .unwrap_or_default();

        let (split_agent_id, split_agent_name, effective_model_id, effective_prompt, caps) =
            self.resolve_split_agent_meta(
                req.agent_id
                    .as_deref()
                    .or(existing.split_agent_id.as_deref()),
                None,
                None,
            )
            .await;

        if let Some(tr) = tracker {
            tr.report(
                "drafting",
                8,
                0,
                0,
                format!(
                    "已加载拆分 Agent「{}」（{} 个 SKILL / {} 个 MCP 工具），准备解析文档（{} 字）...",
                    split_agent_name.as_deref().unwrap_or("默认拆分引擎"),
                    caps.skills.len(),
                    caps.mcp_tools.len(),
                    existing.content_md.chars().count()
                ),
            )
            .await;
        }

        let (mut mindmap, drafts, split_audits) = self
            .generate_mindmap_and_drafts_with_progress(
                &existing.title,
                &existing.content_md,
                &target_platforms,
                &default_url,
                effective_model_id.as_deref(),
                effective_prompt.as_deref(),
                &caps,
                tracker,
            )
            .await?;

        let next_rev_str = bump_revision_label(&existing.source_revision);
        let draft_count = drafts.len() as i32;
        if let Some(tr) = tracker {
            tr.report(
                "saving",
                92,
                draft_count,
                draft_count,
                format!("正在保存新版本 {next_rev_str}、思维导图与 {draft_count} 条测试用例..."),
            )
            .await;
        }

        let now = Utc::now().to_rfc3339();
        let split_audit_json =
            serde_json::to_string(&split_audits).unwrap_or_else(|_| "[]".to_string());

        let mut tx = self.pool.begin().await?;
        // 清理旧未同步草稿用例（已同步飞书的保留归档以便追溯）
        sqlx::query(
            "DELETE FROM test_cases WHERE requirement_id = ? AND base_record_id IS NULL",
        )
        .bind(&existing.id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE test_cases SET archived = 1, updated_at = ? WHERE requirement_id = ? AND base_record_id IS NOT NULL",
        )
        .bind(&now)
        .bind(&existing.id)
        .execute(&mut *tx)
        .await?;

        let mut ac_to_id = HashMap::new();
        for draft in drafts {
            let tc_id = format!("tc_{}", ulid::Ulid::generate());
            ac_to_id.insert(draft.acceptance_id.clone(), tc_id.clone());
            let steps_json =
                serde_json::to_string(&draft.steps).unwrap_or_else(|_| "[]".to_string());
            let plat = normalize_platform(&draft.platform);
            let prio = normalize_priority(&draft.priority);
            sqlx::query(
                "INSERT INTO test_cases
                 (id, requirement_id, acceptance_id, module_path, title, platform, priority, preconditions,
                  target_url, steps_json, assertion_spec, review_status, revision, archived, created_at, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'draft', 1, 0, ?, ?)",
            )
            .bind(&tc_id)
            .bind(&existing.id)
            .bind(&draft.acceptance_id)
            .bind(&draft.module_path)
            .bind(&draft.title)
            .bind(plat)
            .bind(prio)
            .bind(&draft.preconditions)
            .bind(&draft.target_url)
            .bind(&steps_json)
            .bind(&draft.assertion_spec)
            .bind(&now)
            .bind(&now)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "INSERT INTO test_case_revisions
                 (id, test_case_id, revision, title, acceptance_id, module_path, platform, priority,
                  preconditions, target_url, steps_json, assertion_spec, source, change_reason, created_at)
                 VALUES (?, ?, 1, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'draft_generation', ?, ?)",
            )
            .bind(format!("tcr_{}", ulid::Ulid::generate()))
            .bind(&tc_id)
            .bind(&draft.title)
            .bind(&draft.acceptance_id)
            .bind(&draft.module_path)
            .bind(plat)
            .bind(prio)
            .bind(&draft.preconditions)
            .bind(&draft.target_url)
            .bind(&steps_json)
            .bind(&draft.assertion_spec)
            .bind(format!("Agent 重新拆分（{next_rev_str}）"))
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }

        for m in &mut mindmap.modules {
            for s in &mut m.scenarios {
                for c in &mut s.cases {
                    if let Some(tc_id) = ac_to_id.get(&c.acceptance_id) {
                        c.test_case_id = Some(tc_id.clone());
                    }
                }
            }
        }
        let mindmap_json =
            serde_json::to_string(&mindmap).map_err(|e| EngineError::Internal(e.to_string()))?;

        sqlx::query(
            "UPDATE requirements
             SET source_revision = ?, split_agent_id = ?, split_agent_name = ?,
                 split_mcp_audit_json = ?, mindmap_json = ?, status = 'draft', updated_at = ?
             WHERE id = ?",
        )
        .bind(&next_rev_str)
        .bind(split_agent_id.as_deref())
        .bind(split_agent_name.as_deref())
        .bind(&split_audit_json)
        .bind(&mindmap_json)
        .bind(&now)
        .bind(&existing.id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        if req.publish_feishu_mindmap {
            if let Some(tr) = tracker {
                tr.report("publishing", 96, 1, 1, "正在发布思维导图至飞书云文档白板...")
                    .await;
            }
            let _ = self
                .publish_feishu_mindmap(&existing.id, req.feishu_bot_id.as_deref())
                .await;
        }

        let _ = self.events.send(EngineEvent::DataChanged {
            domain: "requirements".to_string(),
        });
        self.get_requirement(&existing.id).await
    }

    /// 将当前需求的思维导图发布为飞书原生白板 PlantUML 思维导图文档并保存可点击链接。
    pub async fn publish_feishu_mindmap(
        &self,
        requirement_id: &str,
        feishu_bot_id: Option<&str>,
    ) -> EngineResult<RequirementDto> {
        let req = self.get_requirement(requirement_id).await?;
        let mindmap = req
            .mindmap
            .as_ref()
            .ok_or_else(|| EngineError::BadRequest("当前需求尚未生成思维导图".to_string()))?;
        let url = self
            .feishu_bots
            .publish_feishu_whiteboard_mindmap(feishu_bot_id, &req.title, &mindmap.to_plantuml())
            .await?;
        sqlx::query("UPDATE requirements SET mindmap_feishu_url = ?, updated_at = ? WHERE id = ?")
            .bind(&url)
            .bind(Utc::now().to_rfc3339())
            .bind(requirement_id)
            .execute(&self.pool)
            .await?;
        let _ = self.events.send(EngineEvent::DataChanged {
            domain: "requirements".to_string(),
        });
        self.get_requirement(requirement_id).await
    }

    /// 确认需求基线，并按需将未归档叶子用例同步映射至飞书多维表格（记录同步账本支持重试）。
    pub async fn approve_baseline_and_sync(
        &self,
        req: ApproveBaselineRequest,
    ) -> EngineResult<ApproveBaselineResultDto> {
        let prd = self.get_requirement(&req.requirement_id).await?;
        let baseline_no = if req.baseline_no.trim().is_empty() {
            format!("BL-{}", Utc::now().format("%Y%m%d-%H%M"))
        } else {
            req.baseline_no.trim().to_string()
        };
        let now = Utc::now().to_rfc3339();
        let baseline_id = format!("bl_{}", ulid::Ulid::generate());

        sqlx::query(
            "INSERT INTO requirement_baselines
             (id, requirement_id, baseline_no, source_revision, status, base_app_token, base_table_id,
              withdraw_reason, approved_at, updated_at)
             VALUES (?, ?, ?, ?, 'approved', ?, ?, NULL, ?, ?)",
        )
        .bind(&baseline_id)
        .bind(&prd.id)
        .bind(&baseline_no)
        .bind(&prd.source_revision)
        .bind(req.base_app_token.trim())
        .bind(req.base_table_id.trim())
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        sqlx::query("UPDATE requirements SET status = 'approved', updated_at = ? WHERE id = ?")
            .bind(&now)
            .bind(&prd.id)
            .execute(&self.pool)
            .await?;

        let target_cases: Vec<TestCaseDto> = prd
            .cases
            .into_iter()
            .filter(|c| !c.archived && (req.case_ids.is_empty() || req.case_ids.contains(&c.id)))
            .collect();

        for tc in &target_cases {
            sqlx::query(
                "UPDATE test_cases SET review_status = 'approved', updated_at = ? WHERE id = ?",
            )
            .bind(&now)
            .bind(&tc.id)
            .execute(&self.pool)
            .await?;
        }

        let app_tok = req.base_app_token.trim();
        let tbl_id = req.base_table_id.trim();
        let mut synced_count = 0usize;
        let mut failed_count = 0usize;
        let mut ops = Vec::new();

        if !app_tok.is_empty() && !tbl_id.is_empty() {
            for tc in &target_cases {
                let op = self
                    .sync_single_case_to_bitable(
                        &prd.id,
                        tc,
                        app_tok,
                        tbl_id,
                        req.feishu_bot_id.as_deref(),
                    )
                    .await?;
                if op.state == "succeeded" {
                    synced_count += 1;
                } else {
                    failed_count += 1;
                }
                ops.push(op);
            }
        }

        let baseline_row: BaselineRow = sqlx::query_as(
            "SELECT id, requirement_id, baseline_no, source_revision, status, base_app_token,
                    base_table_id, withdraw_reason, approved_at, updated_at
             FROM requirement_baselines WHERE id = ?",
        )
        .bind(&baseline_id)
        .fetch_one(&self.pool)
        .await?;

        let _ = self.events.send(EngineEvent::DataChanged {
            domain: "requirements".to_string(),
        });
        Ok(ApproveBaselineResultDto {
            baseline: baseline_row.into(),
            synced_count,
            failed_count,
            sync_operations: ops,
        })
    }

    async fn sync_single_case_to_bitable(
        &self,
        requirement_id: &str,
        tc: &TestCaseDto,
        app_token: &str,
        table_id: &str,
        feishu_bot_id: Option<&str>,
    ) -> EngineResult<SyncOperationDto> {
        let op_key = format!("base_sync:{}:rev{}", tc.id, tc.revision);
        let steps_str = serde_json::to_string(&tc.steps).unwrap_or_else(|_| "[]".to_string());
        let fields = json!({
            "operation_key": op_key,
            "case_id": tc.id,
            "acceptance_id": tc.acceptance_id,
            "case_title": tc.title,
            "case_revision": tc.revision.to_string(),
            "platform": tc.platform,
            "steps_spec": steps_str,
            "sync_status": "synced"
        });
        let now = Utc::now().to_rfc3339();
        let (state, detail) = match self
            .feishu_bots
            .upsert_feishu_bitable_record(
                feishu_bot_id,
                app_token,
                table_id,
                tc.base_record_id.as_deref(),
                fields,
            )
            .await
        {
            Ok((rec_id, rec_url)) => {
                sqlx::query(
                    "UPDATE test_cases
                     SET base_app_token = ?, base_table_id = ?, base_record_id = ?,
                         feishu_record_url = ?, sync_state = 'succeeded', updated_at = ?
                     WHERE id = ?",
                )
                .bind(app_token)
                .bind(table_id)
                .bind(&rec_id)
                .bind(&rec_url)
                .bind(&now)
                .bind(&tc.id)
                .execute(&self.pool)
                .await?;
                ("succeeded".to_string(), format!("已写入多维表格记录 {rec_id}"))
            }
            Err(err) => {
                sqlx::query(
                    "UPDATE test_cases
                     SET base_app_token = ?, base_table_id = ?, sync_state = 'failed', updated_at = ?
                     WHERE id = ?",
                )
                .bind(app_token)
                .bind(table_id)
                .bind(&now)
                .bind(&tc.id)
                .execute(&self.pool)
                .await?;
                ("failed".to_string(), err.to_string())
            }
        };

        sqlx::query(
            "INSERT INTO sync_operations
             (operation_key, requirement_id, test_case_id, connector_id, direction, state, attempts,
              base_app_token, base_table_id, detail, created_at, updated_at)
             VALUES (?, ?, ?, 'feishu_bitable', 'outbound', ?, 1, ?, ?, ?, ?, ?)
             ON CONFLICT(operation_key) DO UPDATE SET
               state = excluded.state,
               attempts = sync_operations.attempts + 1,
               detail = excluded.detail,
               updated_at = excluded.updated_at",
        )
        .bind(&op_key)
        .bind(requirement_id)
        .bind(&tc.id)
        .bind(&state)
        .bind(app_token)
        .bind(table_id)
        .bind(&detail)
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        let row: SyncOpRow = sqlx::query_as(
            "SELECT operation_key, requirement_id, test_case_id, connector_id, direction, state,
                    attempts, base_app_token, base_table_id, detail, created_at, updated_at
             FROM sync_operations WHERE operation_key = ?",
        )
        .bind(&op_key)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.into())
    }

    pub async fn list_baselines(
        &self,
        requirement_id: Option<&str>,
    ) -> EngineResult<Vec<RequirementBaselineDto>> {
        let rows: Vec<BaselineRow> = if let Some(rid) = requirement_id.filter(|s| !s.trim().is_empty()) {
            sqlx::query_as(
                "SELECT id, requirement_id, baseline_no, source_revision, status, base_app_token,
                        base_table_id, withdraw_reason, approved_at, updated_at
                 FROM requirement_baselines
                 WHERE requirement_id = ?
                 ORDER BY approved_at DESC",
            )
            .bind(rid)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query_as(
                "SELECT id, requirement_id, baseline_no, source_revision, status, base_app_token,
                        base_table_id, withdraw_reason, approved_at, updated_at
                 FROM requirement_baselines
                 ORDER BY approved_at DESC
                 LIMIT 50",
            )
            .fetch_all(&self.pool)
            .await?
        };
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn withdraw_baseline(&self, id: &str, reason: &str) -> EngineResult<RequirementBaselineDto> {
        let now = Utc::now().to_rfc3339();
        let res = sqlx::query(
            "UPDATE requirement_baselines
             SET status = 'withdrawn', withdraw_reason = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(reason.trim())
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Err(EngineError::NotFound("未找到指定的需求基线".to_string()));
        }
        let row: BaselineRow = sqlx::query_as(
            "SELECT id, requirement_id, baseline_no, source_revision, status, base_app_token,
                    base_table_id, withdraw_reason, approved_at, updated_at
             FROM requirement_baselines WHERE id = ?",
        )
        .bind(id)
        .fetch_one(&self.pool)
        .await?;

        let (remaining_approved,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM requirement_baselines
             WHERE requirement_id = ? AND status = 'approved'",
        )
        .bind(&row.requirement_id)
        .fetch_one(&self.pool)
        .await?;
        if remaining_approved == 0 {
            sqlx::query("UPDATE requirements SET status = 'draft', updated_at = ? WHERE id = ?")
                .bind(&now)
                .bind(&row.requirement_id)
                .execute(&self.pool)
                .await?;
        }
        Ok(row.into())
    }

    pub async fn list_sync_operations(
        &self,
        requirement_id: Option<&str>,
    ) -> EngineResult<Vec<SyncOperationDto>> {
        let rows: Vec<SyncOpRow> = if let Some(rid) = requirement_id.filter(|s| !s.trim().is_empty()) {
            sqlx::query_as(
                "SELECT operation_key, requirement_id, test_case_id, connector_id, direction, state,
                        attempts, base_app_token, base_table_id, detail, created_at, updated_at
                 FROM sync_operations
                 WHERE requirement_id = ?
                 ORDER BY updated_at DESC
                 LIMIT 50",
            )
            .bind(rid)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query_as(
                "SELECT operation_key, requirement_id, test_case_id, connector_id, direction, state,
                        attempts, base_app_token, base_table_id, detail, created_at, updated_at
                 FROM sync_operations
                 ORDER BY updated_at DESC
                 LIMIT 50",
            )
            .fetch_all(&self.pool)
            .await?
        };
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn retry_sync_operation(
        &self,
        operation_key: &str,
        feishu_bot_id: Option<&str>,
    ) -> EngineResult<SyncOperationDto> {
        let row: Option<SyncOpRow> = sqlx::query_as(
            "SELECT operation_key, requirement_id, test_case_id, connector_id, direction, state,
                    attempts, base_app_token, base_table_id, detail, created_at, updated_at
             FROM sync_operations WHERE operation_key = ?",
        )
        .bind(operation_key)
        .fetch_optional(&self.pool)
        .await?;
        let Some(op) = row else {
            return Err(EngineError::NotFound("未找到指定的同步记录".to_string()));
        };
        let tc_id = op
            .test_case_id
            .as_deref()
            .ok_or_else(|| EngineError::BadRequest("同步记录缺少关联用例 ID".to_string()))?;
        let tc = self.get_test_case(tc_id).await?;
        self.sync_single_case_to_bitable(
            op.requirement_id.as_deref().unwrap_or(""),
            &tc,
            &op.base_app_token,
            &op.base_table_id,
            feishu_bot_id,
        )
        .await
    }

    /// 异步提交飞书文档导入任务（立即返回任务 ID，后台分阶段推进 `reading → drafting → publishing → saving → done`）。
    pub async fn queue_import_job(
        &self,
        req: QueueImportJobRequest,
    ) -> EngineResult<RequirementImportJobDto> {
        let source_ref = req.doc_url_or_token.trim().to_string();
        if source_ref.is_empty() {
            return Err(EngineError::BadRequest("飞书文档链接或 Token 不能为空".to_string()));
        }
        let platforms = normalize_platform_list(&req.platforms, &req.default_platform);
        let platforms_json = serde_json::to_string(&platforms).unwrap_or_else(|_| "[\"web\"]".to_string());
        let id = format!("imp_{}", ulid::Ulid::generate());
        let now = Utc::now().to_rfc3339();
        let revision = if req.revision.trim().is_empty() {
            "rev-1".to_string()
        } else {
            req.revision.trim().to_string()
        };

        sqlx::query(
            "INSERT INTO requirement_import_jobs
             (id, source_ref, source_type, revision, platforms_json, default_target_url,
              feishu_bot_id, agent_id, state, stage, progress_message, progress_current,
              progress_total, progress_percent, error_message, requirement_id, created_at, updated_at)
             VALUES (?, ?, 'feishu_docx', ?, ?, ?, ?, ?, 'queued', 'queued', '已加入后台飞书导入队列...', 0, 0, 2, NULL, NULL, ?, ?)",
        )
        .bind(&id)
        .bind(&source_ref)
        .bind(&revision)
        .bind(&platforms_json)
        .bind(req.default_target_url.trim())
        .bind(req.feishu_bot_id.as_deref().filter(|s| !s.trim().is_empty()))
        .bind(req.agent_id.as_deref().filter(|s| !s.trim().is_empty()))
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        let _ = self.events.send(EngineEvent::DataChanged {
            domain: "requirement_jobs".to_string(),
        });

        let svc = self.clone();
        let job_id = id.clone();
        let req_clone = req.clone();
        tokio::spawn(async move {
            svc.execute_import_job_background(job_id, req_clone, platforms).await;
        });

        let row: ImportJobRow = sqlx::query_as(
            "SELECT id, source_ref, source_type, revision, platforms_json, default_target_url,
                    feishu_bot_id, agent_id, state, stage,
                    progress_message, progress_current, progress_total, progress_percent,
                    error_message, requirement_id, created_at, updated_at
             FROM requirement_import_jobs WHERE id = ?",
        )
        .bind(&id)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.into())
    }

    pub async fn list_import_jobs(&self) -> EngineResult<Vec<RequirementImportJobDto>> {
        let rows: Vec<ImportJobRow> = sqlx::query_as(
            "SELECT id, source_ref, source_type, revision, platforms_json, default_target_url,
                    feishu_bot_id, agent_id, state, stage,
                    progress_message, progress_current, progress_total, progress_percent,
                    error_message, requirement_id, created_at, updated_at
             FROM requirement_import_jobs
             ORDER BY CASE WHEN state IN ('queued', 'running') THEN 0 ELSE 1 END ASC, updated_at DESC
             LIMIT 50",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// 删除非进行中的拆分与导入任务记录（例如清理失败或已完成的历史记录）。
    pub async fn delete_import_job(&self, job_id: &str) -> EngineResult<()> {
        let row: Option<(String,)> =
            sqlx::query_as("SELECT state FROM requirement_import_jobs WHERE id = ?")
                .bind(job_id)
                .fetch_optional(&self.pool)
                .await?;
        let Some((state,)) = row else {
            return Err(EngineError::NotFound("未找到指定的拆分/导入任务".to_string()));
        };
        if matches!(state.as_str(), "queued" | "running") {
            return Err(EngineError::BadRequest(
                "进行中的拆分/导入任务不能删除，请等待任务结束后再操作".to_string(),
            ));
        }
        sqlx::query("DELETE FROM requirement_import_jobs WHERE id = ?")
            .bind(job_id)
            .execute(&self.pool)
            .await?;
        let _ = self.events.send(EngineEvent::DataChanged {
            domain: "requirement_jobs".to_string(),
        });
        Ok(())
    }

    /// 批量清理全部失败状态的拆分与导入任务记录（不影响进行中与已完成记录）。
    pub async fn clear_failed_import_jobs(&self) -> EngineResult<i64> {
        let res = sqlx::query("DELETE FROM requirement_import_jobs WHERE state = 'failed'")
            .execute(&self.pool)
            .await?;
        let deleted = res.rows_affected() as i64;
        if deleted > 0 {
            let _ = self.events.send(EngineEvent::DataChanged {
                domain: "requirement_jobs".to_string(),
            });
        }
        Ok(deleted)
    }

    /// 编辑失败的飞书导入任务参数后原地重置状态并二次重试。
    pub async fn retry_import_job(
        &self,
        job_id: &str,
        req: QueueImportJobRequest,
    ) -> EngineResult<RequirementImportJobDto> {
        let existing: Option<(String, String)> = sqlx::query_as(
            "SELECT state, source_type FROM requirement_import_jobs WHERE id = ?",
        )
        .bind(job_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some((state, source_type)) = existing else {
            return Err(EngineError::NotFound("未找到要重试的导入任务".to_string()));
        };
        if state != "failed" {
            return Err(EngineError::BadRequest(
                "仅失败状态的导入任务支持编辑后二次重试".to_string(),
            ));
        }
        if source_type == "resplit" {
            return Err(EngineError::BadRequest(
                "重新拆分任务请在对应需求详情页重新发起拆分".to_string(),
            ));
        }
        let source_ref = req.doc_url_or_token.trim().to_string();
        if source_ref.is_empty() {
            return Err(EngineError::BadRequest("飞书文档链接或 Token 不能为空".to_string()));
        }
        let platforms = normalize_platform_list(&req.platforms, &req.default_platform);
        let platforms_json =
            serde_json::to_string(&platforms).unwrap_or_else(|_| "[\"web\"]".to_string());
        let revision = if req.revision.trim().is_empty() {
            "rev-1".to_string()
        } else {
            req.revision.trim().to_string()
        };
        let now = Utc::now().to_rfc3339();

        sqlx::query(
            "UPDATE requirement_import_jobs
             SET source_ref = ?, revision = ?, platforms_json = ?, default_target_url = ?,
                 feishu_bot_id = ?, agent_id = ?, state = 'queued', stage = 'queued',
                 progress_message = '已按编辑后的参数重新加入后台飞书导入队列...',
                 progress_current = 0, progress_total = 0, progress_percent = 2,
                 error_message = NULL, requirement_id = NULL, updated_at = ?
             WHERE id = ?",
        )
        .bind(&source_ref)
        .bind(&revision)
        .bind(&platforms_json)
        .bind(req.default_target_url.trim())
        .bind(req.feishu_bot_id.as_deref().filter(|s| !s.trim().is_empty()))
        .bind(req.agent_id.as_deref().filter(|s| !s.trim().is_empty()))
        .bind(&now)
        .bind(job_id)
        .execute(&self.pool)
        .await?;

        let _ = self.events.send(EngineEvent::DataChanged {
            domain: "requirement_jobs".to_string(),
        });

        let svc = self.clone();
        let jid = job_id.to_string();
        let req_clone = req.clone();
        tokio::spawn(async move {
            svc.execute_import_job_background(jid, req_clone, platforms).await;
        });

        let row: ImportJobRow = sqlx::query_as(
            "SELECT id, source_ref, source_type, revision, platforms_json, default_target_url,
                    feishu_bot_id, agent_id, state, stage,
                    progress_message, progress_current, progress_total, progress_percent,
                    error_message, requirement_id, created_at, updated_at
             FROM requirement_import_jobs WHERE id = ?",
        )
        .bind(job_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.into())
    }

    async fn execute_import_job_background(
        &self,
        job_id: String,
        req: QueueImportJobRequest,
        platforms: Vec<String>,
    ) {
        let tracker = SplitJobTracker {
            pool: self.pool.clone(),
            events: self.events.clone(),
            job_id: job_id.clone(),
        };
        tracker
            .report("reading", 5, 0, 1, "正在读取飞书文档 / Wiki / 思维笔记正文...")
            .await;
        let fetched = self
            .feishu_bots
            .fetch_feishu_doc_content(&req.doc_url_or_token, req.feishu_bot_id.as_deref())
            .await;
        let (title, content) = match fetched {
            Ok(pair) => pair,
            Err(err) => {
                let err_str = err.to_string();
                self.finish_import_job(
                    &job_id,
                    "failed",
                    "reading",
                    5,
                    0,
                    1,
                    &format!("读取飞书文档失败：{err_str}"),
                    Some(&err_str),
                    None,
                )
                .await;
                return;
            }
        };

        let split_res = self
            .split_and_save_requirement_with_tracker(
                SplitRequirementRequest {
                    title,
                    content_md: content,
                    source_type: "feishu_docx".to_string(),
                    source_uri: Some(req.doc_url_or_token.trim().to_string()),
                    default_platform: platforms.first().cloned().unwrap_or_else(|| "web".to_string()),
                    platforms,
                    default_target_url: req.default_target_url.clone(),
                    agent_id: req.agent_id.clone(),
                },
                None,
                None,
                Some(&tracker),
            )
            .await;
        let saved = match split_res {
            Ok(s) => s,
            Err(err) => {
                let err_str = err.to_string();
                self.finish_import_job(
                    &job_id,
                    "failed",
                    "drafting",
                    0,
                    0,
                    0,
                    &format!("需求拆分失败：{err_str}"),
                    Some(&err_str),
                    None,
                )
                .await;
                return;
            }
        };

        if !req.revision.trim().is_empty() && req.revision.trim() != "rev-1" {
            let _ = sqlx::query("UPDATE requirements SET source_revision = ? WHERE id = ?")
                .bind(req.revision.trim())
                .bind(&saved.id)
                .execute(&self.pool)
                .await;
        }

        if req.publish_feishu_mindmap {
            tracker
                .report("publishing", 96, 1, 1, "正在发布思维导图至飞书云文档白板...")
                .await;
            let _ = self
                .publish_feishu_mindmap(&saved.id, req.feishu_bot_id.as_deref())
                .await;
        }

        let case_count = saved.cases.len() as i32;
        self.finish_import_job(
            &job_id,
            "succeeded",
            "done",
            100,
            case_count,
            case_count,
            &format!("飞书文档导入与拆分完成，共生成 {case_count} 条测试用例"),
            None,
            Some(&saved.id),
        )
        .await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn finish_import_job(
        &self,
        job_id: &str,
        state: &str,
        stage: &str,
        progress_percent: i32,
        progress_current: i32,
        progress_total: i32,
        progress_message: &str,
        error_message: Option<&str>,
        requirement_id: Option<&str>,
    ) {
        let clamped_pct = if state == "failed" && progress_percent == 0 {
            None
        } else {
            Some(progress_percent.clamp(0, 100))
        };
        let preserve_stage = state == "failed" && stage == "drafting";
        let _ = sqlx::query(
            "UPDATE requirement_import_jobs
             SET state = ?,
                 stage = CASE
                     WHEN ? = 1 AND stage NOT IN ('', 'queued') THEN stage
                     ELSE ?
                 END,
                 progress_percent = COALESCE(?, progress_percent),
                 progress_current = CASE WHEN ? > 0 THEN ? ELSE progress_current END,
                 progress_total = CASE WHEN ? > 0 THEN ? ELSE progress_total END,
                 progress_message = ?,
                 error_message = ?,
                 requirement_id = COALESCE(?, requirement_id),
                 updated_at = ?
             WHERE id = ?",
        )
        .bind(state)
        .bind(if preserve_stage { 1i64 } else { 0i64 })
        .bind(stage)
        .bind(clamped_pct)
        .bind(progress_current)
        .bind(progress_current)
        .bind(progress_total)
        .bind(progress_total)
        .bind(progress_message)
        .bind(error_message)
        .bind(requirement_id)
        .bind(Utc::now().to_rfc3339())
        .bind(job_id)
        .execute(&self.pool)
        .await;
        let _ = self.events.send(EngineEvent::DataChanged {
            domain: "requirements".to_string(),
        });

        if matches!(state, "succeeded" | "failed") {
            let meta: Option<(String, String, Option<String>)> = sqlx::query_as(
                "SELECT source_ref, source_type, agent_id FROM requirement_import_jobs WHERE id = ?",
            )
            .bind(job_id)
            .fetch_optional(&self.pool)
            .await
            .ok()
            .flatten();
            let (source_ref, source_type, agent_id) = meta.unwrap_or_else(|| {
                (job_id.to_string(), "feishu_docx".to_string(), None)
            });
            let kind_label = if source_type == "resplit" {
                "需求重新拆分"
            } else {
                "飞书文档导入与拆分"
            };
            let summary = if state == "succeeded" {
                progress_message.to_string()
            } else {
                error_message
                    .filter(|s| !s.trim().is_empty())
                    .map(|e| format!("{progress_message}（错误：{e}）"))
                    .unwrap_or_else(|| progress_message.to_string())
            };
            self.feishu_bots.notify_agent_task_outcome(
                agent_id.as_deref(),
                "prd",
                format!("{kind_label}「{source_ref}」"),
                state == "succeeded",
                summary,
            );
        }
    }

    async fn resolve_split_agent_meta(
        &self,
        agent_id: Option<&str>,
        preferred_model_id: Option<&str>,
        custom_system_prompt: Option<&str>,
    ) -> (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        AgentCapabilityBundle,
    ) {
        let caps = resolve_agent_capabilities(
            &self.pool,
            &self.skills,
            &self.mcps,
            agent_id,
            "prd",
            true,
        )
        .await;
        if let Some(ref ag) = caps.agent {
            return (
                Some(ag.id.clone()),
                Some(ag.name.clone()),
                preferred_model_id
                    .map(str::to_string)
                    .or_else(|| ag.model_id.clone()),
                custom_system_prompt
                    .map(str::to_string)
                    .or_else(|| Some(ag.system_prompt.clone())),
                caps,
            );
        }
        (
            None,
            Some("需求拆分助手 (ADK-Rust)".to_string()),
            preferred_model_id.map(str::to_string),
            custom_system_prompt.map(str::to_string),
            caps,
        )
    }

    #[allow(clippy::too_many_arguments)]
    async fn generate_mindmap_and_drafts_with_progress(
        &self,
        title: &str,
        content: &str,
        target_platforms: &[String],
        default_target_url: &str,
        preferred_model_id: Option<&str>,
        custom_system_prompt: Option<&str>,
        caps: &AgentCapabilityBundle,
        tracker: Option<&SplitJobTracker>,
    ) -> EngineResult<(PrdMindmapTree, Vec<GeneratedCaseDraft>, Vec<AgentToolCallAudit>)> {
        let mut stage_audits: Vec<AgentToolCallAudit> = Vec::new();
        if !caps.skills.is_empty() {
            let names: Vec<&str> = caps.skills.iter().map(|s| s.name.as_str()).collect();
            stage_audits.push(AgentToolCallAudit {
                tool_name: "mounted_skills".to_string(),
                server_name: None,
                ok: true,
                duration_ms: 0,
                summary: format!("已加载 {} 个需求拆解 SKILL：{}", names.len(), names.join("、")),
            });
        }

        let Some((llm_cfg, adk_llm)) = self.models.resolve_adk_llm(preferred_model_id).await? else {
            if let Some(tr) = tracker {
                tr.report(
                    "generating",
                    75,
                    1,
                    1,
                    "未配置远端大模型，正在使用本地确定性规则引擎快速拆解需求...",
                )
                .await;
            }
            let (tree, drafts) = deterministic_split_requirement(
                title,
                content,
                target_platforms,
                default_target_url,
            );
            return Ok((tree, drafts, stage_audits));
        };

        // 结合当前 PRD Agent 挂载的 SKILL 规范 + 只读 MCP 预查结果，让拆分出的用例真实落地前置账号与跨系统造数要求
        let mut combined_prompt = custom_system_prompt.unwrap_or("").to_string();
        if !caps.skills.is_empty() {
            let skills_txt = caps
                .skills
                .iter()
                .map(|s| format!("### SKILL: {}\n{}", s.name, s.content_md.trim()))
                .collect::<Vec<_>>()
                .join("\n\n");
            combined_prompt.push_str("\n\n## 已挂载的需求拆解 SKILL 规范\n");
            combined_prompt.push_str(&skills_txt);
        }
        if !caps.mcp_tools.is_empty() {
            if let Some(tr) = tracker {
                tr.report(
                    "mcp_enrich",
                    10,
                    0,
                    caps.mcp_tools.len() as i32,
                    format!(
                        "正在通过已挂载的 {} 个只读 MCP 工具检索业务规则与前置数据依赖...",
                        caps.mcp_tools.len()
                    ),
                )
                .await;
            }
            let (mcp_ctx_opt, mcp_audits) = self
                .enrich_prd_context_via_bound_mcps(title, content, caps, &llm_cfg, Arc::clone(&adk_llm))
                .await;
            let mcp_call_count = mcp_audits.len() as i32;
            stage_audits.extend(mcp_audits);
            if let Some(tr) = tracker {
                tr.report(
                    "mcp_enrich",
                    16,
                    mcp_call_count,
                    mcp_call_count.max(1),
                    if mcp_call_count > 0 {
                        format!("MCP 业务上下文补全完成（已调用 {mcp_call_count} 次工具），准备进入需求拆解...")
                    } else {
                        "MCP 预查完成，准备进入需求拆解...".to_string()
                    },
                )
                .await;
            }
            if let Some(mcp_ctx) = mcp_ctx_opt {
                combined_prompt.push_str("\n\n## 已通过挂载 MCP 补充的系统业务规则与前置数据依赖\n");
                combined_prompt.push_str(&mcp_ctx);
            }
        }
        combined_prompt.push_str(
            "\n\n【前置数据与账号要求】每条测试用例的 preconditions 中请明确指出：所需测试账号角色（如老师/班级1学生/班级2学生/无班级学生）及上游跨系统测试数据准备要求（如备授课创建课时/练习任务项、学生学习程度与自学记录），便于后续自动化造数阶段直接衔接。",
        );
        let enriched_prompt = Some(combined_prompt);

        let sections = split_sections_with_context(content);
        let char_len = content.chars().count();
        // 中长文档（多章节/模块分段或 > 4000 字）强制启用语义分段全量覆盖流水线（PLAN_SECTION → AUDIT_SECTION → GENERATE_BATCH）
        // 严禁在已配置真实大模型时静默退化为逐行切片，避免产生偏离业务的伪用例。
        if sections.len() > 1 || char_len > SINGLE_PASS_MAX_CHARS {
            info!(
                title = %title,
                char_len,
                section_count = sections.len(),
                model = %llm_cfg.model_name,
                provider = %llm_cfg.provider,
                mounted_skills = caps.skills.len(),
                mounted_mcp_tools = caps.mcp_tools.len(),
                "starting ADK-Rust semantic segmented PRD coverage split"
            );
            let (tree, drafts) = split_via_adk_segmented_coverage(
                Arc::clone(&adk_llm),
                &llm_cfg,
                title,
                content,
                &sections,
                target_platforms,
                default_target_url,
                enriched_prompt.as_deref(),
                tracker.cloned(),
                Some(self.decision.clone()),
            )
            .await?;
            return Ok((tree, drafts, stage_audits));
        }

        if let Some(tr) = tracker {
            tr.report(
                "generating",
                40,
                0,
                1,
                format!("正在调用大模型「{}」进行短文档单轮 ADK 拆解...", llm_cfg.model_name),
            )
            .await;
        }
        let (mut tree, drafts) = self
            .split_via_adk_single_pass(
                adk_llm,
                &llm_cfg,
                title,
                content,
                target_platforms,
                default_target_url,
                enriched_prompt.as_deref(),
            )
            .await?;
        if let Some(tr) = tracker {
            tr.report(
                "generating",
                86,
                drafts.len() as i32,
                drafts.len().max(1) as i32,
                format!("单轮 ADK 拆解完成，共提取 {} 条测试用例", drafts.len()),
            )
            .await;
        }
        if tree.source_coverage.is_none() {
            tree.source_coverage = Some(build_best_effort_coverage(content, &drafts));
        }
        Ok((tree, drafts, stage_audits))
    }

    /// 需求拆解前的轻量级只读 MCP 知识补全阶段（最多 4 轮工具调用 / 35s 预算）：
    /// 主动利用 PRD Agent 挂载的知识库/代码图谱/数据库只读 MCP 补充线上现状、接口字段与造数前置依赖，并返回完整调用审计记录。
    async fn enrich_prd_context_via_bound_mcps(
        &self,
        title: &str,
        content: &str,
        caps: &AgentCapabilityBundle,
        llm_cfg: &ResolvedLlmConfig,
        adk_llm: Arc<dyn adk_rust::Llm>,
    ) -> (Option<String>, Vec<AgentToolCallAudit>) {
        let audits: Arc<Mutex<Vec<AgentToolCallAudit>>> = Arc::new(Mutex::new(Vec::new()));
        let mut gen_cfg = GenerateContentConfig {
            temperature: Some(0.1),
            max_output_tokens: Some(1500),
            ..GenerateContentConfig::default()
        };
        if llm_cfg.provider.eq_ignore_ascii_case("deepseek")
            || llm_cfg.model_name.to_ascii_lowercase().contains("deepseek")
        {
            adk_rust::RequestOptions::default()
                .with_effort(adk_rust::EffortLevel::Low)
                .apply(&mut gen_cfg);
        }

        let cap_block = caps.build_instruction_block(
            "当前处于【需求拆解前 MCP 上下文补全阶段】：请最多调用 1~3 次最相关的只读 MCP 工具（如搜索业务知识/Wiki/接口契约/数据表结构），提炼出对拆分测试用例与规划前置造数最有价值的 3~8 条关键事实后直接输出简明中文要点；若无命中也请直接简短回复。",
        );
        let mut builder = LlmAgentBuilder::new("prd_mcp_enricher")
            .description("Read-only MCP context enricher before PRD splitting")
            .static_instruction(format!(
                "你是需求拆解前置知识检索助手。\n\n{cap_block}\n\n只调用只读查询工具，绝不执行写操作，最终输出不超过 800 字的结构化业务与数据依赖补充要点。"
            ))
            .model(Arc::clone(&adk_llm))
            .generate_content_config(gen_cfg)
            .max_iterations(4)
            .tool_execution_strategy(ToolExecutionStrategy::Sequential);

        if !caps.skills.is_empty() {
            builder = builder.tool(Arc::new(ReadSkillReferenceAdkTool {
                storage: self.storage.clone(),
                skills: caps.skills.clone(),
                audits: Arc::clone(&audits),
            }));
        }
        // P1：当挂载 MCP 工具超过 14 个时，使用 System 1 决策模型按需求主题筛选最相关的只读工具子集
        let routed_tools = if caps.mcp_tools.len() > 14 {
            let route_ctx = format!(
                "需求拆解前置只读知识检索：{title}\n{}",
                content.chars().take(600).collect::<String>()
            );
            if let Some(routing) = self
                .decision
                .select_relevant_mcp_tools(&route_ctx, &caps.mcp_tools, 14)
                .await
            {
                audits.lock().await.push(AgentToolCallAudit {
                    tool_name: "jev_mcp_routing".to_string(),
                    server_name: Some(routing.model.clone()),
                    ok: true,
                    duration_ms: routing.latency_ms as i64,
                    summary: format!(
                        "System 1 决策路由：从 {} 个 MCP 工具裁剪保留 {} 个高相关工具",
                        routing.total_tools,
                        routing.kept_indices.len()
                    ),
                });
                routing
                    .kept_indices
                    .into_iter()
                    .filter_map(|i| caps.mcp_tools.get(i).cloned())
                    .collect::<Vec<_>>()
            } else {
                caps.mcp_tools.clone()
            }
        } else {
            caps.mcp_tools.clone()
        };
        for desc in &routed_tools {
            builder = builder.tool(Arc::new(McpProxyAdkTool {
                descriptor: desc.clone(),
                mcps: self.mcps.clone(),
                audits: Arc::clone(&audits),
                read_only_guard: true,
                decision: None,
                intent_context: String::new(),
            }));
        }

        let Ok(agent) = builder.build() else {
            return (None, Vec::new());
        };
        let session_service: Arc<dyn SessionService> = Arc::new(InMemorySessionService::new());
        let sid_str = format!("prd_mcp_{}", ulid::Ulid::generate());
        if session_service
            .create(CreateRequest {
                app_name: "ai-workbench-prd-enrich".to_string(),
                user_id: "local_user".to_string(),
                session_id: Some(sid_str.clone()),
                state: HashMap::new(),
            })
            .await
            .is_err()
        {
            return (None, Vec::new());
        }
        let Ok(runner) = Runner::builder()
            .app_name("ai-workbench-prd-enrich")
            .agent(Arc::new(agent))
            .session_service(session_service)
            .build()
        else {
            return (None, Vec::new());
        };

        let prompt = format!(
            "待拆解需求标题：{title}\n需求摘要（前 1600 字）：\n{}\n\n请先尝试调用已挂载的只读 MCP 工具查询相关的线上业务知识、接口口径或测试数据表结构，总结出 3~8 条对用例拆分和前置造数有直接帮助的关键事实。",
            content.chars().take(1600).collect::<String>()
        );
        let (Ok(user_id), Ok(session_id)) = (
            UserId::try_from("local_user"),
            SessionId::try_from(sid_str.as_str()),
        ) else {
            return (None, Vec::new());
        };
        let Ok(invocation) = runner
            .start_with_config(
                user_id,
                session_id,
                Content::new("user").with_text(prompt),
                Some(RunConfig::builder().streaming_mode(StreamingMode::None).build()),
            )
            .await
        else {
            return (None, Vec::new());
        };

        let mut stream = invocation.into_events();
        let mut final_text = String::new();
        let _ = tokio::time::timeout(Duration::from_secs(35), async {
            while let Some(ev) = stream.next().await {
                if let Ok(ev) = ev {
                    if ev.llm_response.error_message.is_some() {
                        break;
                    }
                    if ev.author != "user" {
                        if let Some(ref c) = ev.llm_response.content {
                            if !c.has_function_calls() {
                                let t: String = c
                                    .parts
                                    .iter()
                                    .filter_map(|p| p.text())
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                if !t.trim().is_empty() {
                                    final_text = t;
                                }
                            }
                        }
                    }
                }
            }
        })
        .await;

        let collected_audits = audits.lock().await.clone();
        info!(title = %title, mcp_calls = collected_audits.len(), enriched_chars = final_text.chars().count(), "completed PRD read-only MCP enrichment");
        let trimmed = final_text.trim();
        let ctx_opt = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.chars().take(1600).collect())
        };
        (ctx_opt, collected_audits)
    }

    async fn split_via_adk_single_pass(
        &self,
        adk_llm: Arc<dyn adk_rust::Llm>,
        llm_cfg: &ResolvedLlmConfig,
        title: &str,
        content: &str,
        target_platforms: &[String],
        default_target_url: &str,
        custom_system_prompt: Option<&str>,
    ) -> EngineResult<(PrdMindmapTree, Vec<GeneratedCaseDraft>)> {
        let persona = sanitize_split_persona(custom_system_prompt);
        let primary_platform = target_platforms
            .first()
            .map(String::as_str)
            .unwrap_or("web");
        let platforms_csv = target_platforms.join(", ");
        let multi_platform_rule = if target_platforms.len() > 1 {
            format!(
                "本次选择了多测试平台（{platforms_csv}），请确保每个所选平台均产出对应的端侧可执行测试用例，每条用例的 platform 字段必须严格取自 [{platforms_csv}]。"
            )
        } else {
            format!("所有用例的 platform 字段请设置为 \"{primary_platform}\"。")
        };
        let assertion_rule = if target_platforms.iter().all(|p| p == "web") {
            "status_ok 或 title_equals:... 或 visible_text:... 或 url_contains:..."
        } else {
            "Web 用例使用 status_ok/title_equals:/visible_text:/url_contains:；移动端/桌面端用例写清晰可观察的业务断言（如具体文案、数值口径或界面状态），严禁机械照抄表头或标题"
        };

        let system_prompt = format!(
            "{persona}\n\n\
            请将 <requirement> 中的业务文本拆解为高质量测试用例，忽略文档目录、版本修订表、元信息表头和纯背景说明，仅返回合法 JSON 对象，不要输出多余解释。JSON 结构严格如下：\n\
            {{\n\
              \"root\": \"需求主题\",\n\
              \"modules\": [\n\
                {{\n\
                  \"title\": \"功能模块名称（沿用 PRD 原模块名）\",\n\
                  \"scenarios\": [\n\
                    {{\n\
                      \"title\": \"测试场景\",\n\
                      \"cases\": [\n\
                        {{\n\
                          \"acceptance_id\": \"AC-01\",\n\
                          \"title\": \"测试用例标题\",\n\
                          \"platform\": \"{primary_platform}\",\n\
                          \"priority\": \"P0\",\n\
                          \"preconditions\": \"真实业务前置条件（角色/数据/状态）\",\n\
                          \"target_url\": \"{default_target_url}\",\n\
                          \"assertion_spec\": \"{assertion_rule}\",\n\
                          \"steps\": [\n\
                            {{ \"action\": \"具体可执行操作步骤\", \"expected\": \"可观察的业务预期结果\" }}\n\
                          ]\n\
                        }}\n\
                      ]\n\
                    }}\n\
                  ]\n\
                }}\n\
              ]\n\
            }}\n\
            要求：覆盖正常路径、边界与异常场景，输出 3~16 条高质量可执行测试用例；步骤与预期必须具体可观察。{multi_platform_rule}"
        );

        let clipped: String = content.chars().take(12_000).collect();
        let user_prompt = format!(
            "需求标题：{title}\n目标测试平台（多选）：{platforms_csv}\n默认测试地址：{default_target_url}\n<requirement>\n{clipped}\n</requirement>"
        );

        let mut last_err = None;
        for (attempt, temp) in [(1usize, 0.15f32), (2usize, 0.0f32)] {
            let prompt = if attempt == 1 {
                system_prompt.clone()
            } else {
                format!("{system_prompt}\n注意：上一次返回未通过 JSON 校验，本次请务必只返回一个完整且闭合的 JSON 对象。")
            };
            match run_adk_json_turn(
                Arc::clone(&adk_llm),
                llm_cfg,
                "requirement_splitter_agent",
                &prompt,
                &user_prompt,
                temp,
                8192,
            )
            .await
            .and_then(|raw| parse_llm_split_json(&raw, title, target_platforms, default_target_url))
            {
                Ok(res) => return Ok(res),
                Err(err) => {
                    warn!(attempt, error = %err, "single-pass ADK requirement split attempt failed");
                    last_err = Some(err);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| EngineError::Unavailable("需求拆分失败".to_string())))
    }
}

// ============================================================================
// 语义分段全文覆盖分析引擎（章节/模块感知 + 全局行号溯源 + 自动重试/二分防截断）
// ============================================================================

#[derive(Debug, Clone)]
struct PrdSection<'a> {
    index: usize,
    start_line: usize,
    context_heading: String,
    content: &'a str,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
struct ProposedPoint {
    #[serde(default)]
    module: String,
    #[serde(default)]
    scenario: String,
    #[serde(default)]
    behavior: String,
    #[serde(default)]
    source_line: Option<usize>,
    #[serde(default)]
    quote: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
struct PointBatchResponse {
    #[serde(default)]
    points: Vec<ProposedPoint>,
    #[serde(default)]
    no_testable_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedPointBatch {
    response: PointBatchResponse,
    explicit_points_array: bool,
    top_level_keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
struct PlannedPoint {
    id: String,
    section: usize,
    module: String,
    scenario: String,
    behavior: String,
    source_line: Option<usize>,
    quote: String,
    source_acceptance_ids: Vec<String>,
}

fn sanitize_split_persona(custom_system_prompt: Option<&str>) -> String {
    let default_persona = "你是资深测试架构师与业务质量专家 Agent（底层引擎：adk-rust 3.1），擅长精准理解产品需求文档的业务目标、计算口径、界面交互和边界异常，拆解出贴合真实业务的高质量思维导图与可执行测试用例。";
    match custom_system_prompt.map(str::trim).filter(|s| !s.is_empty()) {
        // 过滤内置全局对话 Agent 的工具调度提示词，避免与内部 JSON 抽取协议冲突
        Some(p)
            if p.contains("split_requirement_to_cases")
                || p.contains("list_requirements")
                || p.contains("list_test_cases")
                || p.contains("已绑定的 MCP 工具") =>
        {
            default_persona.to_string()
        }
        Some(p) => p.to_string(),
        None => default_persona.to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
async fn split_via_adk_segmented_coverage(
    adk_llm: Arc<dyn adk_rust::Llm>,
    llm_cfg: &ResolvedLlmConfig,
    title: &str,
    full_content: &str,
    sections: &[PrdSection<'_>],
    target_platforms: &[String],
    default_target_url: &str,
    custom_system_prompt: Option<&str>,
    tracker: Option<SplitJobTracker>,
    decision: Option<DecisionService>,
) -> EngineResult<(PrdMindmapTree, Vec<GeneratedCaseDraft>)> {
    let persona = sanitize_split_persona(custom_system_prompt);
    let explicit_ids = extract_explicit_acceptance_ids(full_content);
    let all_doc_lines: Arc<Vec<String>> = Arc::new(
        full_content
            .lines()
            .map(str::to_string)
            .collect(),
    );

    let total_sections = sections.len();
    if let Some(ref tr) = tracker {
        tr.report(
            "planning",
            18,
            0,
            total_sections as i32,
            format!(
                "已按章节语义切分为 {total_sections} 段（模型：{}），开始并发规划与独立查漏（0/{total_sections} 段）...",
                llm_cfg.model_name
            ),
        )
        .await;
    }

    let plan_sys = format!(
        "{persona}\n\
        任务：PLAN_SECTION（需求分段业务验收点规划）。严格依据输入 source_lines 与 section_context 输出合法 JSON。\n\
        核心规则：\n\
        1. 重点提取可独立验证的业务功能、计算/统计口径、交互联动、筛选/状态流转、权限/范围边界与空态/异常态。\n\
        2. 严禁把文档概述元信息表（适用对象、本期入口、关联范围、设计基线、文档状态）、版本变更记录表（Changelog/版本号/日期/PM）、目录/Feature List 摘要表、设计理念与背景架构阐述（其具体交互与口径在后续需求详情/MODULE 章节中详述）、原型/Figma 链接、表头字段名（如“项目”“说明”“图示”“需求说明”）拆成验收点！若本段仅包含概述、版本记录、背景架构理念、目录汇总或参考链接而无具体可执行的功能规则，请返回 {{\"points\":[],\"no_testable_reason\":\"本段为文档概述/版本记录/背景架构参考，无独立功能测试点\"}}。\n\
        3. module 必须沿用 PRD 中的业务模块名（参考 section_context，如 MODULE-1 全局范围与页面结构、MODULE-2 学习概览与指标口径等），严禁笼统归类为「核心功能模块」。\n\
        4. scenario 沿用 PRD 场景编号或具体子功能（如 M1.1 进入成长、M2.1 四组概览）。\n\
        5. 将同一功能点的多句细节合并为清晰、高价值、可独立验证的 behavior（每段聚焦精炼 4~15 个核心验收点，不把单句拆碎）。\n\
        6. source_line 必须严格取自输入 source_lines 中对应的全局整数行号。\n\
        只输出合法 JSON 对象：有可测验收点时返回 {{\"points\":[{{\"module\":\"业务模块名\",\"scenario\":\"具体场景名\",\"behavior\":\"完整可验证的业务规则与预期\",\"source_line\":343}}],\"no_testable_reason\":null}}；若本段确实无独立可测功能，必须返回 {{\"points\":[],\"no_testable_reason\":\"简要说明本段为何无独立功能测试点\"}}（严禁 points 为空且 no_testable_reason 为 null）。"
    );

    let audit_sys = format!(
        "{persona}\n\
        任务：AUDIT_SECTION（业务规则独立查漏）。核对原文 source_lines 与已有 candidate_points，仅补充真正遗漏的核心业务规则、统计口径公式、边界条件或空态/异常态。\n\
        规则：不要重复已有验收点，也不要把版本变更表、概述元信息、设计背景或参考链接加入验收点；若无实质业务遗漏，points 必须返回空数组 []。\n\
        只输出合法 JSON 对象：{{\"points\":[{{\"module\":\"业务模块名\",\"scenario\":\"具体场景名\",\"behavior\":\"遗漏的可验证业务规则\",\"source_line\":343}}],\"no_testable_reason\":null}}"
    );

    let planned_sections_done = Arc::new(AtomicUsize::new(0));
    let total_points_found = Arc::new(AtomicUsize::new(0));

    let section_results: Vec<(usize, Vec<PlannedPoint>)> = stream::iter(0..sections.len())
        .map(|idx| {
            let sec = sections[idx].clone();
            let llm = Arc::clone(&adk_llm);
            let cfg = llm_cfg.clone();
            let plan_sys = plan_sys.clone();
            let audit_sys = audit_sys.clone();
            let explicit_ids = explicit_ids.clone();
            let all_doc_lines = Arc::clone(&all_doc_lines);
            let title = title.to_string();
            let sec_tracker = tracker.clone();
            let sec_decision = decision.clone();
            let done_counter = Arc::clone(&planned_sections_done);
            let pts_counter = Arc::clone(&total_points_found);
            async move {
                let source_lines: Vec<(usize, String)> = sec
                    .content
                    .lines()
                    .enumerate()
                    .filter(|(_, line)| !line.trim().is_empty())
                    .map(|(i, line)| (sec.start_line + i, line.trim().to_string()))
                    .collect();
                if source_lines.is_empty() {
                    let done = done_counter.fetch_add(1, Ordering::Relaxed) + 1;
                    let pts = pts_counter.load(Ordering::Relaxed);
                    if let Some(ref tr) = sec_tracker {
                        let pct = 18 + ((done * 40) / total_sections.max(1)) as i32;
                        tr.report(
                            "planning",
                            pct,
                            done as i32,
                            total_sections as i32,
                            format!("语义分段规划与查漏：已完成 {done}/{total_sections} 段（累计提取 {pts} 个验收点）"),
                        )
                        .await;
                    }
                    return Ok::<(usize, Vec<PlannedPoint>), EngineError>((idx, Vec::new()));
                }

                // P2：使用 System 1 决策模型做超高置信度非功能段预过滤（仅跳过纯目录/变更记录/元信息表，加速长文档拆分）
                if let Some(ref dec) = sec_decision {
                    if let Some(pre) = dec
                        .screen_prd_section_testability(&title, &sec.context_heading, sec.content)
                        .await
                    {
                        if pre.should_skip_section() {
                            let done = done_counter.fetch_add(1, Ordering::Relaxed) + 1;
                            let pts = pts_counter.load(Ordering::Relaxed);
                            info!(
                                section = sec.index,
                                kind = %pre.section_kind,
                                conf = pre.section_kind_conf,
                                latency_ms = pre.latency_ms,
                                "Jev System 1 pre-screened non-testable PRD section; skipped System 2 planning"
                            );
                            if let Some(ref tr) = sec_tracker {
                                let pct = 18 + ((done * 40) / total_sections.max(1)) as i32;
                                tr.report(
                                    "planning",
                                    pct,
                                    done as i32,
                                    total_sections as i32,
                                    format!(
                                        "语义分段规划与查漏：已完成 {done}/{total_sections} 段（累计提取 {pts} 个验收点 · Jev 已快速跳过非功能段）"
                                    ),
                                )
                                .await;
                            }
                            return Ok::<(usize, Vec<PlannedPoint>), EngineError>((idx, Vec::new()));
                        }
                    }
                }

                let first_resp = plan_section_with_recovery(
                    Arc::clone(&llm),
                    &cfg,
                    &plan_sys,
                    &title,
                    sec.index,
                    &sec.context_heading,
                    &source_lines,
                    0,
                )
                .await?;

                let audit_points = if first_resp.points.is_empty() {
                    Vec::new()
                } else {
                    let audit_in = json!({
                        "title": title,
                        "section": sec.index,
                        "section_context": sec.context_heading,
                        "source_lines": source_lines,
                        "candidate_points": first_resp.points
                    });
                    match run_adk_json_turn(
                        llm,
                        &cfg,
                        "prd_coverage_auditor",
                        &audit_sys,
                        &audit_in.to_string(),
                        0.0,
                        4096,
                    )
                    .await
                    .and_then(|r| parse_point_batch_response(&r))
                    {
                        Ok(a) => a.response.points,
                        Err(err) => {
                            warn!(section = sec.index, error = %err, "AUDIT_SECTION skipped on non-fatal error");
                            Vec::new()
                        }
                    }
                };

                let combined: Vec<ProposedPoint> =
                    first_resp.points.into_iter().chain(audit_points).collect();
                let planned = validate_planned_points(
                    sec.index,
                    &sec.context_heading,
                    &all_doc_lines,
                    combined,
                    &explicit_ids,
                );
                if planned.is_empty()
                    && first_resp
                        .no_testable_reason
                        .as_deref()
                        .is_none_or(|s| s.trim().is_empty())
                {
                    return Err(EngineError::Unavailable(format!(
                        "PRD 第 {} 段既未拆出验收点，也未给出不可测试说明",
                        sec.index
                    )));
                }
                let done = done_counter.fetch_add(1, Ordering::Relaxed) + 1;
                let pts = pts_counter.fetch_add(planned.len(), Ordering::Relaxed) + planned.len();
                if let Some(ref tr) = sec_tracker {
                    let pct = 18 + ((done * 40) / total_sections.max(1)) as i32;
                    let sec_label: String = sec.context_heading.chars().take(28).collect();
                    tr.report(
                        "planning",
                        pct,
                        done as i32,
                        total_sections as i32,
                        format!(
                            "语义分段规划与查漏：已完成 {done}/{total_sections} 段（累计提取 {pts} 个验收点 · 最新完成：{sec_label}）"
                        ),
                    )
                    .await;
                }
                info!(
                    section = sec.index,
                    context = %sec.context_heading,
                    planned_points = planned.len(),
                    "completed PRD section plan & audit"
                );
                Ok::<(usize, Vec<PlannedPoint>), EngineError>((idx, planned))
            }
        })
        .buffered(PARALLEL_REQUESTS)
        .try_collect()
        .await?;

    let empty_sections = section_results.iter().filter(|(_, p)| p.is_empty()).count();
    let plan: Vec<PlannedPoint> = section_results.into_iter().flat_map(|(_, p)| p).collect();
    if plan.is_empty() {
        return Err(EngineError::Unavailable(
            "全文语义分段未提取出可测试的业务验收点，请检查需求正文是否包含具体功能说明".to_string(),
        ));
    }

    let platforms_csv = target_platforms.join(", ");
    let primary_plat = target_platforms.first().map(String::as_str).unwrap_or("web");
    let multi_plat_hint = if target_platforms.len() > 1 {
        format!(
            "本次选择了多个测试平台 [{platforms_csv}]，请按各验收点对应的端侧合理分配 platform（严格取自 [{platforms_csv}]）并兼顾多端覆盖。"
        )
    } else {
        format!("所有用例的 platform 严格填写 \"{primary_plat}\"。")
    };
    let assertion_hint = if target_platforms.iter().all(|p| p == "web") {
        "assertion_spec 必须使用 Web 确定性前缀：status_ok / visible_text:... / title_equals:... / url_contains:..."
    } else {
        "Web 用例 assertion_spec 使用 status_ok/visible_text:/title_equals:/url_contains:；移动端/桌面端用例写明具体可验证的业务断言（如具体页面元素、数值口径、提示文案或状态变化），严禁简单抄写标题"
    };

    let gen_sys = format!(
        "{persona}\n\
        任务：GENERATE_BATCH（结合原文上下文，为 points 中每条验收点生成 1 条高质量可执行测试用例）。\n\
        核心规则：\n\
        1. acceptance_id 必须逐字使用输入 point 的 id，不增删、不合并、不改写。\n\
        2. 严格依据输入 source（该段 PRD 原文）编写贴合真实业务的 title、preconditions、steps（2~5 步具体交互动作 + 可观察的业务预期结果）和 assertion_spec；保留原文中的关键阈值、口径规则、文案与界面名称。\n\
        3. {multi_plat_hint}\n\
        4. {assertion_hint}。\n\
        只输出合法 JSON 对象：{{\"cases\":[{{\"acceptance_id\":\"PRD-003-001\",\"title\":\"简明清晰的业务测试标题\",\"platform\":\"{primary_plat}\",\"priority\":\"P0|P1|P2\",\"preconditions\":\"明确的角色/学段/数据前置条件\",\"target_url\":\"{default_target_url}\",\"assertion_spec\":\"清晰可验证的预期断言\",\"steps\":[{{\"action\":\"具体可执行步骤\",\"expected\":\"明确可观察的业务结果\"}}]}}]}}"
    );

    // 按所属分段分组并分批（每批最多 POINTS_PER_BATCH 条），确保每批都携带对应分段原文上下文
    let mut batch_jobs: Vec<(usize, Vec<PlannedPoint>)> = Vec::new();
    let mut start = 0usize;
    while start < plan.len() {
        let sec_idx = plan[start].section;
        let mut end = start;
        while end < plan.len() && plan[end].section == sec_idx && (end - start) < POINTS_PER_BATCH {
            end += 1;
        }
        batch_jobs.push((sec_idx, plan[start..end].to_vec()));
        start = end;
    }

    let total_points = plan.len();
    let total_batches = batch_jobs.len();
    if let Some(ref tr) = tracker {
        tr.report(
            "generating",
            60,
            0,
            total_batches as i32,
            format!(
                "分段规划与查漏完成（共提取 {total_points} 个验收点），开始分 {total_batches} 批并发生成测试用例（0/{total_batches} 批）..."
            ),
        )
        .await;
    }

    let section_text_map: Arc<HashMap<usize, (String, String)>> = Arc::new(
        sections
            .iter()
            .map(|s| (s.index, (s.context_heading.clone(), s.content.to_string())))
            .collect(),
    );

    let done_batches = Arc::new(AtomicUsize::new(0));
    let done_cases = Arc::new(AtomicUsize::new(0));

    let batches: Vec<Vec<Value>> = stream::iter(batch_jobs)
        .map(|(sec_idx, batch)| {
            let llm = Arc::clone(&adk_llm);
            let cfg = llm_cfg.clone();
            let gen_sys = gen_sys.clone();
            let title = title.to_string();
            let sec_map = Arc::clone(&section_text_map);
            let batch_tracker = tracker.clone();
            let done_batches_ref = Arc::clone(&done_batches);
            let done_cases_ref = Arc::clone(&done_cases);
            let batch_len = batch.len();
            async move {
                let (sec_ctx, sec_src) = sec_map
                    .get(&sec_idx)
                    .cloned()
                    .unwrap_or_default();
                let res = generate_batch_with_recovery(
                    llm,
                    &cfg,
                    &gen_sys,
                    &title,
                    &sec_ctx,
                    &sec_src,
                    batch,
                    0,
                )
                .await?;
                let b_done = done_batches_ref.fetch_add(1, Ordering::Relaxed) + 1;
                let c_done = done_cases_ref.fetch_add(batch_len, Ordering::Relaxed) + batch_len;
                if let Some(ref tr) = batch_tracker {
                    let pct = 60 + ((b_done * 30) / total_batches.max(1)) as i32;
                    tr.report(
                        "generating",
                        pct,
                        b_done as i32,
                        total_batches as i32,
                        format!(
                            "并发生成测试用例：已完成 {b_done}/{total_batches} 批（已生成 {c_done}/{total_points} 条用例）"
                        ),
                    )
                    .await;
                }
                Ok::<Vec<Value>, EngineError>(res)
            }
        })
        .buffered(PARALLEL_REQUESTS)
        .try_collect()
        .await?;

    let mut by_acc: HashMap<String, Value> = HashMap::new();
    for item in batches.into_iter().flatten() {
        if let Some(ac) = item.get("acceptance_id").and_then(Value::as_str) {
            by_acc.insert(ac.trim().to_string(), item);
        }
    }

    let mut modules: Vec<MindmapModule> = Vec::new();
    let mut drafts = Vec::new();
    let mut coverage_points = Vec::new();

    for (idx, pt) in plan.into_iter().enumerate() {
        let raw_case = by_acc.remove(&pt.id);
        let tc_title = raw_case
            .as_ref()
            .and_then(|c| c.get("title").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&pt.behavior)
            .to_string();
        let raw_plat = raw_case
            .as_ref()
            .and_then(|c| c.get("platform").and_then(Value::as_str))
            .unwrap_or(primary_plat);
        let norm_p = normalize_platform(raw_plat);
        let platform = if target_platforms.iter().any(|p| p == norm_p) {
            norm_p.to_string()
        } else {
            target_platforms[idx % target_platforms.len().max(1)].clone()
        };
        let priority = normalize_priority(
            raw_case
                .as_ref()
                .and_then(|c| c.get("priority").and_then(Value::as_str))
                .unwrap_or("P1"),
        )
        .to_string();
        let preconditions = raw_case
            .as_ref()
            .and_then(|c| c.get("preconditions").and_then(Value::as_str))
            .unwrap_or("被测环境与前置数据已就绪")
            .trim()
            .to_string();
        let target_url = raw_case
            .as_ref()
            .and_then(|c| c.get("target_url").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_target_url)
            .to_string();
        let assertion_spec = raw_case
            .as_ref()
            .and_then(|c| c.get("assertion_spec").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if platform == "web" {
                    "status_ok".to_string()
                } else {
                    pt.behavior.clone()
                }
            });
        let steps = raw_case
            .as_ref()
            .and_then(|c| c.get("steps"))
            .map(parse_steps_value)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                vec![TestStepSpec {
                    action: format!("执行「{tc_title}」业务操作"),
                    expected: format!("界面或接口反馈符合：{}", pt.behavior),
                }]
            });

        let mod_idx = modules
            .iter()
            .position(|m| m.title == pt.module)
            .unwrap_or_else(|| {
                modules.push(MindmapModule {
                    title: pt.module.clone(),
                    scenarios: Vec::new(),
                });
                modules.len() - 1
            });
        let scenarios = &mut modules[mod_idx].scenarios;
        let sc_idx = scenarios
            .iter()
            .position(|s| s.title == pt.scenario)
            .unwrap_or_else(|| {
                scenarios.push(MindmapScenario {
                    title: pt.scenario.clone(),
                    cases: Vec::new(),
                });
                scenarios.len() - 1
            });

        scenarios[sc_idx].cases.push(MindmapLeafCase {
            acceptance_id: pt.id.clone(),
            title: tc_title.clone(),
            platform: platform.clone(),
            priority: priority.clone(),
            test_case_id: None,
            base_record_id: None,
        });
        coverage_points.push(PrdCoveragePoint {
            acceptance_id: pt.id.clone(),
            source_section: pt.section,
            source_line: pt.source_line,
            source_excerpt: pt.quote,
            source_acceptance_ids: pt.source_acceptance_ids,
        });
        drafts.push(GeneratedCaseDraft {
            acceptance_id: pt.id,
            module_path: format!("{}/{}", pt.module, pt.scenario),
            title: tc_title,
            platform,
            priority,
            preconditions,
            target_url,
            steps,
            assertion_spec,
        });
    }

    Ok((
        PrdMindmapTree {
            root: title.to_string(),
            modules,
            source_coverage: Some(PrdSourceCoverage {
                section_count: sections.len(),
                sections_without_testable_requirements: empty_sections,
                points: coverage_points,
            }),
        },
        drafts,
    ))
}

fn plan_section_with_recovery<'a>(
    adk_llm: Arc<dyn adk_rust::Llm>,
    llm_cfg: &'a ResolvedLlmConfig,
    plan_sys: &'a str,
    title: &'a str,
    section_index: usize,
    section_context: &'a str,
    source_lines: &'a [(usize, String)],
    depth: usize,
) -> Pin<Box<dyn Future<Output = EngineResult<PointBatchResponse>> + Send + 'a>> {
    Box::pin(async move {
        let input = json!({
            "title": title,
            "section": section_index,
            "section_context": section_context,
            "source_lines": source_lines,
        });
        let input_str = input.to_string();
        let repair_sys = format!(
            "{plan_sys}\n注意：请输出紧凑、完整的单一 JSON 对象，避免冗长重复；source_line 必须为输入中的整数行号。若本段存在业务功能/规则/交互/口径/异常，必须输出非空 points 数组；若本段确实仅为概述、目录、版本记录、背景理念或参考链接而无独立功能测试点，必须返回 {{\"points\":[],\"no_testable_reason\":\"具体说明\"}}，严禁 points 为空且 no_testable_reason 为 null。"
        );

        let mut last_err = None;
        let mut last_was_explicit_empty = false;
        for (attempt, (prompt, temp)) in [(plan_sys, 0.1f32), (repair_sys.as_str(), 0.0f32)]
            .into_iter()
            .enumerate()
        {
            match run_adk_json_turn(
                Arc::clone(&adk_llm),
                llm_cfg,
                "prd_coverage_planner",
                prompt,
                &input_str,
                temp,
                8192,
            )
            .await
            .and_then(|raw| parse_point_batch_response(&raw))
            {
                Ok(parsed) => {
                    let has_valid_points = parsed
                        .response
                        .points
                        .iter()
                        .any(|p| !p.behavior.trim().is_empty());
                    let has_reason = parsed
                        .response
                        .no_testable_reason
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty());
                    if has_valid_points || has_reason {
                        return Ok(parsed.response);
                    }
                    if parsed.explicit_points_array {
                        last_was_explicit_empty = true;
                        warn!(
                            section = section_index,
                            depth,
                            attempt = attempt + 1,
                            keys = ?parsed.top_level_keys,
                            "PLAN_SECTION returned explicit empty points without no_testable_reason; retrying with repair prompt"
                        );
                        last_err = Some(EngineError::Unavailable(format!(
                            "PRD 第 {section_index} 段既未拆出验收点，也未给出不可测试说明"
                        )));
                    } else {
                        last_was_explicit_empty = false;
                        warn!(
                            section = section_index,
                            depth,
                            attempt = attempt + 1,
                            keys = ?parsed.top_level_keys,
                            "PLAN_SECTION returned JSON without points/no_testable_reason schema; retrying"
                        );
                        last_err = Some(EngineError::Unavailable(format!(
                            "PRD 第 {section_index} 段返回 JSON 缺少 points 字段（实际键：{:?}）",
                            parsed.top_level_keys
                        )));
                    }
                }
                Err(err) => {
                    last_was_explicit_empty = false;
                    warn!(section = section_index, depth, attempt = attempt + 1, error = %err, "PLAN_SECTION attempt failed");
                    last_err = Some(err);
                }
            }
        }

        // 若经明确纠正重试后，模型最终仍显式返回 {"points":[]} 而仅漏填 no_testable_reason，
        // 视为模型确认本段为非功能/概述/背景段，安全跳过而不是一票否决整篇文档；
        // 若全文所有段落都无可测点，外层仍会统一返回明确错误。
        if last_was_explicit_empty {
            warn!(
                section = section_index,
                depth,
                context = %section_context,
                "PLAN_SECTION confirmed explicit empty points across retries; treating section as non-testable"
            );
            return Ok(PointBatchResponse {
                points: Vec::new(),
                no_testable_reason: Some(
                    "模型两次规划均显式返回空验收点（未附原因），已按非功能/概述段自动跳过"
                        .to_string(),
                ),
            });
        }

        // 若单段仍然超长截断/解析失败，自动将本段二分后分别规划，确保单段不拖垮全文
        if depth < 2 && source_lines.len() >= 16 {
            let mid = source_lines.len() / 2;
            warn!(
                section = section_index,
                depth,
                lines = source_lines.len(),
                "subdividing PRD section in half to prevent output truncation"
            );
            let left = plan_section_with_recovery(
                Arc::clone(&adk_llm),
                llm_cfg,
                plan_sys,
                title,
                section_index,
                section_context,
                &source_lines[..mid],
                depth + 1,
            )
            .await?;
            let right = plan_section_with_recovery(
                adk_llm,
                llm_cfg,
                plan_sys,
                title,
                section_index,
                section_context,
                &source_lines[mid..],
                depth + 1,
            )
            .await?;
            let mut merged_points = left.points;
            merged_points.extend(right.points);
            let reason = left.no_testable_reason.or(right.no_testable_reason);
            return Ok(PointBatchResponse {
                points: merged_points,
                no_testable_reason: reason,
            });
        }

        Err(last_err.unwrap_or_else(|| {
            EngineError::Unavailable(format!("第 {section_index} 段验收点规划失败"))
        }))
    })
}

fn generate_batch_with_recovery<'a>(
    adk_llm: Arc<dyn adk_rust::Llm>,
    llm_cfg: &'a ResolvedLlmConfig,
    gen_sys: &'a str,
    title: &'a str,
    section_context: &'a str,
    section_source: &'a str,
    batch: Vec<PlannedPoint>,
    depth: usize,
) -> Pin<Box<dyn Future<Output = EngineResult<Vec<Value>>> + Send + 'a>> {
    Box::pin(async move {
        let clipped_src: String = section_source.chars().take(4_500).collect();
        let input = json!({
            "title": title,
            "section_context": section_context,
            "source": clipped_src,
            "points": batch,
        });
        let input_str = input.to_string();
        let repair_sys = format!(
            "{gen_sys}\n注意：请输出完整闭合的 JSON 对象 {{\"cases\":[...]}}，确保包含所有输入 acceptance_id。"
        );

        let mut last_err = None;
        for (prompt, temp) in [(gen_sys, 0.1f32), (repair_sys.as_str(), 0.0f32)] {
            match run_adk_json_turn(
                Arc::clone(&adk_llm),
                llm_cfg,
                "prd_case_batch_gen",
                prompt,
                &input_str,
                temp,
                8192,
            )
            .await
            .and_then(|raw| parse_json_value::<Value>(&raw))
            {
                Ok(parsed) => {
                    let cases = parsed
                        .get("cases")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    if !cases.is_empty() {
                        return Ok(cases);
                    }
                    last_err = Some(EngineError::Unavailable("批次未返回有效 cases 数组".to_string()));
                }
                Err(err) => {
                    warn!(batch_len = batch.len(), depth, error = %err, "GENERATE_BATCH attempt failed");
                    last_err = Some(err);
                }
            }
        }

        if depth < 2 && batch.len() > 2 {
            let mid = batch.len() / 2;
            let right_batch = batch[mid..].to_vec();
            let left_batch = batch[..mid].to_vec();
            let mut left = generate_batch_with_recovery(
                Arc::clone(&adk_llm),
                llm_cfg,
                gen_sys,
                title,
                section_context,
                section_source,
                left_batch,
                depth + 1,
            )
            .await?;
            let right = generate_batch_with_recovery(
                adk_llm,
                llm_cfg,
                gen_sys,
                title,
                section_context,
                section_source,
                right_batch,
                depth + 1,
            )
            .await?;
            left.extend(right);
            return Ok(left);
        }

        Err(last_err.unwrap_or_else(|| EngineError::Unavailable("批次生成测试用例失败".to_string())))
    })
}

async fn run_adk_json_turn(
    adk_llm: Arc<dyn adk_rust::Llm>,
    llm_cfg: &ResolvedLlmConfig,
    agent_name: &str,
    system_prompt: &str,
    user_prompt: &str,
    temperature: f32,
    max_output_tokens: i32,
) -> EngineResult<String> {
    let session_id_str = format!("prd_{}", ulid::Ulid::generate());
    let gen_cfg = structured_json_generation_config(
        &llm_cfg.provider,
        &llm_cfg.model_name,
        temperature,
        max_output_tokens,
    );
    let agent = LlmAgentBuilder::new(agent_name)
        .description("AI Workbench Local Requirement Splitter (ADK-Rust 3.1)")
        .static_instruction(system_prompt.to_string())
        .model(adk_llm)
        .generate_content_config(gen_cfg)
        .max_iterations(1)
        .build()
        .map_err(|e| EngineError::Unavailable(format!("构建 ADK 需求拆分 Agent 失败：{e}")))?;

    let session_service: Arc<dyn SessionService> = Arc::new(InMemorySessionService::new());
    session_service
        .create(CreateRequest {
            app_name: "ai-workbench-prd".to_string(),
            user_id: "local_user".to_string(),
            session_id: Some(session_id_str.clone()),
            state: HashMap::new(),
        })
        .await
        .map_err(|e| EngineError::Unavailable(format!("创建 ADK 拆分会话失败：{e}")))?;

    let runner = Runner::builder()
        .app_name("ai-workbench-prd")
        .agent(Arc::new(agent))
        .session_service(session_service)
        .build()
        .map_err(|e| EngineError::Unavailable(format!("构建 ADK Runner 失败：{e}")))?;

    let user_id = UserId::try_from("local_user")
        .map_err(|e| EngineError::Internal(format!("invalid ADK user_id: {e}")))?;
    let session_id = SessionId::try_from(session_id_str.as_str())
        .map_err(|e| EngineError::Internal(format!("invalid ADK session_id: {e}")))?;
    let run_cfg = RunConfig::builder()
        .streaming_mode(StreamingMode::None)
        .build();

    let invocation = runner
        .start_with_config(
            user_id,
            session_id,
            Content::new("user").with_text(user_prompt.to_string()),
            Some(run_cfg),
        )
        .await
        .map_err(|e| EngineError::Unavailable(format!("启动 ADK 需求拆分失败：{e}")))?;

    let mut stream = invocation.into_events();
    let mut raw_text = String::new();
    let mut hit_max_tokens = false;
    while let Some(item) = stream.next().await {
        match item {
            Ok(ev) => {
                if ev.llm_response.partial {
                    continue;
                }
                if let Some(err_msg) = ev.llm_response.error_message {
                    return Err(EngineError::Unavailable(format!(
                        "ADK 需求拆分模型报错：{err_msg}"
                    )));
                }
                if ev.llm_response.finish_reason == Some(FinishReason::MaxTokens) {
                    hit_max_tokens = true;
                }
                if ev.author != "user" {
                    if let Some(content) = ev.llm_response.content {
                        for text in content.parts.iter().filter_map(|p| p.text()) {
                            raw_text.push_str(text);
                        }
                    }
                }
            }
            Err(err) => {
                return Err(EngineError::Unavailable(format!(
                    "读取 ADK 需求拆分流失败：{err}"
                )));
            }
        }
    }
    if hit_max_tokens {
        return Err(EngineError::Unavailable(
            "模型单次 JSON 输出达到 token 上限被截断，需要自动缩小分段重试".to_string(),
        ));
    }
    Ok(raw_text)
}

fn is_chapter_heading(trimmed: &str) -> bool {
    if trimmed.is_empty() || trimmed.chars().count() > 60 {
        return false;
    }
    if trimmed.starts_with("# ") {
        return true;
    }
    ["一、", "二、", "三、", "四、", "五、", "六、", "七、", "八、", "九、", "十、"]
        .iter()
        .any(|p| trimmed.starts_with(p))
}

fn is_module_heading(trimmed: &str) -> bool {
    if trimmed.is_empty() || trimmed.chars().count() > 70 {
        return false;
    }
    if trimmed.starts_with("## ") {
        return true;
    }
    let up = trimmed.to_ascii_uppercase();
    up.starts_with("MODULE-") || up.starts_with("MODULE ")
}

fn is_sub_heading(trimmed: &str) -> bool {
    if trimmed.is_empty() || trimmed.chars().count() > 60 {
        return false;
    }
    if trimmed.starts_with("### ") {
        return true;
    }
    // 识别如 M1.1 / 3.1 这类子场景标题
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 4 && (bytes[0] == b'M' || bytes[0] == b'm') && bytes[1].is_ascii_digit() {
        return trimmed.contains('.');
    }
    if bytes.len() >= 4
        && bytes[0].is_ascii_digit()
        && bytes[1] == b'.'
        && bytes[2].is_ascii_digit()
    {
        return true;
    }
    false
}

/// 语义感知分段器：优先在章节（一、/二、/五、）和模块（MODULE-N / ## ）边界切分，
/// 并为每个分段携带当前章节与模块面包屑上下文以及精确的全文起始行号。
fn split_sections_with_context(source: &str) -> Vec<PrdSection<'_>> {
    let mut line_spans: Vec<(usize, usize, usize, &str)> = Vec::new();
    let mut byte_pos = 0usize;
    for (idx, seg) in source.split_inclusive('\n').enumerate() {
        let end = byte_pos + seg.len();
        line_spans.push((idx + 1, byte_pos, end, seg.trim()));
        byte_pos = end;
    }
    if byte_pos < source.len() {
        line_spans.push((
            line_spans.len() + 1,
            byte_pos,
            source.len(),
            source[byte_pos..].trim(),
        ));
    }

    let mut sections: Vec<PrdSection<'_>> = Vec::new();
    let mut active_chapter = String::new();
    let mut active_module = String::new();

    let mut chunk_start_byte = 0usize;
    let mut chunk_start_line = 1usize;
    let mut chunk_chars = 0usize;
    let mut chunk_context = String::new();

    let format_ctx = |ch: &str, md: &str| -> String {
        match (ch.is_empty(), md.is_empty()) {
            (false, false) => format!("{ch} > {md}"),
            (false, true) => ch.to_string(),
            (true, false) => md.to_string(),
            (true, true) => String::new(),
        }
    };

    for (line_no, start_b, end_b, trimmed) in &line_spans {
        let is_ch = is_chapter_heading(trimmed);
        let is_mod = !is_ch && is_module_heading(trimmed);
        let is_sub = !is_ch && !is_mod && is_sub_heading(trimmed);
        let line_chars = source[*start_b..*end_b].chars().count();

        let should_flush = (is_ch && chunk_chars >= 600)
            || (is_mod && chunk_chars >= 900)
            || (is_sub && chunk_chars >= 2_400)
            || (chunk_chars > 0 && chunk_chars + line_chars > SECTION_CHARS);

        if should_flush {
            let slice = &source[chunk_start_byte..*start_b];
            if !slice.trim().is_empty() {
                let ctx = if chunk_context.is_empty() {
                    format_ctx(&active_chapter, &active_module)
                } else {
                    chunk_context.clone()
                };
                sections.push(PrdSection {
                    index: sections.len() + 1,
                    start_line: chunk_start_line,
                    context_heading: ctx,
                    content: slice,
                });
            }
            chunk_start_byte = *start_b;
            chunk_start_line = *line_no;
            chunk_chars = 0;
            chunk_context = format_ctx(&active_chapter, &active_module);
        }

        if is_ch {
            active_chapter = trimmed.trim_start_matches('#').trim().to_string();
            active_module.clear();
            if chunk_chars == 0 {
                chunk_context = format_ctx(&active_chapter, &active_module);
            }
        } else if is_mod {
            active_module = trimmed.trim_start_matches('#').trim().to_string();
            if chunk_chars == 0 || chunk_context == active_chapter {
                chunk_context = format_ctx(&active_chapter, &active_module);
            }
        }

        chunk_chars += line_chars;
    }

    if chunk_start_byte < source.len() {
        let slice = &source[chunk_start_byte..];
        if !slice.trim().is_empty() {
            let ctx = if chunk_context.is_empty() {
                format_ctx(&active_chapter, &active_module)
            } else {
                chunk_context
            };
            sections.push(PrdSection {
                index: sections.len() + 1,
                start_line: chunk_start_line,
                context_heading: ctx,
                content: slice,
            });
        }
    }

    sections
}

fn extract_explicit_acceptance_ids(content: &str) -> Vec<String> {
    let mut set = BTreeSet::new();
    for token in content.split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_') {
        let up = token.to_ascii_uppercase();
        if (up.starts_with("AC-") || up.starts_with("REQ-")) && up.len() >= 4 {
            set.insert(up);
        }
    }
    set.into_iter().collect()
}

fn validate_planned_points(
    section: usize,
    section_context: &str,
    all_doc_lines: &[String],
    points: Vec<ProposedPoint>,
    explicit_ids: &[String],
) -> Vec<PlannedPoint> {
    let fallback_mod = section_context
        .rsplit('>')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("业务模块");
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for p in points {
        let raw_mod = p.module.trim();
        let module = if raw_mod.is_empty() || raw_mod == "核心功能模块" || raw_mod == "核心验收模块" {
            fallback_mod.to_string()
        } else {
            raw_mod.to_string()
        };
        let raw_scenario = p.scenario.trim();
        let scenario = if raw_scenario.is_empty() {
            "核心场景".to_string()
        } else {
            raw_scenario.to_string()
        };
        let behavior = p.behavior.trim().to_string();
        if behavior.is_empty() {
            continue;
        }
        let resolved_line = p
            .source_line
            .and_then(|n| n.checked_sub(1).and_then(|i| all_doc_lines.get(i)))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let q = p.quote.trim();
                (q.chars().count() >= 4)
                    .then(|| all_doc_lines.iter().find(|l| l.contains(q)).map(|s| s.trim()))
                    .flatten()
            })
            .unwrap_or(&behavior);
        let quote = resolved_line.to_string();
        if !seen.insert((module.clone(), scenario.clone(), behavior.clone())) {
            continue;
        }
        let upper = quote.to_ascii_uppercase();
        let matched_ids: Vec<String> = explicit_ids
            .iter()
            .filter(|id| upper.contains(id.as_str()))
            .cloned()
            .collect();
        out.push(PlannedPoint {
            id: format!("PRD-{section:03}-{:03}", out.len() + 1),
            section,
            module,
            scenario,
            behavior,
            source_line: p.source_line,
            quote,
            source_acceptance_ids: matched_ids,
        });
    }
    out
}

fn build_best_effort_coverage(content: &str, drafts: &[GeneratedCaseDraft]) -> PrdSourceCoverage {
    let lines: Vec<(usize, &str)> = content
        .lines()
        .enumerate()
        .map(|(i, l)| (i + 1, l.trim()))
        .filter(|(_, l)| !l.is_empty())
        .collect();
    let explicit_ids = extract_explicit_acceptance_ids(content);
    let mut points = Vec::with_capacity(drafts.len());
    for d in drafts {
        let matched = lines
            .iter()
            .find(|(_, l)| {
                l.contains(&d.acceptance_id)
                    || d.title
                        .split(|c: char| c.is_whitespace() || matches!(c, '[' | ']' | '：' | ':'))
                        .filter(|w| w.chars().count() >= 3)
                        .any(|w| l.contains(w))
            })
            .copied();
        let (source_line, excerpt) = match matched {
            Some((ln, txt)) => (Some(ln), txt.to_string()),
            None => (None, d.title.clone()),
        };
        let upper = excerpt.to_ascii_uppercase();
        let matched_ids = explicit_ids
            .iter()
            .filter(|id| upper.contains(id.as_str()))
            .cloned()
            .collect();
        points.push(PrdCoveragePoint {
            acceptance_id: d.acceptance_id.clone(),
            source_section: 1,
            source_line,
            source_excerpt: excerpt,
            source_acceptance_ids: matched_ids,
        });
    }
    PrdSourceCoverage {
        section_count: split_sections_with_context(content).len().max(1),
        sections_without_testable_requirements: 0,
        points,
    }
}

/// 用例执行前纯规则校验（不依赖外部网络/模型）。
pub fn evaluate_case_preflight(tc: &TestCaseDto) -> CasePreflightResultDto {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    if tc.archived {
        errors.push(PreflightIssueDto {
            code: "CASE_ARCHIVED".to_string(),
            message: "该测试用例已归档，恢复归档后才能进入自动化执行".to_string(),
        });
    }
    if tc.steps.is_empty() {
        warnings.push(PreflightIssueDto {
            code: "STEPS_EMPTY".to_string(),
            message: "尚未填写细化操作步骤，设备自动化将退化为依据标题和断言执行".to_string(),
        });
    }

    let assertion = tc.assertion_spec.trim();
    let normalized_assertion = (!assertion.is_empty()).then(|| assertion.to_string());
    if assertion.is_empty() {
        errors.push(PreflightIssueDto {
            code: "ASSERTION_MISSING".to_string(),
            message: "缺少验收断言（assertion_spec 不能为空）".to_string(),
        });
    }

    if tc.platform.eq_ignore_ascii_case("web") {
        if !assertion.is_empty() && assertion != "status_ok" {
            let valid_prefix = SUPPORTED_WEB_ASSERTION_PREFIXES.iter().any(|prefix| {
                assertion
                    .strip_prefix(prefix)
                    .is_some_and(|rest| !rest.trim().is_empty())
            });
            if !valid_prefix {
                errors.push(PreflightIssueDto {
                    code: "ASSERTION_UNSUPPORTED".to_string(),
                    message: format!(
                        "Web 确定性执行器暂不支持断言 `{assertion}`，请使用 status_ok / title_equals:... / visible_text:... / url_contains:..."
                    ),
                });
            }
        }
        let url = tc.target_url.trim();
        if url.is_empty() {
            warnings.push(PreflightIssueDto {
                code: "TARGET_URL_MISSING".to_string(),
                message: "Web 用例未填写 target_url，执行时需在运行控制台提供兜底地址".to_string(),
            });
        } else if !(url.starts_with("http://") || url.starts_with("https://")) {
            errors.push(PreflightIssueDto {
                code: "TARGET_URL_INVALID".to_string(),
                message: "target_url 必须以 http:// 或 https:// 开头".to_string(),
            });
        }
    } else if !assertion.is_empty() {
        warnings.push(PreflightIssueDto {
            code: "DEVICE_AGENT_EVALUATED".to_string(),
            message: format!(
                "平台 `{}` 将由 ADK-Rust 设备自动化 Agent（Skydive / 截图）结合控件树语义判定断言",
                tc.platform
            ),
        });
    }

    CasePreflightResultDto {
        executable: errors.is_empty(),
        normalized_assertion,
        errors,
        warnings,
    }
}

fn parse_json_value<T: for<'de> Deserialize<'de>>(raw: &str) -> EngineResult<T> {
    let cleaned = extract_json_object(raw)
        .ok_or_else(|| EngineError::Unavailable("模型未返回合法的 JSON 对象".to_string()))?;
    serde_json::from_str(cleaned)
        .map_err(|_| EngineError::Unavailable("解析模型输出的 JSON 失败".to_string()))
}

fn parse_point_batch_response(raw: &str) -> EngineResult<ParsedPointBatch> {
    let root: Value = parse_json_value(raw)?;
    let obj = root
        .as_object()
        .and_then(|m| {
            if m.contains_key("points")
                || m.contains_key("acceptance_points")
                || m.contains_key("test_points")
                || m.contains_key("items")
                || m.contains_key("no_testable_reason")
                || m.contains_key("reason")
                || m.contains_key("skip_reason")
            {
                Some(m)
            } else {
                m.get("data")
                    .or_else(|| m.get("result"))
                    .and_then(Value::as_object)
                    .or(Some(m))
            }
        })
        .ok_or_else(|| EngineError::Unavailable("模型返回的 JSON 顶层不是对象".to_string()))?;

    let top_level_keys: Vec<String> = obj.keys().cloned().collect();
    let raw_points_arr = obj
        .get("points")
        .or_else(|| obj.get("acceptance_points"))
        .or_else(|| obj.get("test_points"))
        .or_else(|| obj.get("items"))
        .and_then(Value::as_array);
    let explicit_points_array = raw_points_arr.is_some();

    let mut points = Vec::new();
    if let Some(arr) = raw_points_arr {
        for item in arr {
            let Some(m) = item.as_object() else { continue };
            let module = m
                .get("module")
                .or_else(|| m.get("module_name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let behavior = m
                .get("behavior")
                .or_else(|| m.get("description"))
                .or_else(|| m.get("rule"))
                .or_else(|| m.get("expected"))
                .or_else(|| m.get("detail"))
                .or_else(|| m.get("requirement"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if behavior.is_empty() {
                continue;
            }
            let scenario = m
                .get("scenario")
                .or_else(|| m.get("sub_module"))
                .or_else(|| m.get("feature"))
                .or_else(|| m.get("title"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let source_line = m.get("source_line").and_then(|v| {
                v.as_u64()
                    .map(|n| n as usize)
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<usize>().ok()))
            });
            let quote = m
                .get("quote")
                .or_else(|| m.get("source_excerpt"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            points.push(ProposedPoint {
                module,
                scenario,
                behavior,
                source_line,
                quote,
            });
        }
    }

    let no_testable_reason = obj
        .get("no_testable_reason")
        .or_else(|| obj.get("reason"))
        .or_else(|| obj.get("skip_reason"))
        .or_else(|| obj.get("explanation"))
        .or_else(|| obj.get("note"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    Ok(ParsedPointBatch {
        response: PointBatchResponse {
            points,
            no_testable_reason,
        },
        explicit_points_array,
        top_level_keys,
    })
}

fn parse_steps_value(val: &Value) -> Vec<TestStepSpec> {
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    if let Some(s) = item.as_str() {
                        Some(TestStepSpec {
                            action: s.to_string(),
                            expected: "符合预期".to_string(),
                        })
                    } else {
                        let action = item
                            .get("action")
                            .or_else(|| item.get("detail"))
                            .or_else(|| item.get("step"))
                            .and_then(Value::as_str)?
                            .trim()
                            .to_string();
                        let expected = item
                            .get("expected")
                            .or_else(|| item.get("assertion"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        Some(TestStepSpec { action, expected })
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_llm_split_json(
    raw: &str,
    fallback_title: &str,
    target_platforms: &[String],
    default_target_url: &str,
) -> EngineResult<(PrdMindmapTree, Vec<GeneratedCaseDraft>)> {
    let parsed: Value = parse_json_value(raw)?;
    let root_obj = parsed.get("mindmap").unwrap_or(&parsed);
    let root = root_obj
        .get("root")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_title)
        .to_string();

    let raw_modules = root_obj
        .get("modules")
        .and_then(Value::as_array)
        .ok_or_else(|| EngineError::Unavailable("模型 JSON 缺少 modules 字段".to_string()))?;

    let mut modules = Vec::new();
    let mut drafts = Vec::new();
    let mut seq = 1usize;

    for m in raw_modules {
        let mod_title = m
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("核心功能模块")
            .to_string();
        let mut scenarios = Vec::new();
        for sc in m
            .get("scenarios")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let sc_title = sc
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("主流程验证")
                .to_string();
            let mut leaf_cases = Vec::new();
            for c in sc
                .get("cases")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                let tc_title = c
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let Some(tc_title) = tc_title else { continue };
                let ac_id = c
                    .get("acceptance_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("AC-{seq:02}"));
                seq += 1;

                let raw_plat = normalize_platform(
                    c.get("platform")
                        .and_then(Value::as_str)
                        .unwrap_or_else(|| {
                            target_platforms
                                .first()
                                .map(String::as_str)
                                .unwrap_or("web")
                        }),
                );
                let platform = if target_platforms.iter().any(|p| p == raw_plat) {
                    raw_plat.to_string()
                } else {
                    target_platforms[(seq - 2) % target_platforms.len().max(1)].clone()
                };
                let priority = normalize_priority(
                    c.get("priority").and_then(Value::as_str).unwrap_or("P1"),
                )
                .to_string();
                let preconditions = c
                    .get("preconditions")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let target_url = c
                    .get("target_url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(default_target_url)
                    .to_string();
                let assertion_spec = c
                    .get("assertion_spec")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("status_ok")
                    .to_string();
                let steps = c
                    .get("steps")
                    .map(parse_steps_value)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        vec![TestStepSpec {
                            action: format!("执行「{tc_title}」核心操作流程"),
                            expected: format!("满足断言 {assertion_spec}"),
                        }]
                    });

                leaf_cases.push(MindmapLeafCase {
                    acceptance_id: ac_id.clone(),
                    title: tc_title.clone(),
                    platform: platform.clone(),
                    priority: priority.clone(),
                    test_case_id: None,
                    base_record_id: None,
                });
                drafts.push(GeneratedCaseDraft {
                    acceptance_id: ac_id,
                    module_path: format!("{mod_title}/{sc_title}"),
                    title: tc_title,
                    platform,
                    priority,
                    preconditions,
                    target_url,
                    steps,
                    assertion_spec,
                });
            }
            if !leaf_cases.is_empty() {
                scenarios.push(MindmapScenario {
                    title: sc_title,
                    cases: leaf_cases,
                });
            }
        }
        if !scenarios.is_empty() {
            modules.push(MindmapModule {
                title: mod_title,
                scenarios,
            });
        }
    }

    if drafts.is_empty() {
        return Err(EngineError::Unavailable("模型未拆出任何有效测试用例".to_string()));
    }

    Ok((
        PrdMindmapTree {
            root,
            modules,
            source_coverage: None,
        },
        drafts,
    ))
}

/// 离线/无模型时的确定性结构化拆分器：按 Markdown 标题、列表项拆分为带原文行号覆盖溯源的多端测试用例。
fn deterministic_split_requirement(
    title: &str,
    content: &str,
    target_platforms: &[String],
    default_target_url: &str,
) -> (PrdMindmapTree, Vec<GeneratedCaseDraft>) {
    let platforms: Vec<String> = if target_platforms.is_empty() {
        vec!["web".to_string()]
    } else {
        target_platforms.to_vec()
    };
    let mut current_module = "核心功能模块".to_string();
    let mut module_buckets: Vec<(String, Vec<(usize, String)>)> = Vec::new();

    for (line_idx, raw_line) in content.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if is_chapter_heading(line) || is_module_heading(line) {
            let h = line.trim_start_matches('#').trim();
            if !h.is_empty() {
                current_module = h.to_string();
            }
            continue;
        }
        if let Some(heading) = line.strip_prefix("### ") {
            let h = heading.trim();
            if !h.is_empty() {
                current_module = h.to_string();
            }
            continue;
        }
        // 离线兜底模式跳过纯元信息表头和章节噪声
        if matches!(
            line,
            "项目" | "说明" | "日期" | "阶段" | "变更说明" | "版本号" | "PM" | "变更内容"
                | "模块" | "本期能力" | "学生获得什么" | "模块/场景" | "图示" | "需求说明"
                | "适用对象" | "本期入口" | "关联范围" | "设计基线" | "文档状态"
        ) {
            continue;
        }
        if current_module.contains("版本与进度") || current_module.contains("设计与关联材料") {
            continue;
        }
        let cleaned = line
            .trim_start_matches("- ")
            .trim_start_matches("* ")
            .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == '、' || c == ')')
            .trim();
        if cleaned.chars().count() < 4 {
            continue;
        }
        if let Some((_, list)) = module_buckets.iter_mut().find(|(m, _)| m == &current_module) {
            list.push((line_idx + 1, cleaned.to_string()));
        } else {
            module_buckets.push((current_module.clone(), vec![(line_idx + 1, cleaned.to_string())]));
        }
    }

    if module_buckets.is_empty() {
        module_buckets.push((
            "核心验收模块".to_string(),
            vec![
                (1, format!("验证「{title}」主流程功能可用性")),
                (1, format!("验证「{title}」边界输入与异常提示")),
            ],
        ));
    }

    let explicit_ids = extract_explicit_acceptance_ids(content);
    let mut modules = Vec::new();
    let mut drafts = Vec::new();
    let mut cov_points = Vec::new();
    let mut seq = 1usize;

    for (mod_name, items) in module_buckets {
        let mut leaf_cases = Vec::new();
        for (line_no, item) in items.into_iter().take(12) {
            for plat in &platforms {
                let ac_id = format!("AC-{seq:02}");
                seq += 1;
                let base_title: String = item.chars().take(56).collect();
                let case_title = if platforms.len() > 1 {
                    format!("[{}] {base_title}", platform_display_label(plat))
                } else {
                    base_title
                };
                let priority = if seq <= 3 { "P0" } else { "P1" }.to_string();
                let assertion_spec = if plat == "web" && !default_target_url.is_empty() {
                    "status_ok".to_string()
                } else {
                    format!("visible_text:{case_title}")
                };

                leaf_cases.push(MindmapLeafCase {
                    acceptance_id: ac_id.clone(),
                    title: case_title.clone(),
                    platform: plat.clone(),
                    priority: priority.clone(),
                    test_case_id: None,
                    base_record_id: None,
                });
                let upper = item.to_ascii_uppercase();
                cov_points.push(PrdCoveragePoint {
                    acceptance_id: ac_id.clone(),
                    source_section: 1,
                    source_line: Some(line_no),
                    source_excerpt: item.clone(),
                    source_acceptance_ids: explicit_ids
                        .iter()
                        .filter(|id| upper.contains(id.as_str()))
                        .cloned()
                        .collect(),
                });
                drafts.push(GeneratedCaseDraft {
                    acceptance_id: ac_id,
                    module_path: format!("{mod_name}/核心验证"),
                    title: case_title.clone(),
                    platform: plat.clone(),
                    priority,
                    preconditions: format!(
                        "目标平台（{}）应用与本地测试环境已就绪",
                        platform_display_label(plat)
                    ),
                    target_url: if plat == "web" || plat.starts_with("desktop_") {
                        default_target_url.to_string()
                    } else {
                        String::new()
                    },
                    steps: vec![
                        TestStepSpec {
                            action: format!(
                                "在 {} 端进入被测页面或应用，准备测试：{case_title}",
                                platform_display_label(plat)
                            ),
                            expected: "界面正常加载无报错".to_string(),
                        },
                        TestStepSpec {
                            action: format!("执行需求条目验证：{item}"),
                            expected: "实际行为符合需求验收标准".to_string(),
                        },
                    ],
                    assertion_spec,
                });
            }
        }
        modules.push(MindmapModule {
            title: mod_name,
            scenarios: vec![MindmapScenario {
                title: "核心验证".to_string(),
                cases: leaf_cases,
            }],
        });
    }

    (
        PrdMindmapTree {
            root: title.to_string(),
            modules,
            source_coverage: Some(PrdSourceCoverage {
                section_count: split_sections_with_context(content).len().max(1),
                sections_without_testable_requirements: 0,
                points: cov_points,
            }),
        },
        drafts,
    )
}

fn bump_revision_label(current: &str) -> String {
    if let Some(num) = current
        .trim()
        .strip_prefix("rev-")
        .and_then(|s| s.parse::<u32>().ok())
    {
        format!("rev-{}", num + 1)
    } else {
        format!("{}-r2", current.trim())
    }
}

fn normalize_platform_list(platforms: &[String], default_platform: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in platforms {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let norm = normalize_platform(trimmed).to_string();
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    if out.is_empty() {
        out.push(normalize_platform(default_platform).to_string());
    }
    out
}

fn platform_display_label(platform: &str) -> &'static str {
    match platform {
        "harmony" => "HarmonyOS",
        "android" => "Android",
        "ios" => "iOS",
        "desktop_macos" => "macOS",
        "desktop_windows" => "Windows",
        "desktop_linux" => "Linux",
        _ => "Web",
    }
}

fn infer_title_from_markdown(content: &str) -> String {
    for line in content.lines() {
        let t = line.trim().trim_start_matches('#').trim();
        if !t.is_empty() {
            return t.chars().take(48).collect();
        }
    }
    "未命名需求".to_string()
}

fn extract_json_object(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if end > start {
            return Some(&trimmed[start..=end]);
        }
    }
    None
}

fn normalize_platform(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "android" => "android",
        "harmony" | "harmonyos" => "harmony",
        "ios" => "ios",
        "desktop_macos" | "macos" => "desktop_macos",
        "desktop_windows" | "windows" => "desktop_windows",
        "desktop_linux" | "linux" => "desktop_linux",
        _ => "web",
    }
}

fn normalize_priority(raw: &str) -> &'static str {
    match raw.trim().to_ascii_uppercase().as_str() {
        "P0" => "P0",
        "P2" => "P2",
        _ => "P1",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_point_batch_distinguishes_explicit_empty_from_missing_schema() {
        let explicit = parse_point_batch_response(r#"{"points":[],"no_testable_reason":null}"#)
            .expect("should parse explicit empty");
        assert!(explicit.explicit_points_array);
        assert!(explicit.response.points.is_empty());
        assert!(explicit.response.no_testable_reason.is_none());

        let missing_schema = parse_point_batch_response(r#"{"unexpected":"value"}"#)
            .expect("should parse json object");
        assert!(!missing_schema.explicit_points_array);
        assert!(missing_schema.response.points.is_empty());
        assert!(missing_schema.response.no_testable_reason.is_none());
    }

    #[test]
    fn parse_point_batch_accepts_wrapped_aliases_and_reason_fallbacks() {
        let wrapped = parse_point_batch_response(
            r#"{"data":{"acceptance_points":[{"module_name":"学习概览","feature":"","description":"展示今日学习时长与题数","source_line":"12"}]}}"#,
        )
        .expect("should parse wrapped aliases");
        assert!(wrapped.explicit_points_array);
        assert_eq!(wrapped.response.points.len(), 1);
        assert_eq!(wrapped.response.points[0].module, "学习概览");
        assert_eq!(wrapped.response.points[0].source_line, Some(12));

        let reason_alias = parse_point_batch_response(
            r#"{"points":[],"reason":"本段为文档版本变更记录，无可测功能"}"#,
        )
        .expect("should parse reason alias");
        assert_eq!(
            reason_alias.response.no_testable_reason.as_deref(),
            Some("本段为文档版本变更记录，无可测功能")
        );
    }

    #[test]
    fn validate_planned_points_keeps_valid_behavior_even_when_scenario_empty() {
        let doc_lines = vec!["第一行".to_string(), "学生进入首页展示成长卡片".to_string()];
        let planned = validate_planned_points(
            1,
            "MODULE-1 首页成长",
            &doc_lines,
            vec![ProposedPoint {
                module: String::new(),
                scenario: String::new(),
                behavior: "学生进入首页展示成长卡片".to_string(),
                source_line: Some(2),
                quote: String::new(),
            }],
            &[],
        );
        assert_eq!(planned.len(), 1);
        assert_eq!(planned[0].module, "MODULE-1 首页成长");
        assert_eq!(planned[0].scenario, "核心场景");
    }
}
