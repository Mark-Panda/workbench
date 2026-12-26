use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

#[derive(Debug, Clone)]
pub struct StepExecInput {
    pub run_id: String,
    pub frozen_item_id: String,
    pub call_uid: String,
    pub execution_epoch: i64,
    pub target_url: String,
    pub assertion: String,
    pub timeout: Duration,
}

#[derive(Debug, Clone)]
pub struct StepExecOutcome {
    pub outcome: String, // "passed" | "failed"
    pub verdict_reason: String,
    pub screenshot_png: Option<Vec<u8>>,
    pub environment_fingerprint: Option<Value>,
}

#[derive(Debug, Clone)]
pub enum StepExecFault {
    /// 外部动作可能已经执行，但回执丢失或超时未明：必须转入 `unknown` / `waiting_reconcile`，严禁盲重放。
    ReceiptUnknown(String),
    /// 明确尚未执行的本地启动错误。
    NotExecuted(String),
}

#[async_trait]
pub trait WebStepExecutor: Send + Sync {
    async fn execute_step(&self, input: StepExecInput) -> Result<StepExecOutcome, StepExecFault>;
}

/// 真实 Chromium + Playwright 确定性执行器（调用 `mcp-servers/playwright-web-mcp/run-case.mjs`）。
#[derive(Debug, Clone)]
pub struct PlaywrightWebExecutor {
    script_path: PathBuf,
    allowed_hosts: Vec<String>,
}

#[derive(Debug, Serialize)]
struct RunnerStdinPayload {
    target_url: String,
    assertion: String,
    screenshot_path: String,
    allowed_hosts: Vec<String>,
    timeout_ms: u64,
}

#[derive(Debug, Deserialize)]
struct RunnerStdoutPayload {
    outcome: String,
    verdict_reason: String,
    screenshot_path: Option<String>,
    environment_fingerprint: Option<Value>,
}

impl PlaywrightWebExecutor {
    pub fn from_workspace_root() -> Self {
        let candidates = [
            PathBuf::from("mcp-servers/playwright-web-mcp/run-case.mjs"),
            PathBuf::from("../../mcp-servers/playwright-web-mcp/run-case.mjs"),
        ];
        let script_path = candidates
            .into_iter()
            .find(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from("mcp-servers/playwright-web-mcp/run-case.mjs"));

        Self {
            script_path,
            allowed_hosts: vec!["127.0.0.1".to_string(), "localhost".to_string()],
        }
    }

    pub fn with_script_path(script_path: PathBuf) -> Self {
        Self {
            script_path,
            allowed_hosts: vec!["127.0.0.1".to_string(), "localhost".to_string()],
        }
    }
}

#[async_trait]
impl WebStepExecutor for PlaywrightWebExecutor {
    async fn execute_step(&self, input: StepExecInput) -> Result<StepExecOutcome, StepExecFault> {
        let shot_path = std::env::temp_dir().join(format!(
            "wb_shot_{}_{}.png",
            input.frozen_item_id,
            ulid::Ulid::generate()
        ));

        let payload = RunnerStdinPayload {
            target_url: input.target_url,
            assertion: input.assertion,
            screenshot_path: shot_path.to_string_lossy().to_string(),
            allowed_hosts: self.allowed_hosts.clone(),
            timeout_ms: input.timeout.as_millis().clamp(1000, 60_000) as u64,
        };
        let payload_json = serde_json::to_vec(&payload)
            .map_err(|e| StepExecFault::NotExecuted(format!("serialize runner payload: {e}")))?;

        let mut child = Command::new("node")
            .arg(&self.script_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                StepExecFault::NotExecuted(format!(
                    "failed to spawn playwright runner ({}): {e}",
                    self.script_path.display()
                ))
            })?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(&payload_json)
                .await
                .map_err(|e| StepExecFault::ReceiptUnknown(format!("write stdin failed: {e}")))?;
            drop(stdin);
        }

        let output = match tokio::time::timeout(
            input.timeout + Duration::from_secs(5),
            child.wait_with_output(),
        )
        .await
        {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => {
                let _ = tokio::fs::remove_file(&shot_path).await;
                return Err(StepExecFault::ReceiptUnknown(format!(
                    "wait playwright runner failed: {e}"
                )));
            }
            Err(_) => {
                let _ = tokio::fs::remove_file(&shot_path).await;
                return Err(StepExecFault::ReceiptUnknown(
                    "playwright runner timed out; external action receipt unknown".to_string(),
                ));
            }
        };

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let _ = tokio::fs::remove_file(&shot_path).await;
            return Err(StepExecFault::ReceiptUnknown(format!(
                "playwright runner exited with {}: {}",
                output.status,
                stderr.trim()
            )));
        }

        let parsed: RunnerStdoutPayload = serde_json::from_slice(&output.stdout).map_err(|e| {
            StepExecFault::ReceiptUnknown(format!("invalid playwright runner stdout json: {e}"))
        })?;

        let screenshot_png = if let Some(path) = parsed.screenshot_path {
            let bytes = tokio::fs::read(&path).await.ok();
            let _ = tokio::fs::remove_file(&path).await;
            bytes
        } else {
            let _ = tokio::fs::remove_file(&shot_path).await;
            None
        };

        Ok(StepExecOutcome {
            outcome: if parsed.outcome == "passed" {
                "passed".to_string()
            } else {
                "failed".to_string()
            },
            verdict_reason: parsed.verdict_reason,
            screenshot_png,
            environment_fingerprint: parsed.environment_fingerprint,
        })
    }
}
