use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BotPreferences {
    #[serde(default = "default_true")]
    pub blocked: bool,
    #[serde(default = "default_true")]
    pub failed: bool,
    #[serde(default)]
    pub completed: bool,
    #[serde(default)]
    pub milestones: bool,
    #[serde(default = "default_true")]
    pub test_reports: bool,
    #[serde(default = "default_true")]
    pub approvals: bool,
}

fn default_true() -> bool {
    true
}

impl Default for BotPreferences {
    fn default() -> Self {
        Self {
            blocked: true,
            failed: true,
            completed: false,
            milestones: false,
            test_reports: true,
            approvals: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotCommand {
    BindChallenge(String),
    Help,
    MyTasks,
    Progress(String),
    DisallowedArbitrary,
}

/// 严格结构化解析个人飞书私聊指令（10 专册 §3）：
/// 自然语言绝不直接转换为任意 Shell、SQL、MCP 或生产变更命令。
pub fn parse_bot_command(raw_text: &str) -> BotCommand {
    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        return BotCommand::Help;
    }

    // 1. 限时一次性绑定口令（仅认明文 WBBIND-... 形态）
    if trimmed.starts_with("WBBIND-")
        && trimmed.len() >= 12
        && !trimmed.contains(char::is_whitespace)
    {
        return BotCommand::BindChallenge(trimmed.to_string());
    }

    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "帮助" | "help" | "/help" | "?") {
        return BotCommand::Help;
    }
    if matches!(lower.as_str(), "我的任务" | "my tasks" | "/tasks" | "tasks") {
        return BotCommand::MyTasks;
    }

    if let Some(rest) = trimmed
        .strip_prefix("进度")
        .or_else(|| trimmed.strip_prefix("progress"))
        .or_else(|| trimmed.strip_prefix("PROGRESS"))
        .or_else(|| trimmed.strip_prefix("/progress"))
    {
        let target = rest.trim();
        if !target.is_empty()
            && target
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return BotCommand::Progress(target.to_string());
        }
    }

    BotCommand::DisallowedArbitrary
}

pub fn format_bot_etag(binding_id: &str, config_version: i64) -> String {
    format!("W/\"{binding_id}:{config_version}\"")
}

pub fn parse_bot_etag(raw: &str) -> Option<(String, i64)> {
    let inner = raw
        .trim()
        .strip_prefix("W/")
        .unwrap_or(raw.trim())
        .trim_matches('"');
    let (id, ver) = inner.split_once(':')?;
    let parsed_ver = ver.parse::<i64>().ok()?;
    Some((id.to_string(), parsed_ver))
}

pub fn format_intervention_etag(intervention_id: &str, version: i64) -> String {
    format!("W/\"{intervention_id}:{version}\"")
}

pub fn parse_intervention_etag(raw: &str) -> Option<(String, i64)> {
    parse_bot_etag(raw)
}

/// 校验飞书事件/卡片回调签名或 Verification Token（10 专册 §2）。
/// 优先校验 X-Lark-Signature（若配置了 encrypt_key）；否则校验 payload 内 header.token / token。
pub fn verify_feishu_callback_authenticity(
    expected_verification_token: Option<&str>,
    expected_encrypt_key: Option<&str>,
    header_timestamp: Option<&str>,
    header_nonce: Option<&str>,
    header_signature: Option<&str>,
    payload_token: Option<&str>,
    raw_body: &str,
) -> bool {
    if let Some(enc_key) = expected_encrypt_key.filter(|k| !k.is_empty()) {
        if let (Some(ts), Some(nonce), Some(sig)) =
            (header_timestamp, header_nonce, header_signature)
        {
            let mut hasher = Sha256::new();
            hasher.update(ts.as_bytes());
            hasher.update(nonce.as_bytes());
            hasher.update(enc_key.as_bytes());
            hasher.update(raw_body.as_bytes());
            let expected = hex::encode(hasher.finalize());
            if constant_time_eq(expected.as_bytes(), sig.trim().as_bytes()) {
                return true;
            }
            return false;
        }
    }

    if let Some(expected_tok) = expected_verification_token.filter(|t| !t.is_empty()) {
        return payload_token
            .map(|got| constant_time_eq(expected_tok.as_bytes(), got.trim().as_bytes()))
            .unwrap_or(false);
    }

    false
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_allowed_commands_and_rejects_arbitrary_execution() {
        assert_eq!(parse_bot_command("我的任务"), BotCommand::MyTasks);
        assert_eq!(parse_bot_command("帮助"), BotCommand::Help);
        assert_eq!(
            parse_bot_command("进度 trun_fixture_a_private"),
            BotCommand::Progress("trun_fixture_a_private".to_string())
        );
        assert_eq!(
            parse_bot_command("WBBIND-ABCDEF123456"),
            BotCommand::BindChallenge("WBBIND-ABCDEF123456".to_string())
        );
        assert_eq!(
            parse_bot_command("帮我执行 SELECT * FROM users; rm -rf /"),
            BotCommand::DisallowedArbitrary
        );
        assert_eq!(
            parse_bot_command("立即发布到生产环境"),
            BotCommand::DisallowedArbitrary
        );
    }

    #[test]
    fn verifies_feishu_signature_and_token() {
        let body = r#"{"header":{"token":"tok_ok"}}"#;
        assert!(verify_feishu_callback_authenticity(
            Some("tok_ok"),
            None,
            None,
            None,
            None,
            Some("tok_ok"),
            body
        ));
        assert!(!verify_feishu_callback_authenticity(
            Some("tok_ok"),
            None,
            None,
            None,
            None,
            Some("tok_bad"),
            body
        ));

        let mut h = Sha256::new();
        h.update(b"1700000000nonce123enc_key_secret");
        h.update(body.as_bytes());
        let sig = hex::encode(h.finalize());
        assert!(verify_feishu_callback_authenticity(
            None,
            Some("enc_key_secret"),
            Some("1700000000"),
            Some("nonce123"),
            Some(&sig),
            None,
            body
        ));
    }
}
