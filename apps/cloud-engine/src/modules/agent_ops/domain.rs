use std::collections::BTreeMap;

use adk_rust::{Content, Part};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::modules::memories::domain::redact_memory_secrets;

/// MCP 工具安全策略枚举（绑定到每个具体工具，绝不把第三方工具描述当成授权依据）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolSafetyPolicy {
    ReadOnly,
    MutatingSingle,
    CriticalFourEyes,
    Blocked,
}

impl ToolSafetyPolicy {
    pub fn parse(raw: &str) -> Self {
        match raw.trim() {
            "read_only" => Self::ReadOnly,
            "mutating_single" => Self::MutatingSingle,
            "critical_four_eyes" => Self::CriticalFourEyes,
            "blocked" => Self::Blocked,
            // 未知策略默认收敛为需单人审批，严禁默认自动放行
            _ => Self::MutatingSingle,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::MutatingSingle => "mutating_single",
            Self::CriticalFourEyes => "critical_four_eyes",
            Self::Blocked => "blocked",
        }
    }

    pub const fn required_approvals(self) -> i32 {
        match self {
            Self::ReadOnly | Self::Blocked => 0,
            Self::MutatingSingle => 1,
            Self::CriticalFourEyes => 2,
        }
    }
}

/// 解析具体 MCP 工具的安全策略：
/// 1) 精确匹配工具名；
/// 2) 其次匹配通配符 `*`；
/// 3) 未显式配置的新工具默认采用 `mutating_single`（安全默认拦截，等待人工确认）。
pub fn resolve_tool_policy(
    tool_policies: &BTreeMap<String, String>,
    tool_name: &str,
) -> ToolSafetyPolicy {
    if let Some(exact) = tool_policies.get(tool_name) {
        return ToolSafetyPolicy::parse(exact);
    }
    if let Some(wildcard) = tool_policies.get("*") {
        return ToolSafetyPolicy::parse(wildcard);
    }
    ToolSafetyPolicy::MutatingSingle
}

/// 将任意 JSON 递归规范化（对象键按字典序排序），用于计算稳定的参数指纹与防篡改审批哈希。
pub fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted: Vec<(&String, &Value)> = map.iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(b.0));
            let mut out = serde_json::Map::new();
            for (k, v) in sorted {
                out.insert(k.clone(), canonicalize_json(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

/// 计算单次 MCP 动作的稳定 SHA-256 指纹（绑定 server_id + tool_name + 规范化参数）。
pub fn compute_action_fingerprint(
    mcp_server_id: &str,
    tool_name: &str,
    arguments: &Value,
) -> String {
    let canonical = canonicalize_json(arguments);
    let payload = json!({
        "mcp_server_id": mcp_server_id,
        "tool_name": tool_name,
        "arguments": canonical,
    });
    let mut hasher = Sha256::new();
    hasher.update(payload.to_string().as_bytes());
    hex::encode(hasher.finalize())
}

/// 死循环指纹熔断判定：
/// - 连续 2 次完全相同的动作指纹立即熔断；
/// - 或单次运行内同一动作指纹累计出现 >= 3 次立即熔断。
pub fn should_trigger_loop_breaker(history_fingerprints: &[String], next_fp: &str) -> bool {
    if history_fingerprints.last().map(String::as_str) == Some(next_fp) {
        return true;
    }
    let total_same = history_fingerprints
        .iter()
        .filter(|fp| fp.as_str() == next_fp)
        .count();
    total_same >= 2
}

/// 单条审批签署记录（严格绑定审批人身份与决定时间）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApprovalSignature {
    pub user_id: String,
    pub email: String,
    pub display_name: String,
    pub decision: String,
    pub note: String,
    pub decided_at: DateTime<Utc>,
}

/// 四眼审批域校验：同一用户不可对同一项高危动作重复签批。
pub fn validate_new_approval_signature(
    existing: &[ApprovalSignature],
    actor_user_id: &str,
    required_approvals: i32,
) -> Result<bool, String> {
    if existing
        .iter()
        .any(|s| s.user_id == actor_user_id && s.decision == "approve")
    {
        return Err(
            "双人四眼审批要求由两名不同的授权成员分别确认，同一成员不可重复批准".to_string(),
        );
    }
    let approved_count = existing
        .iter()
        .filter(|s| s.decision == "approve")
        .count() as i32
        + 1;
    Ok(approved_count >= required_approvals)
}

/// 阶梯上下文压缩（保留 system 前缀以维持模型 KV Cache 命中率，仅压缩中段冗长工具输出）。
#[derive(Debug, Clone, Serialize)]
pub struct CompressionStats {
    pub compressed: bool,
    pub before_tokens_est: usize,
    pub after_tokens_est: usize,
    pub saved_tokens_est: usize,
    pub compressed_messages: usize,
}

pub fn estimate_messages_tokens(messages: &[Value]) -> usize {
    let chars: usize = messages
        .iter()
        .map(|m| m.to_string().chars().count())
        .sum();
    (chars / 3).max(1)
}

/// 当消息历史估算 Token 超过 `threshold_tokens` 时，压缩除首条 system、首条 user 以及最近 4 条消息外的 tool 载荷。
pub fn apply_tiered_context_compression(
    messages: &mut [Value],
    threshold_tokens: usize,
) -> CompressionStats {
    let before = estimate_messages_tokens(messages);
    if before <= threshold_tokens || messages.len() <= 6 {
        return CompressionStats {
            compressed: false,
            before_tokens_est: before,
            after_tokens_est: before,
            saved_tokens_est: 0,
            compressed_messages: 0,
        };
    }

    let keep_tail = 4usize;
    let end_idx = messages.len().saturating_sub(keep_tail);
    let mut compressed_count = 0usize;

    for msg in messages.iter_mut().take(end_idx).skip(2) {
        if msg.get("role").and_then(Value::as_str) == Some("tool") {
            if let Some(content) = msg.get("content").and_then(Value::as_str) {
                if content.chars().count() > 280 {
                    let head: String = content.chars().take(220).collect();
                    let summary = format!(
                        "{head}...\n[阶梯上下文压缩：原工具输出 {} 字符已摘要，以保持前置 KV Cache 前缀稳定]",
                        content.chars().count()
                    );
                    msg["content"] = Value::String(summary);
                    compressed_count += 1;
                }
            }
        }
    }

    let after = estimate_messages_tokens(messages);
    CompressionStats {
        compressed: compressed_count > 0 && after < before,
        before_tokens_est: before,
        after_tokens_est: after,
        saved_tokens_est: before.saturating_sub(after),
        compressed_messages: compressed_count,
    }
}

/// 估算 `adk-rust` 历史 `Vec<Content>` 的 Token 规模，供 `LlmAgentBuilder::history_processor` 使用。
pub fn estimate_adk_contents_tokens(contents: &[Content]) -> usize {
    let chars: usize = contents
        .iter()
        .map(|c| serde_json::to_string(c).map(|s| s.chars().count()).unwrap_or(0))
        .sum();
    (chars / 3).max(1)
}

/// 面向 `adk-rust` `LlmAgentBuilder::history_processor` 的阶梯上下文压缩：
/// 保留前导 `system` 指令与首条用户请求（稳定 KV Cache 前缀）以及尾部最近 4 条交互，
/// 仅对中段冗长的 `Part::FunctionResponse` 输出进行摘要压缩，不破坏 ToolCall/ToolResponse 配对。
pub fn apply_adk_tiered_context_compression(
    contents: &mut [Content],
    threshold_tokens: usize,
) -> CompressionStats {
    let before = estimate_adk_contents_tokens(contents);
    if before <= threshold_tokens || contents.len() <= 6 {
        return CompressionStats {
            compressed: false,
            before_tokens_est: before,
            after_tokens_est: before,
            saved_tokens_est: 0,
            compressed_messages: 0,
        };
    }

    // 跳过前置 system 与首条 user
    let mut start_idx = 0usize;
    while start_idx < contents.len() && contents[start_idx].role == "system" {
        start_idx += 1;
    }
    if start_idx < contents.len() && contents[start_idx].role == "user" {
        start_idx += 1;
    }
    let keep_tail = 4usize;
    let end_idx = contents.len().saturating_sub(keep_tail);
    if start_idx >= end_idx {
        return CompressionStats {
            compressed: false,
            before_tokens_est: before,
            after_tokens_est: before,
            saved_tokens_est: 0,
            compressed_messages: 0,
        };
    }

    let mut compressed_count = 0usize;
    for content in contents.iter_mut().take(end_idx).skip(start_idx) {
        for part in &mut content.parts {
            if let Part::FunctionResponse {
                function_response, ..
            } = part
            {
                let serialized = function_response.response.to_string();
                let char_len = serialized.chars().count();
                if char_len > 300 {
                    let head: String = serialized.chars().take(220).collect();
                    function_response.response = json!({
                        "compressed": true,
                        "original_chars": char_len,
                        "summary": format!(
                            "{head}...\n[ADK 阶梯上下文压缩：原工具输出 {} 字符已摘要，保持 KV Cache 前缀稳定]",
                            char_len
                        )
                    });
                    compressed_count += 1;
                }
            }
        }
    }

    let after = estimate_adk_contents_tokens(contents);
    CompressionStats {
        compressed: compressed_count > 0 && after < before,
        before_tokens_est: before,
        after_tokens_est: after,
        saved_tokens_est: before.saturating_sub(after),
        compressed_messages: compressed_count,
    }
}

/// 脱敏并截断工具结果文本，确保外部 MCP 返回内容不会泄露敏感密钥，也不会撑爆 Trace 载荷。
pub fn sanitize_tool_output_text(raw: &str, max_chars: usize) -> (String, bool) {
    let (redacted, had_secrets) = redact_memory_secrets(raw);
    let total = redacted.chars().count();
    if total > max_chars {
        let head: String = redacted.chars().take(max_chars).collect();
        (
            format!("{head}\n...[已截断，原始长度 {total} 字符]"),
            had_secrets,
        )
    } else {
        (redacted, had_secrets)
    }
}

/// 生成合法的 OpenAI Function Calling 工具名（仅含 `[a-zA-Z0-9_-]`，最大 64 字符）。
pub fn build_llm_tool_alias(server_idx: usize, tool_name: &str) -> String {
    let sanitized: String = tool_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    format!("mcp{server_idx}__{sanitized}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_policies_with_safe_default() {
        let mut map = BTreeMap::new();
        map.insert("query_logs".to_string(), "read_only".to_string());
        map.insert("restart_pod".to_string(), "critical_four_eyes".to_string());
        map.insert("drop_db".to_string(), "blocked".to_string());

        assert_eq!(resolve_tool_policy(&map, "query_logs"), ToolSafetyPolicy::ReadOnly);
        assert_eq!(
            resolve_tool_policy(&map, "restart_pod"),
            ToolSafetyPolicy::CriticalFourEyes
        );
        assert_eq!(resolve_tool_policy(&map, "drop_db"), ToolSafetyPolicy::Blocked);
        // 未显式授权的工具默认需单人审批，避免静默放行
        assert_eq!(
            resolve_tool_policy(&map, "unknown_tool"),
            ToolSafetyPolicy::MutatingSingle
        );
    }

    #[test]
    fn fingerprint_is_order_independent_and_loop_breaker_triggers() {
        let fp1 = compute_action_fingerprint("mcp_1", "get_order", &json!({"b": 2, "a": 1}));
        let fp2 = compute_action_fingerprint("mcp_1", "get_order", &json!({"a": 1, "b": 2}));
        assert_eq!(fp1, fp2);

        let mut hist = vec![fp1.clone()];
        assert!(should_trigger_loop_breaker(&hist, &fp2));

        let other = compute_action_fingerprint("mcp_1", "get_user", &json!({"id": 7}));
        assert!(!should_trigger_loop_breaker(&hist, &other));
        hist.push(other.clone());
        hist.push(fp1.clone());
        hist.push(other);
        // 累计已达 2 次，第 3 次触发熔断
        assert!(should_trigger_loop_breaker(&hist, &fp2));
    }

    #[test]
    fn four_eyes_rejects_duplicate_approver_and_passes_on_second_distinct_user() {
        let sig1 = ApprovalSignature {
            user_id: "usr_a".to_string(),
            email: "a@corp.local".to_string(),
            display_name: "Alice".to_string(),
            decision: "approve".to_string(),
            note: "ok".to_string(),
            decided_at: Utc::now(),
        };
        assert!(!validate_new_approval_signature(&[], "usr_a", 2).unwrap());
        assert!(
            validate_new_approval_signature(std::slice::from_ref(&sig1), "usr_a", 2).is_err()
        );
        assert!(validate_new_approval_signature(&[sig1], "usr_b", 2).unwrap());
    }

    #[test]
    fn tiered_compression_preserves_prefix_and_shrinks_old_tool_outputs() {
        let big_log = "ERR ".repeat(260);
        let mut msgs = vec![
            json!({"role": "system", "content": "sys"}),
            json!({"role": "user", "content": "check logs"}),
            json!({"role": "assistant", "content": "calling tool"}),
            json!({"role": "tool", "tool_call_id": "1", "content": big_log}),
            json!({"role": "assistant", "content": "step 2"}),
            json!({"role": "tool", "tool_call_id": "2", "content": "short"}),
            json!({"role": "assistant", "content": "step 3"}),
            json!({"role": "user", "content": "continue"}),
        ];
        let stats = apply_tiered_context_compression(&mut msgs, 100);
        assert!(stats.compressed);
        assert_eq!(stats.compressed_messages, 1);
        assert!(stats.after_tokens_est < stats.before_tokens_est);
        assert_eq!(msgs[0]["content"], "sys");
    }

    #[test]
    fn adk_tiered_compression_preserves_system_and_shrinks_function_responses() {
        use adk_rust::FunctionResponseData;

        let big_log = "TIMEOUT_ERR ".repeat(140);
        let mut contents = vec![
            Content::new("system").with_text("immutable system prompt"),
            Content::new("user").with_text("inspect service errors"),
            Content {
                role: "model".to_string(),
                parts: vec![Part::FunctionCall {
                    name: "mcp0__query_logs".to_string(),
                    args: json!({"limit": 50}),
                    id: Some("call_1".to_string()),
                    thought_signature: None,
                }],
            },
            Content {
                role: "function".to_string(),
                parts: vec![Part::FunctionResponse {
                    function_response: FunctionResponseData::new(
                        "mcp0__query_logs",
                        json!({ "result": big_log }),
                    ),
                    id: Some("call_1".to_string()),
                    annotations: None,
                }],
            },
            Content::new("model").with_text("step 2"),
            Content::new("user").with_text("step 3"),
            Content::new("model").with_text("step 4"),
            Content::new("user").with_text("step 5"),
        ];

        let stats = apply_adk_tiered_context_compression(&mut contents, 100);
        assert!(stats.compressed);
        assert_eq!(stats.compressed_messages, 1);
        assert!(stats.after_tokens_est < stats.before_tokens_est);
        assert_eq!(contents[0].parts[0].text(), Some("immutable system prompt"));
        if let Part::FunctionResponse {
            function_response, ..
        } = &contents[3].parts[0]
        {
            assert_eq!(function_response.response["compressed"], json!(true));
        } else {
            panic!("expected FunctionResponse preserved");
        }
    }
}
