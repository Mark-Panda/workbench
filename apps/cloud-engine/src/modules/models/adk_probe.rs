use std::time::Duration;

use adk_rust::futures::StreamExt;
use adk_rust::realtime::gemini::{GeminiLiveBackend, GeminiRealtimeModel};
use adk_rust::realtime::openai::OpenAIRealtimeModel;
use adk_rust::realtime::{RealtimeConfig, RealtimeModel, ServerEvent};
use adk_rust::{Content, GenerateContentConfig, LlmRequest, Part};

use crate::modules::agent_ops::compaction::build_adk_llm_for_provider;

const SYNTHETIC_PROBE: &str = "Synthetic connectivity check. Reply with the single word OK.";

pub async fn probe_native_text(
    provider: &str,
    base_url: &str,
    api_key: Option<&str>,
    model_id: &str,
) -> Result<(), &'static str> {
    let llm = build_adk_llm_for_provider(Some(provider), base_url, api_key, model_id)
        .map_err(|_| "PROVIDER_CONFIG_UNSUPPORTED")?;
    let request = LlmRequest::new(
        model_id,
        vec![Content::new("user").with_text(SYNTHETIC_PROBE)],
    )
    .with_config(GenerateContentConfig {
        max_output_tokens: Some(64),
        ..GenerateContentConfig::default()
    });
    tokio::time::timeout(Duration::from_secs(25), async {
        let mut responses = llm
            .generate_content(request, false)
            .await
            .map_err(|_| "MODEL_PROBE_FAILED")?;
        while let Some(response) = responses.next().await {
            let response = response.map_err(|_| "MODEL_PROBE_FAILED")?;
            if response.error_message.is_some() {
                return Err("MODEL_PROBE_FAILED");
            }
            if response.content.is_some_and(|content| {
                content
                    .parts
                    .iter()
                    .filter_map(Part::text)
                    .any(|s| !s.trim().is_empty())
            }) {
                return Ok(());
            }
        }
        Err("MODEL_PROBE_EMPTY")
    })
    .await
    .map_err(|_| "UPSTREAM_TIMEOUT")?
}

fn official_realtime_backend(provider: &str, base_url: &str) -> Option<&'static str> {
    let url = reqwest::Url::parse(base_url).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    match (provider, url.host_str(), url.path().trim_end_matches('/')) {
        ("openai_compatible" | "openai", Some("api.openai.com"), "" | "/v1") => Some("openai"),
        (
            "google_gemini" | "gemini",
            Some("generativelanguage.googleapis.com"),
            "" | "/v1beta" | "/v1",
        ) => Some("gemini"),
        _ => None,
    }
}

/// 只用合成文本验证真实双向连接，不引入设备、录音、对话留存或工具调用。
pub async fn probe_realtime(
    provider: &str,
    base_url: &str,
    api_key: Option<&str>,
    model_id: &str,
) -> Result<(), &'static str> {
    let backend =
        official_realtime_backend(provider, base_url).ok_or("REALTIME_PROVIDER_UNSUPPORTED")?;
    let key = api_key
        .filter(|key| !key.trim().is_empty())
        .ok_or("REALTIME_CREDENTIAL_REQUIRED")?;
    let model: Box<dyn RealtimeModel> = if backend == "openai" {
        if !model_id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
        {
            return Err("REALTIME_MODEL_ID_INVALID");
        }
        Box::new(OpenAIRealtimeModel::new(key, model_id))
    } else {
        Box::new(GeminiRealtimeModel::new(
            GeminiLiveBackend::studio(key),
            model_id,
        ))
    };
    let config = if backend == "openai" {
        RealtimeConfig::new().with_modalities(vec!["text".to_string()])
    } else {
        RealtimeConfig::new().with_audio_only()
    };
    let session = tokio::time::timeout(Duration::from_secs(10), model.connect(config))
        .await
        .map_err(|_| "UPSTREAM_TIMEOUT")?
        .map_err(|_| "REALTIME_CONNECT_FAILED")?;
    let outcome = tokio::time::timeout(Duration::from_secs(15), async {
        session
            .send_text(SYNTHETIC_PROBE)
            .await
            .map_err(|_| "REALTIME_PROBE_FAILED")?;
        session
            .create_response()
            .await
            .map_err(|_| "REALTIME_PROBE_FAILED")?;
        let mut has_output = false;
        while let Some(event) = session.next_event().await {
            match event.map_err(|_| "REALTIME_PROBE_FAILED")? {
                ServerEvent::Error { .. } => return Err("REALTIME_PROBE_FAILED"),
                ServerEvent::TextDelta { delta, .. } => has_output |= !delta.trim().is_empty(),
                ServerEvent::AudioDelta { delta, .. } => has_output |= !delta.is_empty(),
                ServerEvent::ResponseDone { response, .. } => {
                    if response
                        .get("status")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|status| status != "completed")
                    {
                        return Err("REALTIME_PROBE_FAILED");
                    }
                    return if has_output {
                        Ok(())
                    } else {
                        Err("REALTIME_PROBE_EMPTY")
                    };
                }
                _ => {}
            }
        }
        Err("REALTIME_DISCONNECTED")
    })
    .await
    .unwrap_or(Err("UPSTREAM_TIMEOUT"));
    let _ = tokio::time::timeout(Duration::from_secs(2), session.close()).await;
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn realtime_probe_never_reuses_credentials_from_a_different_origin_or_path() {
        assert_eq!(
            official_realtime_backend("openai_compatible", "https://api.openai.com/v1"),
            Some("openai")
        );
        assert_eq!(
            official_realtime_backend(
                "google_gemini",
                "https://generativelanguage.googleapis.com/v1beta"
            ),
            Some("gemini")
        );
        assert_eq!(
            official_realtime_backend("openai_compatible", "https://api.openai.com.example.net/v1"),
            None
        );
        assert_eq!(
            official_realtime_backend("openai_compatible", "https://api.openai.com/proxy"),
            None
        );
        assert_eq!(
            official_realtime_backend("vllm_private", "https://api.openai.com"),
            None
        );
    }
}
