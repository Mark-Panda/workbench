use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use adk_sandbox::{ExecRequest, Language, SandboxBackend, SandboxError, WasmBackend};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Semaphore;
use wasmparser::{Encoding, Parser, Payload, TypeRef};

use crate::error::{EngineError, EngineResult};

const MAX_MODULE_BYTES: usize = 256 * 1024;
const MAX_JSON_BYTES: usize = 64 * 1024;
const RUN_TIMEOUT: Duration = Duration::from_secs(2);
static CAPACITY: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(2)));

#[derive(Debug, Clone, Deserialize)]
pub struct WasmAssertionRequest {
    pub module_b64: String,
    pub document: Value,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AssertionOutcome {
    Passed,
    Failed,
    TimedOut,
    InvalidModule,
    ExecutionError,
}

#[derive(Debug, Clone, Serialize)]
pub struct WasmAssertionResult {
    pub outcome: AssertionOutcome,
    pub duration_ms: u64,
}

/// 使用 `adk-sandbox`（WASI Preview 1）在本地隔离沙箱内执行用户上传的 `.wasm` 确定性断言模块。
/// 仅允许极小标准输入输出导入集，严禁文件系统或网络导入。
pub async fn execute_wasm_assertion(
    request: WasmAssertionRequest,
) -> EngineResult<WasmAssertionResult> {
    let started = Instant::now();
    if request.module_b64.len() > MAX_MODULE_BYTES.div_ceil(3) * 4 {
        return Err(EngineError::BadRequest(
            "WASM 文件不能超过 256 KiB".to_string(),
        ));
    }
    let code = STANDARD
        .decode(request.module_b64.trim())
        .map_err(|_| EngineError::BadRequest("无效的 WASM 文件 Base64 编码".to_string()))?;
    let document = request.document.to_string();
    if document.len() > MAX_JSON_BYTES {
        return Err(EngineError::BadRequest(
            "JSON 输入不能超过 64 KiB".to_string(),
        ));
    }
    if code.len() > MAX_MODULE_BYTES || !validate_module(&code) {
        return Ok(WasmAssertionResult {
            outcome: AssertionOutcome::InvalidModule,
            duration_ms: started.elapsed().as_millis() as u64,
        });
    }

    let permit = CAPACITY
        .clone()
        .try_acquire_owned()
        .map_err(|_| EngineError::Unavailable("WASM 断言正在运行，请稍后重试".to_string()))?;

    let task = tokio::spawn(async move {
        let _permit = permit;
        let wat = tokio::task::spawn_blocking(move || wasmprinter::print_bytes(code))
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or(SandboxError::InvalidRequest("invalid WASM module".into()))?;
        WasmBackend::new()
            .execute(ExecRequest {
                language: Language::Wasm,
                code: wat,
                stdin: Some(document),
                timeout: RUN_TIMEOUT,
                memory_limit_mb: Some(16),
                env: HashMap::new(),
            })
            .await
    });

    let outcome = match tokio::time::timeout(Duration::from_secs(8), task).await {
        Ok(Ok(Ok(execution))) if execution.exit_code == 0 && execution.stderr.is_empty() => {
            match serde_json::from_str::<bool>(execution.stdout.trim()) {
                Ok(true) => AssertionOutcome::Passed,
                Ok(false) => AssertionOutcome::Failed,
                Err(_) => AssertionOutcome::ExecutionError,
            }
        }
        Err(_) | Ok(Ok(Err(SandboxError::Timeout { .. }))) => AssertionOutcome::TimedOut,
        Ok(Ok(Err(SandboxError::InvalidRequest(_)))) => AssertionOutcome::InvalidModule,
        _ => AssertionOutcome::ExecutionError,
    };

    Ok(WasmAssertionResult {
        outcome,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

fn validate_module(code: &[u8]) -> bool {
    if !code.starts_with(b"\0asm\x01\0\0\0") {
        return false;
    }
    for payload in Parser::new(0).parse_all(code) {
        match payload {
            Err(_) => return false,
            Ok(Payload::Version { encoding, .. }) if encoding != Encoding::Module => return false,
            Ok(Payload::ImportSection(imports)) => {
                if imports.into_imports().any(|entry| {
                    !entry.is_ok_and(|import| {
                        import.module == "wasi_snapshot_preview1"
                            && matches!(
                                import.name,
                                "fd_read"
                                    | "fd_write"
                                    | "proc_exit"
                                    | "args_get"
                                    | "args_sizes_get"
                                    | "environ_get"
                                    | "environ_sizes_get"
                            )
                            && matches!(import.ty, TypeRef::Func(_))
                    })
                }) {
                    return false;
                }
            }
            Ok(Payload::TableSection(tables)) => {
                if tables.count() > 1
                    || tables.into_iter().any(|entry| {
                        !entry.is_ok_and(|table| {
                            !table.ty.table64
                                && !table.ty.shared
                                && table.ty.maximum.is_some_and(|max| max <= 4096)
                        })
                    })
                {
                    return false;
                }
            }
            Ok(Payload::MemorySection(memories)) => {
                if memories.count() > 1
                    || memories.into_iter().any(|entry| {
                        !entry.is_ok_and(|memory| {
                            !memory.memory64 && !memory.shared && memory.initial <= 256
                        })
                    })
                {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}
