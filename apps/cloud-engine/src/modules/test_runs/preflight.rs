use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SUPPORTED_ASSERTION_PREFIXES: &[&str] =
    &["title_equals:", "visible_text:", "url_contains:"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreflightIssue {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CasePreflightResult {
    pub executable: bool,
    pub normalized_assertion: Option<String>,
    pub errors: Vec<PreflightIssue>,
    pub warnings: Vec<PreflightIssue>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FailureCategory {
    ProductDefect,
    ScriptIssue,
    EnvironmentFailure,
    Unknown,
}

impl FailureCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProductDefect => "product_defect",
            Self::ScriptIssue => "script_issue",
            Self::EnvironmentFailure => "environment_failure",
            Self::Unknown => "unknown",
        }
    }
}

fn steps_slice(steps_spec: &Value) -> Option<&[Value]> {
    match steps_spec {
        Value::Array(items) => Some(items.as_slice()),
        Value::Object(map) => match map.get("steps") {
            Some(Value::Array(items)) => Some(items.as_slice()),
            _ => None,
        },
        _ => None,
    }
}

/// 提取冻结步骤中第一个非空断言（与确定性 Playwright 执行器一致）。
pub fn extract_assertion(steps_spec: &Value) -> Option<String> {
    let steps = steps_slice(steps_spec)?;
    for step in steps {
        if let Some(assertion) = step.get("assertion").and_then(|v| v.as_str()) {
            let trimmed = assertion.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub fn validate_assertion(assertion: &str) -> Result<(), String> {
    let trimmed = assertion.trim();
    if trimmed == "status_ok" {
        return Ok(());
    }
    for prefix in SUPPORTED_ASSERTION_PREFIXES {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            if rest.trim().is_empty() {
                return Err(format!("assertion '{prefix}' requires a non-empty value"));
            }
            return Ok(());
        }
    }
    Err(format!("unsupported deterministic assertion '{trimmed}'"))
}

/// 执行前用例可执行性校验：Web 平台按确定性执行器支持的断言前缀校验；
/// 其他平台仅做结构校验并给出未验证提示。
pub fn validate_case_steps(platform: &str, steps_spec: &Value) -> CasePreflightResult {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    let Some(steps) = steps_slice(steps_spec) else {
        errors.push(PreflightIssue {
            code: "STEPS_INVALID".to_string(),
            message: "steps_spec must be a non-empty JSON array or object with steps".to_string(),
        });
        return CasePreflightResult {
            executable: false,
            normalized_assertion: None,
            errors,
            warnings,
        };
    };
    if steps.is_empty() {
        errors.push(PreflightIssue {
            code: "STEPS_EMPTY".to_string(),
            message: "steps_spec must contain at least one step".to_string(),
        });
        return CasePreflightResult {
            executable: false,
            normalized_assertion: None,
            errors,
            warnings,
        };
    }

    let mut assertions: Vec<(usize, String)> = Vec::new();
    for (idx, step) in steps.iter().enumerate() {
        if let Some(assertion) = step.get("assertion").and_then(|v| v.as_str()) {
            let trimmed = assertion.trim();
            if !trimmed.is_empty() {
                assertions.push((idx, trimmed.to_string()));
            }
        }
    }
    let normalized_assertion = assertions.first().map(|(_, assertion)| assertion.clone());

    if assertions.is_empty() {
        errors.push(PreflightIssue {
            code: "ASSERTION_MISSING".to_string(),
            message: "steps_spec must include at least one assertion".to_string(),
        });
    }

    if platform.eq_ignore_ascii_case("web") {
        for (idx, assertion) in &assertions {
            if let Err(message) = validate_assertion(assertion) {
                errors.push(PreflightIssue {
                    code: "ASSERTION_UNSUPPORTED".to_string(),
                    message: format!("step {}: {message}", idx + 1),
                });
            }
        }
    } else if !assertions.is_empty() {
        warnings.push(PreflightIssue {
            code: "PLATFORM_EXECUTOR_UNVERIFIED".to_string(),
            message: format!(
                "platform '{platform}' assertions are not verified by the local web executor"
            ),
        });
    }

    CasePreflightResult {
        executable: errors.is_empty(),
        normalized_assertion,
        errors,
        warnings,
    }
}

/// 失败归因：仅 `script_issue` 会自动生成用例修改提案；产品缺陷与环境故障不自动改用例。
pub fn classify_verdict_reason(verdict_reason: &str) -> FailureCategory {
    let reason = verdict_reason.trim().to_ascii_lowercase();
    if reason.is_empty() {
        return FailureCategory::Unknown;
    }
    if reason.contains("unsupported deterministic assertion")
        || reason.contains("unknown assertion")
        || reason.contains("case_preflight_failed")
        || reason.contains("missing assertion")
        || reason.contains("invalid steps")
    {
        return FailureCategory::ScriptIssue;
    }
    if reason.contains("target url rejected")
        || reason.contains("playwright execution error")
        || reason.contains("timeout")
    {
        return FailureCategory::EnvironmentFailure;
    }
    if reason.contains("mismatch")
        || reason.contains("did not contain")
        || reason.contains("status check failed")
        || reason.contains("url mismatch")
        || reason.contains("title")
    {
        return FailureCategory::ProductDefect;
    }
    FailureCategory::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preflight_accepts_supported_web_assertions() {
        for assertion in [
            "title_equals:Workbench Pilot",
            "visible_text:healthy",
            "url_contains:/dashboard",
            "status_ok",
        ] {
            let result = validate_case_steps("web", &json!([{"step": 1, "assertion": assertion}]));
            assert!(
                result.executable,
                "assertion {assertion} should be executable"
            );
            assert_eq!(result.normalized_assertion.as_deref(), Some(assertion));
        }
    }

    #[test]
    fn preflight_rejects_unsupported_and_missing_assertions() {
        let unsupported = validate_case_steps(
            "web",
            &json!([{"step": 1, "assertion": "selector_exists:#x"}]),
        );
        assert!(!unsupported.executable);
        assert_eq!(unsupported.errors[0].code, "ASSERTION_UNSUPPORTED");

        let missing = validate_case_steps("web", &json!([{"step": 1, "action": "click"}]));
        assert!(!missing.executable);
        assert_eq!(missing.errors[0].code, "ASSERTION_MISSING");

        let invalid = validate_case_steps("web", &json!("not-steps"));
        assert!(!invalid.executable);
        assert_eq!(invalid.errors[0].code, "STEPS_INVALID");
    }

    #[test]
    fn failure_classification_separates_script_defect_and_environment() {
        assert_eq!(
            classify_verdict_reason("unsupported deterministic assertion 'foo'"),
            FailureCategory::ScriptIssue
        );
        assert_eq!(
            classify_verdict_reason("case_preflight_failed: ASSERTION_MISSING"),
            FailureCategory::ScriptIssue
        );
        assert_eq!(
            classify_verdict_reason("visible text did not contain 'healthy'"),
            FailureCategory::ProductDefect
        );
        assert_eq!(
            classify_verdict_reason("title mismatch: expected 'a', got 'b'"),
            FailureCategory::ProductDefect
        );
        assert_eq!(
            classify_verdict_reason("target url rejected by domain allowlist"),
            FailureCategory::EnvironmentFailure
        );
    }
}
