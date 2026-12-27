use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use adk_sandbox::{ExecRequest, Language, SandboxBackend, SandboxError, WasmBackend};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Semaphore;
use wasmparser::{Encoding, Parser, Payload, TypeRef};

use crate::{
    error::AppError,
    modules::{
        authz::{domain::PermissionKey, service::AuthzService},
        identity::domain::ActorContext,
    },
};

const MAX_MODULE_BYTES: usize = 256 * 1024;
const MAX_JSON_BYTES: usize = 64 * 1024;
const RUN_TIMEOUT: Duration = Duration::from_secs(2);
static CAPACITY: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(2)));

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WasmAssertionRequest {
    module_b64: String,
    document: Value,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssertionOutcome {
    Passed,
    Failed,
    TimedOut,
    InvalidModule,
    ExecutionError,
}

#[derive(Debug, Serialize)]
pub struct WasmAssertionResult {
    outcome: AssertionOutcome,
    duration_ms: u64,
}

pub async fn run_authorized_assertion(
    authz: &AuthzService,
    actor: &ActorContext,
    project_id: &str,
    request: WasmAssertionRequest,
) -> Result<WasmAssertionResult, AppError> {
    if actor.as_user().is_none() {
        return Err(AppError::Forbidden("user identity required".into()));
    }
    let access = authz.authorize_project(actor, project_id).await?;
    access.require_action(PermissionKey::TestRun)?;
    let result = execute_assertion(request).await?;
    authz
        .authorize_project(actor, project_id)
        .await?
        .require_action(PermissionKey::TestRun)?;
    Ok(result)
}

async fn execute_assertion(request: WasmAssertionRequest) -> Result<WasmAssertionResult, AppError> {
    let started = Instant::now();
    if request.module_b64.len() > MAX_MODULE_BYTES.div_ceil(3) * 4 {
        return Err(AppError::BadRequest("WASM 文件不能超过 256 KiB".into()));
    }
    let code = STANDARD
        .decode(request.module_b64)
        .map_err(|_| AppError::BadRequest("无效的 WASM 文件编码".into()))?;
    let document = request.document.to_string();
    if document.len() > MAX_JSON_BYTES {
        return Err(AppError::BadRequest("JSON 输入不能超过 64 KiB".into()));
    }
    if code.len() > MAX_MODULE_BYTES || !validate_module(&code) {
        return Ok(result(AssertionOutcome::InvalidModule, started));
    }
    let permit = CAPACITY
        .clone()
        .try_acquire_owned()
        .map_err(|_| AppError::ServiceUnavailable("WASM 断言正在运行，请稍后重试".into()))?;
    // Keep the permit until the SDK worker actually exits, even if the HTTP caller
    // disconnects. Dropping the request cannot free a running execution slot.
    let task = tokio::spawn(async move {
        let _permit = permit;
        // ADK 3.1's ExecRequest accepts WAT text even though the public API here
        // intentionally receives a compiled core module.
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
    Ok(result(outcome, started))
}

fn result(outcome: AssertionOutcome, started: Instant) -> WasmAssertionResult {
    WasmAssertionResult {
        outcome,
        duration_ms: started.elapsed().as_millis() as u64,
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request(wat: &str, document: Value) -> WasmAssertionRequest {
        WasmAssertionRequest {
            module_b64: STANDARD.encode(wat::parse_str(wat).unwrap()),
            document,
        }
    }

    #[tokio::test]
    async fn wasm_reads_json_from_stdin_and_reports_boolean_on_stdout() {
        let module = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../solution-design/contracts/wasm-assertion-example.wat"
        ));
        assert!(matches!(
            execute_assertion(request(module, json!(1)))
                .await
                .unwrap()
                .outcome,
            AssertionOutcome::Passed
        ));
        assert!(matches!(
            execute_assertion(request(module, json!(2)))
                .await
                .unwrap()
                .outcome,
            AssertionOutcome::Failed
        ));
        assert!(matches!(
            execute_assertion(request(module, json!(10)))
                .await
                .unwrap()
                .outcome,
            AssertionOutcome::Failed
        ));
    }

    #[tokio::test]
    async fn wasm_rejects_filesystem_imports_and_stops_an_infinite_loop() {
        let filesystem = r#"(module (import "wasi_snapshot_preview1" "path_open" (func)))"#;
        assert!(matches!(
            execute_assertion(request(filesystem, json!(null)))
                .await
                .unwrap()
                .outcome,
            AssertionOutcome::InvalidModule
        ));
        let looping = r#"(module (func (export "_start") (loop $again (br $again))))"#;
        assert!(matches!(
            execute_assertion(request(looping, json!(null)))
                .await
                .unwrap()
                .outcome,
            AssertionOutcome::TimedOut
        ));
    }
}
