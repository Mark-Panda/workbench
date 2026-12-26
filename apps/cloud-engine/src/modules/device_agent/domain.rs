use std::collections::VecDeque;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use shared_protocol::PrunedUiNode;

use crate::error::AppError;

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

#[derive(Debug, Clone, Deserialize)]
pub struct StartDeviceAgentRunRequest {
    pub device_id: String,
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
}

#[derive(Debug, Clone, Deserialize)]
pub struct StartBatchDeviceAgentRunRequest {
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
    pub owner_user_id: Option<String>,
    pub visibility_scope: String,
    pub title: String,
    pub platform: String,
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
    pub test_case_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_case_title: Option<String>,
    pub mode: String,
    pub goal: String,
    pub max_steps: i32,
    pub status: String,
    pub verdict: Option<String>,
    pub model_name: Option<String>,
    pub stream_frames_observed: i32,
    pub stream_frames_skipped_static: i32,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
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
}
