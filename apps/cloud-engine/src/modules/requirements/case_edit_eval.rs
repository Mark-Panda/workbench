use serde::Serialize;
use serde_json::{json, Value};

use crate::error::AppError;
use crate::modules::requirements::case_edit_agent::{
    CaseEditAgent, CaseEditAgentRequest, CaseEditContextCase,
};

/// 用例修改 Agent 的固定黄金用例集：用于比较模型/提示/连接器版本在相同事实输入下的表现。
#[derive(Debug, Clone, Serialize)]
pub struct CaseEditGoldenCase {
    pub id: &'static str,
    pub instruction: &'static str,
    pub expected_action: &'static str,
    pub expected_assertion: Option<&'static str>,
    pub expected_title: Option<&'static str>,
}

pub fn golden_cases() -> Vec<CaseEditGoldenCase> {
    vec![
        CaseEditGoldenCase {
            id: "rename_and_assertion",
            instruction: "新标题：登录页标题校验；断言：title_equals:Workbench Pilot",
            expected_action: "update",
            expected_assertion: Some("title_equals:Workbench Pilot"),
            expected_title: Some("登录页标题校验"),
        },
        CaseEditGoldenCase {
            id: "create_case",
            instruction: "新增用例：健康检查文案校验；断言：visible_text:healthy",
            expected_action: "create",
            expected_assertion: Some("visible_text:healthy"),
            expected_title: Some("健康检查文案校验"),
        },
        CaseEditGoldenCase {
            id: "archive_case",
            instruction: "归档：tc_golden_1",
            expected_action: "archive",
            expected_assertion: None,
            expected_title: None,
        },
    ]
}

#[derive(Debug, Clone, Serialize)]
pub struct CaseEditEvalCaseResult {
    pub id: String,
    pub passed: bool,
    pub expected_action: String,
    pub actual_action: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaseEditEvalSummary {
    pub connector: String,
    pub model_info: Value,
    pub total: usize,
    pub passed: usize,
    pub pass_rate: f64,
    pub cases: Vec<CaseEditEvalCaseResult>,
}

fn golden_context_case() -> CaseEditContextCase {
    CaseEditContextCase {
        case_id: "tc_golden_1".to_string(),
        revision: 1,
        title: "草稿用例".to_string(),
        acceptance_id: Some("AC-GOLDEN".to_string()),
        module_path: Some("黄金用例集".to_string()),
        platform: "web".to_string(),
        preconditions: None,
        steps_spec: json!([{ "step": 1, "action": "assert", "assertion": "visible_text:old" }]),
        review_status: "draft".to_string(),
    }
}

/// 用固定黄金集评估当前配置的用例修改 Agent；仅生成提案，不写任何业务数据。
pub async fn evaluate_case_edit_agent(
    agent: &dyn CaseEditAgent,
    system_prompt: Option<&str>,
    temperature: Option<f32>,
) -> Result<CaseEditEvalSummary, AppError> {
    let cases = golden_cases();
    let mut results = Vec::with_capacity(cases.len());
    let mut model_info = json!({});
    let mut passed = 0usize;
    for case in &cases {
        let request = CaseEditAgentRequest {
            instruction: case.instruction.to_string(),
            prd_id: "prd_golden".to_string(),
            prd_title: "黄金用例集需求".to_string(),
            acceptance_ids: vec!["AC-GOLDEN".to_string()],
            scope_cases: vec![golden_context_case()],
            conversation: Vec::new(),
            agent_system_prompt: system_prompt.map(str::to_string),
            temperature,
        };
        match agent.propose(request).await {
            Ok(output) => {
                model_info = output.model_info.clone();
                let item = output
                    .items
                    .iter()
                    .find(|item| item.action == case.expected_action);
                let (ok, detail) = match item {
                    Some(item) => {
                        let action_ok = true;
                        let assertion_ok = case.expected_assertion.is_none_or(|expected| {
                            item.steps_spec
                                .as_ref()
                                .and_then(|s| s.get(0))
                                .and_then(|s| s.get("assertion"))
                                .and_then(|a| a.as_str())
                                == Some(expected)
                        });
                        let title_ok = case.expected_title.is_none_or(|expected| {
                            item.title.as_deref().map(str::trim) == Some(expected)
                        });
                        let ok = action_ok && assertion_ok && title_ok;
                        let detail = if ok {
                            "matched expected action, assertion and title".to_string()
                        } else {
                            format!(
                                "action_ok={action_ok}, assertion_ok={assertion_ok}, title_ok={title_ok}"
                            )
                        };
                        (ok, detail)
                    }
                    None => (
                        false,
                        format!(
                            "no item with expected action '{}'; got actions {:?}",
                            case.expected_action,
                            output
                                .items
                                .iter()
                                .map(|item| item.action.as_str())
                                .collect::<Vec<_>>()
                        ),
                    ),
                };
                if ok {
                    passed += 1;
                }
                results.push(CaseEditEvalCaseResult {
                    id: case.id.to_string(),
                    passed: ok,
                    expected_action: case.expected_action.to_string(),
                    actual_action: output.items.first().map(|item| item.action.clone()),
                    detail,
                });
            }
            Err(err) => {
                let detail = match err {
                    crate::modules::requirements::connectors::ConnectorError::Unavailable(msg)
                    | crate::modules::requirements::connectors::ConnectorError::TimeoutOutcomeUnknown(msg) => {
                        msg
                    }
                };
                results.push(CaseEditEvalCaseResult {
                    id: case.id.to_string(),
                    passed: false,
                    expected_action: case.expected_action.to_string(),
                    actual_action: None,
                    detail: format!("agent error: {detail}"),
                });
            }
        }
    }
    let total = cases.len();
    Ok(CaseEditEvalSummary {
        connector: model_info
            .get("connector")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string(),
        model_info,
        total,
        passed,
        pass_rate: if total == 0 {
            0.0
        } else {
            passed as f64 / total as f64
        },
        cases: results,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::requirements::case_edit_agent::StubCaseEditAgent;

    #[tokio::test]
    async fn stub_agent_passes_golden_set() {
        let summary = evaluate_case_edit_agent(&StubCaseEditAgent, None, None)
            .await
            .unwrap();
        assert_eq!(summary.total, 3);
        assert_eq!(summary.passed, 3, "cases: {:?}", summary.cases);
        assert_eq!(summary.pass_rate, 1.0);
    }
}
