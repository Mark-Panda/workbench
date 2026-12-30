use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use adk_rust::eval::criteria::{ResponseMatchConfig, SimilarityAlgorithm};
use adk_rust::eval::scoring::ResponseScorer;
use adk_rust::futures::{future::join_all, StreamExt};
use adk_rust::intra_compaction::{estimate_content_tokens, estimate_tokens};
use adk_rust::model::anthropic::{AnthropicClient, AnthropicConfig};
use adk_rust::model::deepseek::{DeepSeekClient, DeepSeekConfig};
use adk_rust::model::ollama::{OllamaConfig, OllamaModel};
use adk_rust::model::openai_compatible::{OpenAICompatible, OpenAICompatibleConfig};
use adk_rust::model::openrouter::{OpenRouterClient, OpenRouterConfig};
use adk_rust::model::GeminiModel;
use adk_rust::{
    BaseEventsSummarizer, Content, Event, GenerateContentConfig, IntraCompactionConfig, Llm,
    LlmEventSummarizer, LlmRequest, Part, Result as AdkResult,
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

const WORKBENCH_COMPACTION_PROMPT: &str = "\
以下是 AI Workbench 本地 Agent 与用户及工具之间的历史交互轨迹。请用简洁、准确的中文生成语义压缩摘要，必须完整保留：\n\
1. 用户的核心目标、关键约束与已确认的事实/指标数值；\n\
2. 已执行过的工具调用或真机/PC 操作步骤、回执结果与失败原因（避免后续重复执行相同步骤）；\n\
3. 尚未完成的子目标或待核验条件。\n\
严禁在摘要中虚构未出现过的数据，严禁输出任何敏感凭据或密钥。保持简短精炼。\n\n\
{conversation_history}";

const BENCHMARK_SUITE_VERSION: &str = "synthetic_text_v1";
const BENCHMARK_CASES: [(&str, &str, &str); 3] = [
    (
        "extract",
        "Return only the ticket code in this sentence: The synthetic ticket code is DEMO42.",
        "DEMO42",
    ),
    (
        "order",
        "Sort these numbers in ascending order: 7 3 2. Reply only with the numbers separated by single spaces.",
        "2 3 7",
    ),
    (
        "logic",
        "For this synthetic fixture, all boxes are empty and X is a box. Is X empty? Reply with only YES or NO.",
        "YES",
    ),
];

#[derive(Debug, Clone)]
pub struct CompactionMetrics {
    pub events_summarized: usize,
    pub before_tokens_est: usize,
    pub after_tokens_est: usize,
    pub saved_tokens_est: usize,
    pub duration_ms: i32,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub summary_preview: String,
}

pub type CompactionObserver =
    Arc<dyn Fn(CompactionMetrics) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkCaseResultDto {
    pub case_id: String,
    pub passed: bool,
    pub latency_ms: i64,
    pub total_tokens: Option<i64>,
    pub reason_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelBenchmarkResultDto {
    pub id: String,
    pub model_id: String,
    pub suite_version: String,
    pub passed_cases: i32,
    pub total_cases: i32,
    pub avg_latency_ms: i64,
    pub cases: Vec<BenchmarkCaseResultDto>,
    pub created_at: String,
}

/// 标准化 OpenAI 兼容网关基础地址（自动补全 `/v1`）。
pub fn normalize_openai_base_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/v1")
        || trimmed.ends_with("/v2")
        || trimmed.ends_with("/v3")
        || trimmed.ends_with("/v4")
    {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1")
    }
}

/// 统一构造官方 `adk-rust 3.1` LLM 客户端，供所有 Agent、Agent-Loop、连通探测与基准评测复用：
/// - `deepseek` -> `DeepSeekClient`
/// - `anthropic` -> `AnthropicClient`
/// - `gemini` / `google_gemini` -> `GeminiModel`
/// - `ollama` -> `OllamaModel`
/// - `openrouter` -> `OpenRouterClient`
/// - 其他 -> `OpenAICompatible`
pub fn build_adk_llm_for_provider(
    provider_kind: Option<&str>,
    base_url: &str,
    api_key: Option<&str>,
    upstream_model: &str,
) -> Result<Arc<dyn Llm>, String> {
    let provider = provider_kind.map(str::trim).unwrap_or_default();
    let endpoint = reqwest::Url::parse(base_url.trim()).ok();
    let kind = if provider.is_empty() {
        match endpoint.as_ref().and_then(reqwest::Url::host_str) {
            Some("api.anthropic.com") => "anthropic",
            Some("generativelanguage.googleapis.com") => "google_gemini",
            Some("openrouter.ai") => "openrouter",
            Some("api.deepseek.com") => "deepseek",
            _ if upstream_model.to_ascii_lowercase().contains("deepseek") => "deepseek",
            _ => "openai_compatible",
        }
    } else {
        provider
    };
    let key = api_key.unwrap_or_default().to_string();

    if kind == "anthropic" {
        let mut cfg = AnthropicConfig::new(key, upstream_model.to_string());
        let trimmed = base_url.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            cfg = cfg.with_base_url(trimmed.strip_suffix("/v1").unwrap_or(trimmed).to_string());
        }
        return AnthropicClient::new(cfg)
            .map(|c| Arc::new(c) as Arc<dyn Llm>)
            .map_err(|e| format!("初始化 adk-rust AnthropicClient 失败：{e}"));
    }

    if matches!(kind, "google_gemini" | "gemini" | "google") {
        let trimmed = base_url.trim().trim_end_matches('/');
        let res = if trimmed.is_empty() || trimmed == "https://generativelanguage.googleapis.com" {
            GeminiModel::new(key, upstream_model.to_string())
        } else {
            GeminiModel::new_with_base_url(key, upstream_model.to_string(), format!("{trimmed}/"))
        };
        return res
            .map(|c| Arc::new(c) as Arc<dyn Llm>)
            .map_err(|e| format!("初始化 adk-rust GeminiModel 失败：{e}"));
    }

    if kind == "ollama" {
        let host = base_url.trim().trim_end_matches('/');
        let cfg = if host.is_empty() {
            OllamaConfig::new(upstream_model.to_string())
        } else {
            OllamaConfig::with_host(host.to_string(), upstream_model.to_string())
        };
        return OllamaModel::new(cfg)
            .map(|c| Arc::new(c) as Arc<dyn Llm>)
            .map_err(|e| format!("初始化 adk-rust OllamaModel 失败：{e}"));
    }

    if kind == "openrouter" {
        let mut cfg = OpenRouterConfig::new(key, upstream_model.to_string());
        let trimmed = base_url.trim().trim_end_matches('/');
        if !trimmed.is_empty() && trimmed != "https://openrouter.ai" {
            cfg = cfg.with_base_url(trimmed.to_string());
        }
        return OpenRouterClient::new(cfg)
            .map(|c| Arc::new(c) as Arc<dyn Llm>)
            .map_err(|e| format!("初始化 adk-rust OpenRouterClient 失败：{e}"));
    }

    let normalized_base = normalize_openai_base_url(base_url);
    if kind == "deepseek" {
        let cfg =
            DeepSeekConfig::new(key, upstream_model.to_string()).with_base_url(normalized_base);
        DeepSeekClient::new(cfg)
            .map(|c| Arc::new(c) as Arc<dyn Llm>)
            .map_err(|e| format!("初始化 adk-rust DeepSeekClient 失败：{e}"))
    } else {
        let cfg = OpenAICompatibleConfig::new(key, upstream_model.to_string())
            .with_provider_name("openai-compatible")
            .with_base_url(normalized_base);
        OpenAICompatible::new(cfg)
            .map(|c| Arc::new(c) as Arc<dyn Llm>)
            .map_err(|e| format!("初始化 adk-rust OpenAICompatible 失败：{e}"))
    }
}

/// 为结构化 JSON 抽取任务（需求分段拆解、遗漏复审、批量用例生成、对话改用例提案）构造适配供应商的
/// `adk_rust::GenerateContentConfig`：
/// - 当实际走官方 `DeepSeekClient`（`provider == "deepseek"` 或未指定 provider 且为 deepseek 模型）时，
///   `DeepSeekClient` 会将 `response_schema` 映射为 `response_format: {"type": "json_object"}`，
///   同时关闭 thinking（`EffortLevel::None`）消除推理 token 挤占 JSON 导致的截断；
/// - 当走 `OpenAICompatible` 等其他客户端（即使模型名包含 `deepseek`，如经网关调用 `deepseek-v4.1-flash`）时，
///   **严禁**设置空对象 schema `{"type": "object"}`，因为 `adk-model` 的 `OpenAICompatible` 会将其包装成
///   `response_format: {"type": "json_schema", "strict": true, "schema": {"type": "object", "additionalProperties": false}}`，
///   会通过受约束解码强制模型只能输出空对象 `{}`！
pub fn structured_json_generation_config(
    provider: &str,
    model_name: &str,
    temperature: f32,
    max_output_tokens: i32,
) -> GenerateContentConfig {
    let provider_trimmed = provider.trim();
    let uses_deepseek_client = provider_trimmed.eq_ignore_ascii_case("deepseek")
        || (provider_trimmed.is_empty() && model_name.to_ascii_lowercase().contains("deepseek"));
    if uses_deepseek_client {
        let mut cfg = GenerateContentConfig {
            temperature: Some(temperature),
            max_output_tokens: Some(max_output_tokens.clamp(1024, 8192)),
            response_schema: Some(serde_json::json!({ "type": "object" })),
            ..GenerateContentConfig::default()
        };
        adk_rust::RequestOptions::default()
            .with_effort(adk_rust::EffortLevel::None)
            .apply(&mut cfg);
        cfg
    } else {
        GenerateContentConfig {
            temperature: Some(temperature),
            max_output_tokens: Some(max_output_tokens.max(8192)),
            ..GenerateContentConfig::default()
        }
    }
}

/// 通过 `adk-rust` 原生 `Llm::generate_content` 执行合成连通性探测。
pub async fn probe_model_with_adk(
    provider: &str,
    base_url: &str,
    api_key: Option<&str>,
    model_id: &str,
) -> Result<(u64, String), String> {
    let started = Instant::now();
    let llm = build_adk_llm_for_provider(Some(provider), base_url, api_key, model_id)?;
    let request = LlmRequest::new(
        model_id,
        vec![Content::new("user")
            .with_text("Synthetic connectivity check. Reply with the single word OK.")],
    )
    .with_config(GenerateContentConfig {
        max_output_tokens: Some(256),
        ..GenerateContentConfig::default()
    });

    let reply = tokio::time::timeout(Duration::from_secs(25), async {
        let mut responses = llm
            .generate_content(request, false)
            .await
            .map_err(|e| format!("ADK 模型探测调用失败：{e}"))?;
        let mut out = String::new();
        while let Some(resp) = responses.next().await {
            let resp = resp.map_err(|e| format!("ADK 响应流读取失败：{e}"))?;
            if let Some(err_msg) = resp.error_message {
                return Err(format!("模型返回错误：{err_msg}"));
            }
            if let Some(content) = resp.content {
                for text in content.parts.iter().filter_map(Part::text) {
                    out.push_str(text);
                }
            }
        }
        if out.trim().is_empty() {
            Err("模型返回空内容".to_string())
        } else {
            Ok(out.trim().chars().take(120).collect::<String>())
        }
    })
    .await
    .map_err(|_| "模型探测超时（25s）".to_string())??;

    Ok((started.elapsed().as_millis() as u64, reply))
}

/// 通过 `adk-rust` + `ResponseScorer` 运行 3 题固定合成基准评测（信息提取 / 数字排序 / 逻辑判断）。
pub async fn run_model_benchmark_with_adk(
    model_row_id: &str,
    provider: &str,
    base_url: &str,
    api_key: Option<&str>,
    upstream_model: &str,
) -> Result<ModelBenchmarkResultDto, String> {
    let llm = build_adk_llm_for_provider(Some(provider), base_url, api_key, upstream_model)?;
    let cases = join_all(
        BENCHMARK_CASES
            .into_iter()
            .map(|c| run_single_benchmark_case(llm.as_ref(), upstream_model, c)),
    )
    .await;
    let total_cases = cases.len() as i32;
    let passed_cases = cases.iter().filter(|c| c.passed).count() as i32;
    let avg_latency_ms = if cases.is_empty() {
        0
    } else {
        cases.iter().map(|c| c.latency_ms).sum::<i64>() / (cases.len() as i64)
    };
    Ok(ModelBenchmarkResultDto {
        id: format!("eval_{}", ulid::Ulid::generate()),
        model_id: model_row_id.to_string(),
        suite_version: BENCHMARK_SUITE_VERSION.to_string(),
        passed_cases,
        total_cases,
        avg_latency_ms,
        cases,
        created_at: Utc::now().to_rfc3339(),
    })
}

async fn run_single_benchmark_case(
    llm: &dyn Llm,
    model: &str,
    (id, prompt, expected): (&str, &str, &str),
) -> BenchmarkCaseResultDto {
    let start = Instant::now();
    let request = LlmRequest::new(model, vec![Content::new("user").with_text(prompt)]).with_config(
        GenerateContentConfig {
            max_output_tokens: Some(256),
            ..Default::default()
        },
    );
    let result = tokio::time::timeout(Duration::from_secs(25), async {
        let mut responses = llm
            .generate_content(request, false)
            .await
            .map_err(|_| "UPSTREAM_ERROR")?;
        let mut text = String::new();
        let mut tokens = None;
        while let Some(response) = responses.next().await {
            let response = response.map_err(|_| "UPSTREAM_ERROR")?;
            if response.error_message.is_some() {
                return Err("UPSTREAM_ERROR");
            }
            if let Some(usage) = response.usage_metadata {
                tokens = Some(i64::from(usage.total_token_count.max(0)));
            }
            if response.partial {
                continue;
            }
            if let Some(content) = response.content {
                for part in content.parts.iter().filter_map(Part::text) {
                    if text.len().saturating_add(part.len()) > 512 {
                        return Err("OUTPUT_TOO_LONG");
                    }
                    text.push_str(part);
                }
            }
        }
        if text.trim().is_empty() {
            return Err("EMPTY_OUTPUT");
        }
        let scorer = ResponseScorer::with_config(ResponseMatchConfig {
            algorithm: SimilarityAlgorithm::Exact,
            ..Default::default()
        });
        let exact = scorer.score(expected, text.trim()) == 1.0
            || text.trim().trim_matches('.').eq_ignore_ascii_case(expected);
        Ok((exact, tokens))
    })
    .await
    .unwrap_or(Err("UPSTREAM_TIMEOUT"));

    let (passed, total_tokens, reason_code) = match result {
        Ok((passed, tokens)) => (passed, tokens, (!passed).then_some("ANSWER_MISMATCH")),
        Err(code) => (false, None, Some(code)),
    };
    BenchmarkCaseResultDto {
        case_id: id.to_string(),
        passed,
        latency_ms: start.elapsed().as_millis() as i64,
        total_tokens,
        reason_code: reason_code.map(str::to_string),
    }
}

/// 构造 `adk-rust` 原生 `IntraCompactionConfig`。
pub fn build_intra_compaction_config(
    token_threshold: u64,
    overlap_events: usize,
) -> IntraCompactionConfig {
    IntraCompactionConfig::at_tokens(token_threshold)
        .with_overlap_event_count(overlap_events)
        .with_native(false)
}

/// 对官方 `adk_rust::LlmEventSummarizer` 的可观测包装。
pub struct InstrumentedLlmEventSummarizer {
    inner: LlmEventSummarizer,
    observer: Option<CompactionObserver>,
}

impl InstrumentedLlmEventSummarizer {
    pub fn new(llm: Arc<dyn Llm>, observer: Option<CompactionObserver>) -> Self {
        let inner = LlmEventSummarizer::new(llm).with_prompt_template(WORKBENCH_COMPACTION_PROMPT);
        Self { inner, observer }
    }
}

#[async_trait]
impl BaseEventsSummarizer for InstrumentedLlmEventSummarizer {
    async fn summarize_events(&self, events: &[Event]) -> AdkResult<Option<Event>> {
        if events.is_empty() {
            return Ok(None);
        }
        let started_at = Utc::now();
        let t0 = Instant::now();
        let before_tokens_est = estimate_tokens(events, 4) as usize;
        let compacted = self.inner.summarize_events(events).await?;

        if let Some(ref ev) = compacted {
            if let Some(ref obs) = self.observer {
                let ended_at = Utc::now();
                let duration_ms = t0.elapsed().as_millis().max(1).min(i32::MAX as u128) as i32;
                let (after_tokens_est, preview) = if let Some(ref comp) = ev.actions.compaction {
                    let after =
                        estimate_content_tokens(std::slice::from_ref(&comp.compacted_content), 4)
                            as usize;
                    let text: String = comp
                        .compacted_content
                        .parts
                        .iter()
                        .filter_map(|p| p.text())
                        .collect::<Vec<_>>()
                        .join("\n")
                        .chars()
                        .take(260)
                        .collect();
                    (after, text)
                } else {
                    (before_tokens_est, String::new())
                };
                let saved_tokens_est = before_tokens_est.saturating_sub(after_tokens_est);
                obs(CompactionMetrics {
                    events_summarized: events.len(),
                    before_tokens_est,
                    after_tokens_est,
                    saved_tokens_est,
                    duration_ms,
                    started_at,
                    ended_at,
                    summary_preview: preview,
                })
                .await;
            }
        }
        Ok(compacted)
    }
}

/// 面向多模态真机/PC Agent 的视觉载荷卫生钩子（用于 `LlmAgentBuilder::history_processor`）：
/// 仅保留最近 `keep_recent_image_turns` 条含图消息的原始图片字节，防止长程多步测试撑爆视觉 Token。
pub fn prune_old_inline_images(contents: &mut [Content], keep_recent_image_turns: usize) -> usize {
    let image_indices: Vec<usize> = contents
        .iter()
        .enumerate()
        .filter_map(|(idx, c)| {
            let has_img = c.parts.iter().any(|p| match p {
                Part::InlineData { mime_type, .. } => mime_type.starts_with("image/"),
                Part::FunctionResponse {
                    function_response, ..
                } => function_response
                    .inline_data
                    .iter()
                    .any(|d| d.mime_type.starts_with("image/")),
                _ => false,
            });
            has_img.then_some(idx)
        })
        .collect();

    if image_indices.len() <= keep_recent_image_turns {
        return 0;
    }

    let strip_count = image_indices.len() - keep_recent_image_turns;
    let mut stripped_images = 0usize;

    for &idx in image_indices.iter().take(strip_count) {
        let mut removed_part_indices = Vec::new();
        for (pidx, part) in contents[idx].parts.iter_mut().enumerate() {
            match part {
                Part::InlineData { mime_type, .. } if mime_type.starts_with("image/") => {
                    removed_part_indices.push(pidx);
                    stripped_images += 1;
                }
                Part::FunctionResponse {
                    function_response, ..
                } => {
                    let before = function_response.inline_data.len();
                    function_response
                        .inline_data
                        .retain(|d| !d.mime_type.starts_with("image/"));
                    stripped_images += before.saturating_sub(function_response.inline_data.len());
                }
                _ => {}
            }
        }
        for pidx in removed_part_indices.into_iter().rev() {
            contents[idx].parts.remove(pidx);
        }
        if contents[idx].parts.is_empty() {
            contents[idx].parts.push(Part::Text {
                text: "[历史步骤屏幕截图已归档，文字轨迹与控件摘要已保留]".to_string(),
            });
        }
    }

    stripped_images
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openai_compatible_deepseek_model_must_not_emit_empty_object_response_schema() {
        let cfg = structured_json_generation_config(
            "openai_compatible",
            "deepseek-v4.1-flash",
            0.1,
            8192,
        );
        assert!(
            cfg.response_schema.is_none(),
            "OpenAICompatible converts bare {{type:object}} response_schema into strict additionalProperties:false, forcing empty {{}} outputs"
        );
        assert_eq!(cfg.max_output_tokens, Some(8192));

        let native_ds =
            structured_json_generation_config("deepseek", "deepseek-v4.1-flash", 0.1, 8192);
        assert!(native_ds.response_schema.is_some());
    }
}
