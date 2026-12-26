use serde::{Deserialize, Serialize};

pub const VALID_CAPABILITIES: &[&str] = &["chat", "vision", "realtime", "code", "embedding"];
pub const VALID_PROFILES: &[&str] = &["chat", "vision", "realtime", "code", "summary", "embedding"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RouteEntry {
    pub profile: String,
    pub primary_model_id: Option<String>,
    pub fallback_model_id: Option<String>,
}

/// 09 专册 §3：按工作负载解析所需模型能力（summary 复用 chat 能力）。
pub fn required_capability_for_profile(profile: &str) -> Option<&'static str> {
    match profile {
        "chat" | "summary" => Some("chat"),
        "vision" => Some("vision"),
        "realtime" => Some("realtime"),
        "code" => Some("code"),
        "embedding" => Some("embedding"),
        _ => None,
    }
}

pub fn is_valid_capability(cap: &str) -> bool {
    VALID_CAPABILITIES.contains(&cap)
}

pub fn validate_provider_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("base_url is required".to_string());
    }
    if trimmed.starts_with("https://")
        || trimmed.starts_with("http://127.0.0.1")
        || trimmed.starts_with("http://localhost")
    {
        Ok(trimmed.to_string())
    } else {
        Err("base_url must use https:// (or localhost for local testing)".to_string())
    }
}

pub fn format_version_etag(prefix: &str, id: &str, version: i64) -> String {
    format!("W/\"{prefix}:{id}:{version}\"")
}

pub fn parse_version_etag(raw: &str, expected_prefix: &str, expected_id: &str) -> Option<i64> {
    let inner = raw
        .trim()
        .strip_prefix("W/")
        .unwrap_or(raw.trim())
        .trim_matches('"');
    let mut parts = inner.split(':');
    let prefix = parts.next()?;
    let id = parts.next()?;
    let ver = parts.next()?.parse::<i64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    if prefix == expected_prefix && id == expected_id {
        Some(ver)
    } else {
        None
    }
}

pub fn default_empty_routes() -> Vec<RouteEntry> {
    VALID_PROFILES
        .iter()
        .map(|p| RouteEntry {
            profile: (*p).to_string(),
            primary_model_id: None,
            fallback_model_id: None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_summary_profile_to_chat_capability() {
        assert_eq!(required_capability_for_profile("summary"), Some("chat"));
        assert_eq!(required_capability_for_profile("code"), Some("code"));
        assert_eq!(
            required_capability_for_profile("embedding"),
            Some("embedding")
        );
        assert_eq!(required_capability_for_profile("unknown"), None);
    }

    #[test]
    fn validates_etags_and_base_urls() {
        let etag = format_version_etag("routing", "ten_pilot", 3);
        assert_eq!(parse_version_etag(&etag, "routing", "ten_pilot"), Some(3));
        assert_eq!(parse_version_etag(&etag, "routing", "ten_other"), None);

        assert!(validate_provider_base_url("https://ai-gateway.example.com/").is_ok());
        assert!(validate_provider_base_url("http://evil.example.com").is_err());
    }
}
