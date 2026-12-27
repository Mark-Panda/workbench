use adk_rust::eval::criteria::{ResponseMatchConfig, SimilarityAlgorithm, ToolTrajectoryConfig};
use adk_rust::eval::schema::ToolUse;
use adk_rust::eval::scoring::{ResponseScorer, ToolTrajectoryScorer};
use serde::{Deserialize, Serialize};

use crate::error::AppError;
use crate::modules::memories::domain::redact_memory_secrets;

#[derive(Debug, Deserialize, Serialize)]
pub struct EvaluateTraceRequest {
    pub expected_response: String,
    /// Omit to evaluate only the response; `[]` explicitly expects no MCP calls.
    pub expected_tools: Option<Vec<String>>,
    pub threshold: f64,
}

impl EvaluateTraceRequest {
    pub fn validated(mut self) -> Result<Self, AppError> {
        self.expected_response = self.expected_response.trim().to_string();
        if self.expected_response.is_empty()
            || self.expected_response.len() > 8192
            || !(0.0..=1.0).contains(&self.threshold)
        {
            return Err(AppError::BadRequest("期望回答或评分阈值无效".to_string()));
        }
        if redact_memory_secrets(&self.expected_response).1 {
            return Err(AppError::BadRequest("请从期望回答中移除凭据".to_string()));
        }
        if let Some(tools) = &mut self.expected_tools {
            if tools.len() > 35
                || tools.iter().any(|name| {
                    name.trim().is_empty() || name.len() > 200 || redact_memory_secrets(name).1
                })
            {
                return Err(AppError::BadRequest("期望工具序列无效".to_string()));
            }
            for name in tools {
                *name = name.trim().to_string();
            }
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceEvaluationScore {
    pub response_score: f64,
    pub tool_trajectory_score: Option<f64>,
    pub threshold: f64,
    pub passed: bool,
}

pub fn score_trace(
    request: &EvaluateTraceRequest,
    response: &str,
    actual_tools: &[String],
) -> TraceEvaluationScore {
    let response_score = ResponseScorer::with_config(ResponseMatchConfig {
        algorithm: SimilarityAlgorithm::Jaccard,
        ..ResponseMatchConfig::default()
    })
    .score(&request.expected_response, response);
    let tool_trajectory_score = request.expected_tools.as_ref().map(|expected| {
        let to_trajectory = |names: &[String]| -> Vec<ToolUse> {
            names.iter().map(|name| ToolUse::new(name)).collect()
        };
        ToolTrajectoryScorer::with_config(ToolTrajectoryConfig {
            strict_order: true,
            strict_args: false,
        })
        .score(&to_trajectory(expected), &to_trajectory(actual_tools))
    });
    TraceEvaluationScore {
        response_score,
        tool_trajectory_score,
        threshold: request.threshold,
        passed: response_score >= request.threshold
            && tool_trajectory_score.is_none_or(|score| score == 1.0),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceEvaluationResult {
    pub id: String,
    pub source_run_id: String,
    pub score: TraceEvaluationScore,
    pub source_duration_ms: i64,
    pub source_total_tokens: i64,
    pub source_model: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluated_trace_checks_tool_order_and_additional_calls() {
        let req = EvaluateTraceRequest {
            expected_response: "测试全部通过".to_string(),
            expected_tools: Some(vec!["first".to_string(), "second".to_string()]),
            threshold: 0.8,
        };
        let tools = |names: &[&str]| names.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(score_trace(&req, "测试全部通过", &tools(&["first", "second"])).passed);
        assert!(!score_trace(&req, "测试全部通过", &tools(&["second", "first"])).passed);
        assert!(!score_trace(&req, "测试全部通过", &tools(&["first", "second", "extra"])).passed);
        assert!(!score_trace(&req, "无法完成", &tools(&["first", "second"])).passed);
    }
}
