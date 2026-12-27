use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use adk_rust::intra_compaction::{estimate_content_tokens, estimate_tokens};
use adk_rust::model::anthropic::{AnthropicClient, AnthropicConfig};
use adk_rust::model::deepseek::{DeepSeekClient, DeepSeekConfig};
use adk_rust::model::fallback::FallbackLlm;
use adk_rust::model::ollama::{OllamaConfig, OllamaModel};
use adk_rust::model::openai_compatible::{OpenAICompatible, OpenAICompatibleConfig};
use adk_rust::model::openrouter::{OpenRouterClient, OpenRouterConfig};
use adk_rust::model::routed::{DecisionRouter, Route, RoutedLlm};
use adk_rust::model::systemone::LogprobDecisionModel;
use adk_rust::model::GeminiModel;
use adk_rust::{
    Answer, AnswerStatus, BaseEventsSummarizer, Content, DecisionModel, DecisionRequest, Event,
    IntraCompactionConfig, Llm, LlmEventSummarizer, NamedQuestion, Part, QuestionKind,
    Result as AdkResult,
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};

const WORKBENCH_COMPACTION_PROMPT: &str = "\
以下是 AI Workbench 云端 Agent 与用户及工具之间的历史交互轨迹。请用简洁、准确的中文生成语义压缩摘要，必须完整保留：\n\
1. 用户的核心目标、关键约束与已确认的事实/指标数值；\n\
2. 已执行过的工具调用或真机/PC 操作步骤、回执结果与失败原因（避免后续重复执行相同步骤）；\n\
3. 尚未完成的子目标或待核验条件。\n\
严禁在摘要中虚构未出现过的数据，严禁输出任何敏感凭据或密钥。保持简短精炼。\n\n\
{conversation_history}";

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

/// 统一构造官方 `adk-rust` LLM 客户端：
/// 模型目录按显式协议选驱动；旧环境配置只识别确切的官方主机与既有 DeepSeek 模型名。
/// - DeepSeek -> `DeepSeekClient`（原生解析 `prompt_cache_hit_tokens` + 视觉多模态）
/// - Anthropic -> `AnthropicClient`（原生 Claude Messages + Prompt Caching）
/// - Gemini -> `GeminiModel`（原生 Google AI Studio / Gemini 多模态）
/// - Ollama -> `OllamaModel`（原生本地私有化 Ollama）
/// - OpenRouter -> `OpenRouterClient`（原生 OpenRouter 路由）
/// - 其余 -> `OpenAICompatible`
pub fn build_adk_llm(
    base_url: &str,
    api_key: Option<&str>,
    upstream_model: &str,
) -> Result<Arc<dyn Llm>, String> {
    build_adk_llm_for_provider(None, base_url, api_key, upstream_model)
}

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
            .map_err(|e| format!("初始化 adk-rust DeepSeekClient 模型失败：{e}"))
    } else {
        let cfg = OpenAICompatibleConfig::new(key, upstream_model.to_string())
            .with_provider_name("openai-compatible")
            .with_base_url(normalized_base);
        OpenAICompatible::new(cfg)
            .map(|c| Arc::new(c) as Arc<dyn Llm>)
            .map_err(|e| format!("初始化 adk-rust OpenAICompatible 模型失败：{e}"))
    }
}

/// 根据 `routing_strategy`（`single` / `fallback` / `routed_decision`）将主/备模型组合为原生 `FallbackLlm` 或 `RoutedLlm`：
/// - `fallback`：主模型遭遇限流/超时/故障时由 `adk-model::FallbackLlm` 自动无感切换至备模型；
/// - `routed_decision`：通过 `adk-model::RoutedLlm` + `LogprobDecisionModel` 根据请求复杂度在快速主模型与深度备模型间智能分流并自动升档兜底。
pub fn build_resilient_adk_llm(
    routing_strategy: &str,
    primary_llm: Arc<dyn Llm>,
    fallback_llm: Option<Arc<dyn Llm>>,
    decision_base_url: Option<&str>,
    decision_api_key: Option<&str>,
    decision_model_id: Option<&str>,
) -> Arc<dyn Llm> {
    let Some(backup) = fallback_llm else {
        return primary_llm;
    };
    match routing_strategy {
        "routed_decision" => {
            let mut builder = RoutedLlm::builder()
                .route(
                    Route::new("primary_fast", primary_llm.clone())
                        .with_description("常规步骤、简单查询或轻量文本处理"),
                )
                .route(
                    Route::new("deep_backup", backup.clone())
                        .with_description("复杂多步推理、高风险架构排障、精密边界分析"),
                )
                .default_route("primary_fast")
                .no_answer_route("primary_fast");

            if let (Some(base), Some(model_id)) = (decision_base_url, decision_model_id) {
                let normalized = normalize_openai_base_url(base);
                if let Ok(mut dm) = LogprobDecisionModel::new(normalized, model_id.to_string()) {
                    if let Some(k) = decision_api_key.filter(|s| !s.is_empty()) {
                        dm = dm.with_api_key(k.to_string());
                    }
                    let router = DecisionRouter::new(Arc::new(dm) as Arc<dyn DecisionModel>)
                        .with_min_confidence(0.55);
                    builder = builder.router(router);
                }
            }
            match builder.build() {
                Ok(routed) => Arc::new(routed) as Arc<dyn Llm>,
                Err(_) => Arc::new(FallbackLlm::builder(primary_llm).fallback(backup).build())
                    as Arc<dyn Llm>,
            }
        }
        "fallback" => {
            Arc::new(FallbackLlm::builder(primary_llm).fallback(backup).build()) as Arc<dyn Llm>
        }
        _ => primary_llm,
    }
}

/// 利用 `adk-rust` 原生 `LogprobDecisionModel` 执行高置信度是非验收裁判（当上游不支持 logprobs 时优雅返回 `None` 供上层回退）。
pub async fn judge_binary_with_decision_model(
    base_url: &str,
    api_key: Option<&str>,
    model_id: &str,
    context_text: &str,
    question: &str,
) -> Option<(bool, f64)> {
    let normalized = normalize_openai_base_url(base_url);
    let mut dm = LogprobDecisionModel::new(normalized, model_id.to_string()).ok()?;
    if let Some(k) = api_key.filter(|s| !s.is_empty()) {
        dm = dm.with_api_key(k.to_string());
    }
    let req = DecisionRequest::new(model_id)
        .with_state(Part::text_part(context_text))
        .with_question(NamedQuestion::new(
            "passed",
            question,
            QuestionKind::binary(),
        ));
    let resp = dm.decide(req).await.ok()?;
    match resp.answer("passed")? {
        AnswerStatus::Answered {
            answer: Answer::Binary { p_true, .. },
            confidence,
            ..
        } if (0.0..=1.0).contains(p_true) && *p_true != 0.5 => {
            Some((*p_true > 0.5, confidence.value))
        }
        _ => None,
    }
}

/// 构造 `adk-rust` 原生 `IntraCompactionConfig`（按估算 Token 阈值触发，保留最近 `overlap_events` 条完整轨迹，
/// 并固定交由 `LlmEventSummarizer` 执行跨供应商一致的语义摘要压缩）。
pub fn build_intra_compaction_config(
    token_threshold: u64,
    overlap_events: usize,
) -> IntraCompactionConfig {
    IntraCompactionConfig::at_tokens(token_threshold)
        .with_overlap_event_count(overlap_events)
        .with_native(false)
}

/// 对官方 `adk_rust::LlmEventSummarizer` 的轻量可观测包装：
/// 100% 委托官方 `LlmEventSummarizer::summarize_events` 执行语义压缩，同时上报压缩前后 Token 与耗时供 AgentOps Span 落盘。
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
/// 仅保留最近 `keep_recent_image_turns` 条含图消息的原始图片字节，对更早步骤的历史截图做字节剥离（保留文字轨迹与 MinIO 存档提示），
/// 避免长程测试中重复回传十几张历史截图撑爆 VLM 视觉 Token；文本上下文的语义压缩仍由 `adk-rust` 原生 `IntraCompactionConfig` + `LlmEventSummarizer` 完成。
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
                text: "[历史步骤屏幕截图已归档至对象存储，文字轨迹与控件摘要已保留]".to_string(),
            });
        }
    }

    stripped_images
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_rust::model::{ScriptedLlm, ScriptedResponse};
    use adk_rust::runner::IntraInvocationCompactor;
    use adk_rust::{FunctionResponseData, InlineDataPart};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn native_adk_intra_compactor_with_llm_event_summarizer_compacts_and_reports_metrics() {
        let scripted = Arc::new(ScriptedLlm::new(
            "scripted-summarizer",
            vec![ScriptedResponse::text(
                "摘要：已确认 order-gateway 内存 97.4% 且出现 47 次 502 超时，待审批重启 pod-order-gw-3。",
            )],
        ));

        let observed_saved = Arc::new(AtomicUsize::new(0));
        let observed_events = Arc::new(AtomicUsize::new(0));
        let saved_ref = Arc::clone(&observed_saved);
        let events_ref = Arc::clone(&observed_events);

        let observer: CompactionObserver = Arc::new(move |m: CompactionMetrics| {
            let saved_ref = Arc::clone(&saved_ref);
            let events_ref = Arc::clone(&events_ref);
            Box::pin(async move {
                saved_ref.store(m.saved_tokens_est, Ordering::SeqCst);
                events_ref.store(m.events_summarized, Ordering::SeqCst);
            })
        });

        let summarizer = Arc::new(InstrumentedLlmEventSummarizer::new(
            scripted.clone(),
            Some(observer),
        ));
        let config = build_intra_compaction_config(120, 2);
        let compactor = IntraInvocationCompactor::new(config, summarizer);

        let long_log = "HTTP_502_UPSTREAM_TIMEOUT pod-order-gw-3 heap=97.4% ".repeat(40);
        let mut events = Vec::new();
        for idx in 0..6 {
            let mut ev = Event::new("inv_test");
            ev.author = if idx % 2 == 0 {
                "user".to_string()
            } else {
                "ops_agent".to_string()
            };
            ev.llm_response.content = Some(
                Content::new(if idx % 2 == 0 { "user" } else { "model" })
                    .with_text(format!("轮次 {idx}: {long_log}")),
            );
            events.push(ev);
        }

        let compacted = compactor
            .maybe_compact(&events)
            .await
            .expect("compaction call ok")
            .expect("should compact when exceeding threshold");

        assert!(compacted.len() < events.len());
        assert!(compacted[0].actions.compaction.is_some());
        assert!(observed_events.load(Ordering::SeqCst) >= 2);
        assert!(observed_saved.load(Ordering::SeqCst) > 50);
        assert_eq!(scripted.requests().len(), 1);
    }

    #[test]
    fn prunes_only_old_inline_images_keeping_recent_two_turns() {
        let img = vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 4];
        let mut contents = vec![
            Content::new("user")
                .with_text("step 0")
                .with_inline_data("image/jpeg", img.clone()),
            Content {
                role: "function".to_string(),
                parts: vec![Part::FunctionResponse {
                    function_response: FunctionResponseData::with_inline_data(
                        "device_tap",
                        json!({"ok": true}),
                        vec![InlineDataPart {
                            mime_type: "image/jpeg".to_string(),
                            data: img.clone(),
                            uri: None,
                            annotations: None,
                        }],
                    ),
                    id: Some("c1".to_string()),
                    annotations: None,
                }],
            },
            Content {
                role: "function".to_string(),
                parts: vec![Part::FunctionResponse {
                    function_response: FunctionResponseData::with_inline_data(
                        "device_swipe",
                        json!({"ok": true}),
                        vec![InlineDataPart {
                            mime_type: "image/jpeg".to_string(),
                            data: img.clone(),
                            uri: None,
                            annotations: None,
                        }],
                    ),
                    id: Some("c2".to_string()),
                    annotations: None,
                }],
            },
            Content {
                role: "function".to_string(),
                parts: vec![Part::FunctionResponse {
                    function_response: FunctionResponseData::with_inline_data(
                        "device_key",
                        json!({"ok": true}),
                        vec![InlineDataPart {
                            mime_type: "image/jpeg".to_string(),
                            data: img,
                            uri: None,
                            annotations: None,
                        }],
                    ),
                    id: Some("c3".to_string()),
                    annotations: None,
                }],
            },
        ];

        let stripped = prune_old_inline_images(&mut contents, 2);
        assert_eq!(stripped, 2);
        // 第 0、1 条旧图已剥离，第 2、3 条最新图保留
        assert!(contents[0].parts.iter().all(|p| !p.is_media()));
        if let Part::FunctionResponse {
            function_response, ..
        } = &contents[1].parts[0]
        {
            assert!(function_response.inline_data.is_empty());
        }
        if let Part::FunctionResponse {
            function_response, ..
        } = &contents[2].parts[0]
        {
            assert_eq!(function_response.inline_data.len(), 1);
        }
        if let Part::FunctionResponse {
            function_response, ..
        } = &contents[3].parts[0]
        {
            assert_eq!(function_response.inline_data.len(), 1);
        }
    }
}
