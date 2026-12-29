use std::collections::VecDeque;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use shared_protocol::PrunedUiNode;

use crate::error::AppError;
use crate::modules::memories::domain::redact_memory_secrets;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceAgentMode {
    /// 图片 + 剪枝控件树回合制模式（04 专册 §3.3）
    TurnBased,
    /// 类 Skydive 边缘实时帧流 + dHash 变化感知模式（04 专册 §3.3）
    RealtimeStream,
}

impl DeviceAgentMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TurnBased => "turn_based",
            Self::RealtimeStream => "realtime_stream",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "turn_based" | "image" => Some(Self::TurnBased),
            "realtime_stream" | "skydive" => Some(Self::RealtimeStream),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceRunPurpose {
    #[default]
    Trial,
    Acceptance,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartDeviceAgentRunRequest {
    pub device_id: String,
    #[serde(default)]
    pub purpose: DeviceRunPurpose,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub test_case_id: Option<String>,
    #[serde(default = "default_turn_based")]
    pub mode: DeviceAgentMode,
    #[serde(default = "default_max_steps")]
    pub max_steps: u8,
    #[serde(default = "default_stream_fps")]
    pub stream_fps: u8,
    #[serde(default = "default_dhash_threshold")]
    pub dhash_threshold: u8,
    /// Skydive 实时流混合控件树策略：
    /// - `None`（默认智能混合）：PC 宿主机每步极速附带原生 AXUIElement 控件树，移动端遇阻塞/重复时按需触发 uiautomator 兜底；
    /// - `Some(true)`：强制每步附带轻量化纯控件树；
    /// - `Some(false)`：纯视觉 Skydive（不采集控件树）。
    #[serde(default)]
    pub hybrid_ui_tree: Option<bool>,
    #[serde(default)]
    pub credential_ids: Vec<String>,
    #[serde(default)]
    pub prd_document_id: Option<String>,
    /// 调度优先级 0..=9，数值越大越先执行；缺省 5。
    #[serde(default)]
    pub priority: Option<u8>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StartBatchDeviceAgentRunRequest {
    #[serde(default)]
    pub purpose: DeviceRunPurpose,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub test_case_ids: Vec<String>,
    pub device_ids: Vec<String>,
    #[serde(default = "default_turn_based")]
    pub mode: DeviceAgentMode,
    #[serde(default = "default_max_steps")]
    pub max_steps: u8,
    #[serde(default = "default_stream_fps")]
    pub stream_fps: u8,
    #[serde(default = "default_dhash_threshold")]
    pub dhash_threshold: u8,
    #[serde(default)]
    pub hybrid_ui_tree: Option<bool>,
    #[serde(default)]
    pub credential_ids: Vec<String>,
    #[serde(default)]
    pub prd_document_id: Option<String>,
    #[serde(default)]
    pub goal: String,
    /// 批量调度优先级 0..=9；缺省 5。
    #[serde(default)]
    pub priority: Option<u8>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BatchRunErrorDto {
    pub device_id: String,
    pub test_case_id: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct BatchRunDispatchDto {
    pub started: Vec<DeviceAgentRunDto>,
    pub errors: Vec<BatchRunErrorDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceScheduleSnapshotDto {
    pub device_id: String,
    pub platform: String,
    pub online: bool,
    pub busy: bool,
    pub temperature_celsius: Option<f32>,
    pub battery_percent: Option<i32>,
    pub cooldown_until: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceSchedulePlanDto {
    pub assignments: Vec<crate::modules::device_agent::scheduler::ScheduleAssignment>,
    pub unassigned: Vec<crate::modules::device_agent::scheduler::UnassignedCase>,
    pub devices: Vec<DeviceScheduleSnapshotDto>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateTestCredentialRequest {
    pub label: String,
    #[serde(default)]
    pub target_scope: String,
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default = "default_private_scope")]
    pub visibility_scope: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TestCredentialDto {
    pub id: String,
    pub project_id: String,
    pub owner_user_id: String,
    pub visibility_scope: String,
    pub label: String,
    pub target_scope: String,
    pub username: String,
    pub masked_password: String,
    pub notes: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateDeviceTestCaseRequest {
    pub title: String,
    #[serde(default = "default_platform")]
    pub platform: String,
    #[serde(default)]
    pub preconditions: Option<String>,
    pub steps_spec: Value,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "default_private_scope")]
    pub visibility_scope: String,
}

fn default_platform() -> String {
    "android".to_string()
}

fn default_private_scope() -> String {
    "private".to_string()
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceTestCaseDto {
    pub id: String,
    pub project_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prd_id: Option<String>,
    pub owner_user_id: Option<String>,
    pub visibility_scope: String,
    pub title: String,
    pub platform: String,
    pub revision: i32,
    pub review_status: String,
    pub preconditions: Option<String>,
    pub steps_spec: Value,
    pub tags: Vec<String>,
    pub updated_at: DateTime<Utc>,
}

fn default_turn_based() -> DeviceAgentMode {
    DeviceAgentMode::TurnBased
}

fn default_max_steps() -> u8 {
    4
}

fn default_stream_fps() -> u8 {
    4
}

fn default_dhash_threshold() -> u8 {
    4
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceAgentStepDto {
    pub id: String,
    pub step_index: i32,
    pub mode: String,
    pub thought: String,
    pub action_type: String,
    pub action_payload: Value,
    pub input_payload: Value,
    pub output_payload: Value,
    pub receipt_ok: bool,
    pub receipt_summary: String,
    pub dhash_hex: Option<String>,
    pub changed_bits: i32,
    pub ui_nodes_count: i32,
    pub before_artifact_id: Option<String>,
    pub after_artifact_id: Option<String>,
    pub duration_ms: i32,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceAgentRunDto {
    pub id: String,
    pub project_id: String,
    pub device_id: String,
    pub edge_agent_id: String,
    pub owner_user_id: String,
    pub visibility_scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prd_document_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_case_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_case_title: Option<String>,
    pub mode: String,
    pub goal: String,
    pub max_steps: i32,
    pub status: String,
    pub acceptance_outcome: String,
    pub verdict: Option<String>,
    pub model_name: Option<String>,
    pub stream_frames_observed: i32,
    pub stream_frames_skipped_static: i32,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_summary: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<DeviceAgentStepDto>>,
}

/// 云端 VLM 产出的单步受控真机动作决策（严格校验，模型输出永不直接当作任意命令）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VlmAgentDecision {
    pub thought: String,
    pub action: String, // tap | swipe | input_text | key | wait | assert_done | assert_fail
    #[serde(default)]
    pub ref_id: Option<String>,
    #[serde(default)]
    pub x: Option<f32>,
    #[serde(default)]
    pub y: Option<f32>,
    #[serde(default)]
    pub to_x: Option<f32>,
    #[serde(default)]
    pub to_y: Option<f32>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub submit: Option<bool>,
    #[serde(default)]
    pub clear_first: Option<bool>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub wait_ms: Option<u32>,
    #[serde(default)]
    pub verdict: Option<String>,
}

/// 04 专册 §3.4：`RunBudgetGuard` 重复调用指纹熔断器。
/// 5 步窗口内同一指纹重复第 3 次返回警告提示，第 4 次立即熔断为 `circuit_broken`。
#[derive(Debug, Default)]
pub struct RunBudgetGuard {
    recent_fingerprints: VecDeque<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetCheck {
    Allow,
    WarnRepeat,
    CircuitBreak,
}

impl RunBudgetGuard {
    pub fn record_and_check(&mut self, decision: &VlmAgentDecision) -> BudgetCheck {
        let fp = format!(
            "{}:{}:{:.2}:{:.2}:{}:{}:{}",
            decision.action,
            decision.ref_id.as_deref().unwrap_or(""),
            decision.x.unwrap_or(-1.0),
            decision.y.unwrap_or(-1.0),
            decision.key.as_deref().unwrap_or(""),
            decision.text.as_deref().unwrap_or(""),
            decision.url.as_deref().unwrap_or(""),
        );
        self.recent_fingerprints.push_back(fp.clone());
        while self.recent_fingerprints.len() > 5 {
            self.recent_fingerprints.pop_front();
        }
        let count = self
            .recent_fingerprints
            .iter()
            .filter(|x| *x == &fp)
            .count();
        if count >= 4 {
            BudgetCheck::CircuitBreak
        } else if count == 3 {
            BudgetCheck::WarnRepeat
        } else {
            BudgetCheck::Allow
        }
    }
}

pub fn validate_start_request(req: &StartDeviceAgentRunRequest) -> Result<(), AppError> {
    if req.device_id.trim().is_empty() {
        return Err(AppError::BadRequest("device_id is required".to_string()));
    }
    let goal = req.goal.trim();
    let has_case = req
        .test_case_id
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if goal.is_empty() && !has_case {
        return Err(AppError::BadRequest(
            "goal or test_case_id is required".to_string(),
        ));
    }
    if goal.len() > 2500 {
        return Err(AppError::BadRequest(
            "goal must be at most 2500 bytes".to_string(),
        ));
    }
    if !(1..=20).contains(&req.max_steps) {
        return Err(AppError::BadRequest(
            "max_steps must be between 1 and 20".to_string(),
        ));
    }
    if req.priority.is_some_and(|p| p > 9) {
        return Err(AppError::BadRequest(
            "priority must be between 0 and 9".to_string(),
        ));
    }
    Ok(())
}

/// 解析云端 VLM 返回的 JSON 动作决策，若提供 `ref_id` 则结合剪枝控件树自动解析精准归一化坐标。
pub fn parse_vlm_decision(raw: &str, ui_tree: &[PrunedUiNode]) -> Result<VlmAgentDecision, String> {
    let trimmed = raw.trim();
    let json_slice = extract_json_object(trimmed).ok_or_else(|| {
        format!(
            "cloud VLM did not return a JSON object: {}",
            trimmed.chars().take(160).collect::<String>()
        )
    })?;
    let mut parsed: VlmAgentDecision =
        serde_json::from_str(json_slice).map_err(|e| format!("invalid VLM decision json: {e}"))?;

    parsed.action = parsed.action.trim().to_ascii_lowercase();
    if !matches!(
        parsed.action.as_str(),
        "tap"
            | "swipe"
            | "input_text"
            | "key"
            | "navigate_url"
            | "wait"
            | "assert_done"
            | "assert_fail"
    ) {
        return Err(format!("unsupported VLM action '{}'", parsed.action));
    }

    // 若 VLM 选用控件树 ref_id（例如 e12），直接映射到精准中心坐标
    if let Some(ref rid) = parsed.ref_id {
        if let Some(node) = ui_tree.iter().find(|n| n.ref_id == *rid) {
            parsed.x = Some(node.center_x);
            parsed.y = Some(node.center_y);
        }
    }

    if let Some(x) = parsed.x {
        parsed.x = Some(x.clamp(0.0, 1.0));
    }
    if let Some(y) = parsed.y {
        parsed.y = Some(y.clamp(0.0, 1.0));
    }
    if let Some(tx) = parsed.to_x {
        parsed.to_x = Some(tx.clamp(0.0, 1.0));
    }
    if let Some(ty) = parsed.to_y {
        parsed.to_y = Some(ty.clamp(0.0, 1.0));
    }
    if parsed.thought.trim().is_empty() {
        parsed.thought = format!("执行云端规划动作 {}", parsed.action);
    }
    Ok(parsed)
}

fn extract_json_object(s: &str) -> Option<&str> {
    let start = s.find('{')?;
    let end = s.rfind('}')?;
    if end > start {
        Some(&s[start..=end])
    } else {
        None
    }
}

/// 脱敏账号标识（用于多维度测试证明：证明本次用到的测试账号身份，但不暴露完整敏感信息或明文凭据）。
pub fn mask_account_identifier(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "***".to_string();
    }
    if let Some((local, domain)) = trimmed.split_once('@') {
        let chars: Vec<char> = local.chars().collect();
        let masked_local = if chars.len() <= 2 {
            format!("{}***", chars.first().copied().unwrap_or('*'))
        } else {
            format!(
                "{}{}***{}",
                chars[0],
                chars[1],
                chars.last().copied().unwrap_or('*')
            )
        };
        return format!("{masked_local}@{domain}");
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 3 {
        format!("{}***", chars[0])
    } else if chars.len() <= 7 {
        format!("{}{}***{}", chars[0], chars[1], chars[chars.len() - 1])
    } else {
        let head: String = chars.iter().take(3).collect();
        let tail: String = chars.iter().skip(chars.len() - 3).collect();
        format!("{head}****{tail}")
    }
}

/// 提取文本中引用的加密凭据占位符 `{{CRED:<id>:<field>}}`（证明凭据代填发生，绝不记录明文）。
pub fn extract_credential_placeholders(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut cursor = text;
    while let Some(start) = cursor.find("{{CRED:") {
        let rest = &cursor[start..];
        if let Some(end) = rest.find("}}") {
            let token = &rest[..end + 2];
            if !found.iter().any(|x| x == token) {
                found.push(token.to_string());
            }
            cursor = &rest[end + 2..];
        } else {
            break;
        }
    }
    found
}

/// 构造结构化、脱敏后的自动化测试步骤「接口/动作入参」证明。
pub fn build_step_input_payload(decision: &VlmAgentDecision, mode: DeviceAgentMode) -> Value {
    let endpoint = match decision.action.as_str() {
        "assert_done" | "assert_fail" => "cloud://device_agent/device_finish_test",
        "wait" => "cloud://device_agent/wait_and_observe",
        "navigate_url" => "POST /internal/v1/edge/control (navigate_url)",
        _ => "POST /internal/v1/edge/control",
    };

    let mut params = serde_json::Map::new();
    if let Some(ref r) = decision.ref_id {
        params.insert("ref_id".to_string(), json!(r));
    }
    if let Some(x) = decision.x {
        params.insert("x".to_string(), json!(x));
    }
    if let Some(y) = decision.y {
        params.insert("y".to_string(), json!(y));
    }
    if let Some(tx) = decision.to_x {
        params.insert("to_x".to_string(), json!(tx));
    }
    if let Some(ty) = decision.to_y {
        params.insert("to_y".to_string(), json!(ty));
    }
    if let Some(ref url) = decision.url {
        params.insert("url".to_string(), json!(redact_memory_secrets(url).0));
    }
    if let Some(ref key) = decision.key {
        params.insert("key".to_string(), json!(key));
    }
    if let Some(ms) = decision.wait_ms {
        params.insert("wait_ms".to_string(), json!(ms));
    }
    if let Some(cf) = decision.clear_first {
        params.insert("clear_first".to_string(), json!(cf));
    }
    if let Some(sub) = decision.submit {
        params.insert("submit".to_string(), json!(sub));
    }
    let mut cred_placeholders = Vec::new();
    if let Some(ref text) = decision.text {
        cred_placeholders = extract_credential_placeholders(text);
        let (safe_text, _) = redact_memory_secrets(text);
        params.insert("text".to_string(), json!(safe_text));
    }
    if let Some(ref verdict) = decision.verdict {
        params.insert("verdict".to_string(), json!(redact_memory_secrets(verdict).0));
    }

    json!({
        "interface": endpoint,
        "action": decision.action,
        "execution_mode": mode.as_str(),
        "parameters": Value::Object(params),
        "credential_placeholders": cred_placeholders,
        "redaction_applied": true
    })
}

/// 构造结构化、脱敏后的自动化测试步骤「接口/回执出参」证明。
#[allow(clippy::too_many_arguments)]
pub fn build_step_output_payload(
    receipt_ok: bool,
    receipt_summary: &str,
    dhash_hex: Option<&str>,
    changed_bits: i32,
    ui_nodes_count: i32,
    duration_ms: i32,
    before_artifact_id: Option<&str>,
    after_artifact_id: Option<&str>,
) -> Value {
    json!({
        "ok": receipt_ok,
        "status_code": if receipt_ok { "OK" } else { "EXECUTION_ERROR" },
        "receipt_summary": redact_memory_secrets(receipt_summary).0,
        "duration_ms": duration_ms,
        "perception": {
            "dhash_hex": dhash_hex,
            "changed_bits": changed_bits,
            "ui_nodes_count": ui_nodes_count
        },
        "artifacts": {
            "before_screenshot_id": before_artifact_id,
            "after_screenshot_id": after_artifact_id
        },
        "redaction_applied": true
    })
}

/// 生成面向归档与验收评审的可读版 Markdown 自动化测试证明报告。
pub fn render_evidence_markdown(run: &DeviceAgentRunDto) -> String {
    let mut lines = Vec::new();
    let title = run
        .test_case_title
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("自动化实测任务");
    lines.push(format!("# 自动化测试多维度证明报告 — {title}"));
    lines.push(String::new());
    lines.push("## 1. 基本信息与执行结果".to_string());
    lines.push(format!("- **Run ID**: `{}`", run.id));
    lines.push(format!("- **最终状态**: `{}`", run.status));
    lines.push(format!("- **结构化验收结果**: `{}`", run.acceptance_outcome));
    lines.push(format!(
        "- **执行模式**: `{}`",
        if run.mode == "realtime_stream" {
            "Skydive 实时流 + 混合控件树 (realtime_stream)"
        } else {
            "图片 + 原生控件树 (turn_based)"
        }
    ));
    if let Some(ref a) = run.agent_name {
        lines.push(format!("- **驱动 Agent**: {a}"));
    }
    if let Some(ref m) = run.model_name {
        lines.push(format!("- **推理模型**: `{m}`"));
    }
    lines.push(format!(
        "- **起止时间**: {} ~ {}",
        run.started_at.to_rfc3339(),
        run.finished_at
            .map(|t| t.to_rfc3339())
            .unwrap_or_else(|| "进行中".to_string())
    ));
    lines.push(format!(
        "- **Agent 执行摘要**: {}",
        run.verdict.as_deref().unwrap_or("无")
    ));
    lines.push(format!("- **业务目标**: {}", run.goal));
    lines.push(String::new());

    lines.push("## 2. 执行主体、测试账号与环境证明".to_string());
    if let Some(ref ev) = run.evidence_summary {
        if let Some(exec) = ev.get("executor") {
            lines.push(format!(
                "- **工作台执行人**: {} (`{}` / `{}`)",
                exec.get("display_name")
                    .and_then(Value::as_str)
                    .unwrap_or("未知"),
                exec.get("email").and_then(Value::as_str).unwrap_or("-"),
                exec.get("user_id").and_then(Value::as_str).unwrap_or(&run.owner_user_id)
            ));
        }
        if let Some(dev) = ev.get("target_device") {
            lines.push(format!(
                "- **目标设备**: {}（平台: `{}` · 型号: `{}` · 设备 ID: `{}` · 边缘节点: `{}`）",
                dev.get("device_name")
                    .and_then(Value::as_str)
                    .unwrap_or(&run.device_id),
                dev.get("platform").and_then(Value::as_str).unwrap_or("-"),
                dev.get("model").and_then(Value::as_str).unwrap_or("-"),
                run.device_id,
                dev.get("edge_hostname")
                    .and_then(Value::as_str)
                    .unwrap_or(&run.edge_agent_id)
            ));
        }
        if let Some(creds) = ev.get("used_credentials").and_then(Value::as_array) {
            if creds.is_empty() {
                lines.push("- **被测系统账号**: 本次未挂载加密测试账号凭据".to_string());
            } else {
                lines.push("- **被测系统账号（云端密文代填，密码未落盘）**:".to_string());
                for c in creds {
                    lines.push(format!(
                        "  - `{}`（标签: {} · 目标域: {} · 脱敏账号: `{}`）",
                        c.get("credential_id").and_then(Value::as_str).unwrap_or("-"),
                        c.get("label").and_then(Value::as_str).unwrap_or("-"),
                        c.get("target_scope").and_then(Value::as_str).unwrap_or("-"),
                        c.get("username_masked")
                            .and_then(Value::as_str)
                            .unwrap_or("***")
                    ));
                }
            }
        }
    }
    lines.push(String::new());

    lines.push("## 3. 逐步骤接口入参、出参与截图证据明细".to_string());
    if let Some(ref steps) = run.steps {
        for s in steps {
            lines.push(format!(
                "### 步骤 #{} · `{}` · {}（{} ms）",
                s.step_index,
                s.action_type,
                if s.receipt_ok { "成功" } else { "失败/异常" },
                s.duration_ms
            ));
            lines.push(format!("- **业务推理**: {}", s.thought));
            lines.push(format!("- **执行回执**: {}", s.receipt_summary));
            lines.push(format!(
                "- **截图证明 ID**: 执行前=`{}` · 执行后=`{}`",
                s.before_artifact_id.as_deref().unwrap_or("无"),
                s.after_artifact_id.as_deref().unwrap_or("无")
            ));
            lines.push("- **接口入参（已脱敏）**:".to_string());
            lines.push("```json".to_string());
            lines.push(
                serde_json::to_string_pretty(&s.input_payload).unwrap_or_else(|_| "{}".to_string()),
            );
            lines.push("```".to_string());
            lines.push("- **接口出参（已脱敏）**:".to_string());
            lines.push("```json".to_string());
            lines.push(
                serde_json::to_string_pretty(&s.output_payload)
                    .unwrap_or_else(|_| "{}".to_string()),
            );
            lines.push("```".to_string());
            lines.push(String::new());
        }
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_ref_id_and_trips_budget_guard_on_fourth_repeat() {
        let nodes = vec![PrunedUiNode {
            ref_id: "e3".to_string(),
            role: "Button".to_string(),
            text: "确认".to_string(),
            content_desc: String::new(),
            resource_id: "btn_ok".to_string(),
            clickable: true,
            bounds: [200, 300, 400, 500],
            center_x: 0.3,
            center_y: 0.4,
        }];
        let raw =
            "```json\n{\"thought\":\"点击确认按钮\",\"action\":\"tap\",\"ref_id\":\"e3\"}\n```";
        let dec = parse_vlm_decision(raw, &nodes).expect("parse ok");
        assert_eq!(dec.action, "tap");
        assert_eq!(dec.x, Some(0.3));
        assert_eq!(dec.y, Some(0.4));

        let mut guard = RunBudgetGuard::default();
        assert_eq!(guard.record_and_check(&dec), BudgetCheck::Allow);
        assert_eq!(guard.record_and_check(&dec), BudgetCheck::Allow);
        assert_eq!(guard.record_and_check(&dec), BudgetCheck::WarnRepeat);
        assert_eq!(guard.record_and_check(&dec), BudgetCheck::CircuitBreak);
    }

    #[test]
    fn masks_accounts_and_redacts_step_io_while_preserving_placeholders() {
        assert_eq!(
            mask_account_identifier("qa_admin@pilot.local"),
            "qa***n@pilot.local"
        );
        assert_eq!(mask_account_identifier("13812345678"), "138****678");

        let dec = VlmAgentDecision {
            thought: "填入账号".to_string(),
            action: "input_text".to_string(),
            ref_id: Some("e4".to_string()),
            x: None,
            y: None,
            to_x: None,
            to_y: None,
            text: Some("{{CRED:cred_01:username}} Bearer sk-secret1234567890abcdef".to_string()),
            submit: Some(true),
            clear_first: Some(true),
            key: None,
            url: None,
            wait_ms: None,
            verdict: None,
        };
        let input = build_step_input_payload(&dec, DeviceAgentMode::TurnBased);
        assert_eq!(
            input["credential_placeholders"],
            json!(["{{CRED:cred_01:username}}"])
        );
        let text_out = input["parameters"]["text"].as_str().unwrap_or("");
        assert!(text_out.contains("{{CRED:cred_01:username}}"));
        assert!(!text_out.contains("sk-secret1234567890abcdef"));
    }
}
