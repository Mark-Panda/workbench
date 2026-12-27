use std::{
    path::PathBuf,
    process::Stdio,
    sync::atomic::{AtomicUsize, Ordering},
    sync::{Arc, LazyLock},
    time::Duration,
};

use adk_rust::{Event, Part, Tool, ToolContext};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::{Mutex, OwnedSemaphorePermit, Semaphore},
};

use crate::{
    infra::db::{run_in_tenant_tx, TenantScope},
    modules::{
        authz::{domain::PermissionKey, service::AuthzService},
        memories::domain::redact_memory_secrets,
    },
};

const CONCURRENCY: usize = 2;
const MAX_CALLS: usize = 12;
const MAX_SOURCE: usize = 16 * 1024;
const MAX_OUTPUT: usize = 8 * 1024;
const WORKSPACE_TTL_SECONDS: &str = "600";
const READY_MARKER: &str = "WORKBENCH_SANDBOX_READY_v1\n";
static CAPACITY: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(CONCURRENCY)));
pub(crate) const TOOL_NAME: &str = "run_sandbox_script";

#[derive(Clone)]
enum DockerEndpoint {
    RemoteTls {
        address: String,
        tls_dir: PathBuf,
    },
    #[cfg(feature = "local-script-sandbox")]
    LocalSocket,
    #[cfg(test)]
    LocalContext(String),
}

#[derive(Clone)]
struct ScriptSandbox {
    endpoint: DockerEndpoint,
    image: String,
}

enum WorkspaceSlot {
    New,
    Active(Workspace),
    Lost,
}

/// One sandbox per uninterrupted ADK execution. Never resolve a container from
/// model input or reuse an orphaned workspace after losing the handle.
struct Workspace {
    sandbox: ScriptSandbox,
    name: String,
    capacity: Option<OwnedSemaphorePermit>,
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let Some(capacity) = self.capacity.take() else {
            return;
        };
        let (sandbox, name) = (self.sandbox.clone(), self.name.clone());
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _capacity = capacity;
                let removed = tokio::time::timeout(
                    Duration::from_secs(5),
                    sandbox.docker()
                        .args(["rm", "-f", &name])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status(),
                ).await;
                if !matches!(removed, Ok(Ok(status)) if status.success()) {
                    // The platform-owned PID 1 enforces expiry even if this daemon cannot be reached.
                    tracing::debug!(container = %name, "sandbox workspace removal not confirmed; bounded by runtime expiry");
                }
            });
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Language {
    Python,
    #[serde(rename = "javascript")]
    JavaScript,
    Shell,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScriptRequest {
    language: Language,
    source: String,
}

impl ScriptSandbox {
    fn from_env() -> Option<Self> {
        let image = std::env::var("WORKBENCH_AGENT_SANDBOX_IMAGE").ok()?;
        if !valid_image(&image) {
            return None;
        }
        let mode = match std::env::var("WORKBENCH_AGENT_SANDBOX_MODE") {
            Ok(mode) => Some(mode),
            Err(std::env::VarError::NotPresent) => None,
            Err(_) => return None,
        };
        match mode.as_deref() {
            None | Some("remote_tls") => Self::remote_from_env(image),
            #[cfg(feature = "local-script-sandbox")]
            Some("local_docker") => Some(Self {
                endpoint: DockerEndpoint::LocalSocket,
                image,
            }),
            _ => None,
        }
    }

    fn remote_from_env(image: String) -> Option<Self> {
        let address = std::env::var("WORKBENCH_AGENT_SANDBOX_DOCKER_HOST").ok()?;
        let tls_dir = PathBuf::from(std::env::var_os("WORKBENCH_AGENT_SANDBOX_TLS_DIR")?);
        (valid_address(&address) && tls_dir.is_absolute()).then_some(Self {
            endpoint: DockerEndpoint::RemoteTls { address, tls_dir },
            image,
        })
    }

    fn docker(&self) -> Command {
        let mut command = Command::new("docker");
        command
            .env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .kill_on_drop(true);
        match &self.endpoint {
            DockerEndpoint::RemoteTls { address, tls_dir } => {
                command
                    .args(["--host", address, "--tlsverify", "--tlscacert"])
                    .arg(tls_dir.join("ca.pem"))
                    .arg("--tlscert")
                    .arg(tls_dir.join("cert.pem"))
                    .arg("--tlskey")
                    .arg(tls_dir.join("key.pem"));
            }
            #[cfg(feature = "local-script-sandbox")]
            DockerEndpoint::LocalSocket => {
                command.args(["--host", "unix:///run/workbench/docker.sock"]);
            }
            #[cfg(test)]
            DockerEndpoint::LocalContext(context) => {
                command.args(["--context", context]);
                if let Some(path) = std::env::var_os("PATH") {
                    command.env("PATH", path);
                }
                if let Some(home) = std::env::var_os("HOME") {
                    command.env("HOME", home);
                }
            }
        }
        command
    }

    fn runtime(&self) -> &str {
        match self.endpoint {
            DockerEndpoint::RemoteTls { .. } => "runsc",
            #[cfg(feature = "local-script-sandbox")]
            DockerEndpoint::LocalSocket => "runc",
            #[cfg(test)]
            DockerEndpoint::LocalContext(_) => "runc",
        }
    }

    fn create_command(&self, name: &str) -> Command {
        let mut command = self.docker();
        command.args([
            "run",
            "--rm",
            "--detach",
            "--name",
            name,
            "--label=io.workbench.sandbox=script",
            "--pull=never",
            "--runtime",
            self.runtime(),
            "--network=none",
            "--read-only",
            "--no-healthcheck",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            // Only the platform-owned idle supervisor runs with this UID,
            // so commands cannot suspend or alter its expiry timer.
            "--user=0:0",
            "--pids-limit=32",
            "--memory=128m",
            "--memory-swap=128m",
            "--cpus=0.5",
            "--log-driver=none",
            "--tmpfs=/tmp:rw,noexec,nosuid,nodev,size=16777216,mode=1777",
            "--tmpfs=/workspace:rw,noexec,nosuid,nodev,size=33554432,mode=0700,uid=65534,gid=65534",
            "--entrypoint=/bin/sleep",
            &self.image,
            WORKSPACE_TTL_SECONDS,
        ]);
        command
    }

    fn exec_command(&self, name: &str, language: &Language) -> Command {
        let mut command = self.docker();
        command
            .args([
                "exec",
                "-i",
                "--user=65534:65534",
                "--workdir=/workspace",
                "--env=HOME=/workspace",
                "--env=TMPDIR=/tmp",
                name,
                "/bin/sh",
                "-c",
                // This command is platform-owned; the submitted script is only sent over stdin.
                &format!("printf '%s' '{READY_MARKER}'; exec /usr/bin/timeout -s KILL 10 \"$@\""),
                "sandbox-entrypoint",
            ])
            .args(match language {
                Language::Python => &["python3", "-I", "-B", "-"][..],
                Language::JavaScript => &["node", "--jitless", "-"][..],
                Language::Shell => &["/bin/sh", "-s"][..],
            });
        command
    }

    async fn execute_in(&self, slot: &mut WorkspaceSlot, request: ScriptRequest) -> Value {
        if matches!(slot, WorkspaceSlot::Lost) {
            return json!({"status": "workspace_lost", "workspace_state": "lost"});
        }
        let (workspace, state) = if matches!(slot, WorkspaceSlot::New) {
            let Ok(capacity) = Arc::clone(&CAPACITY).try_acquire_owned() else {
                return json!({"status": "busy"});
            };
            *slot = WorkspaceSlot::Lost;
            let workspace = Workspace {
                sandbox: self.clone(),
                name: format!(
                    "workbench-script-{}",
                    ulid::Ulid::generate().to_string().to_lowercase()
                ),
                capacity: Some(capacity),
            };
            let created = tokio::time::timeout(
                Duration::from_secs(12),
                self.create_command(&workspace.name)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status(),
            )
            .await;
            if !matches!(created, Ok(Ok(status)) if status.success()) {
                return json!({"status": "unavailable", "workspace_state": "lost"});
            }
            (workspace, "new")
        } else {
            let WorkspaceSlot::Active(workspace) = std::mem::replace(slot, WorkspaceSlot::Lost)
            else {
                return json!({"status": "workspace_lost", "workspace_state": "lost"});
            };
            (workspace, "reused")
        };
        let (mut value, retain) = self.run_in(&workspace.name, request).await;
        if retain {
            *slot = WorkspaceSlot::Active(workspace);
        }
        value["workspace_state"] = json!(if retain { state } else { "lost" });
        value
    }

    async fn run_in(&self, name: &str, request: ScriptRequest) -> (Value, bool) {
        let mut command = self.exec_command(name, &request.language);
        let Ok(mut child) = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        else {
            return (json!({"status": "unavailable"}), false);
        };
        let execution = tokio::time::timeout(Duration::from_secs(18), async {
            let mut input = child.stdin.take().ok_or(())?;
            let stdout = child.stdout.take().ok_or(())?;
            let stderr = child.stderr.take().ok_or(())?;
            let send = async move {
                // A missing image or runtime can close stdin before the script is sent;
                // use the actual exit status to classify it.
                Ok::<_, ()>(input.write_all(request.source.as_bytes()).await.is_ok())
            };
            let (source_sent, (out, out_truncated), (err, err_truncated), status) = tokio::try_join!(
                send,
                bounded_output(stdout, MAX_OUTPUT + READY_MARKER.len()),
                bounded_output(stderr, MAX_OUTPUT),
                async { child.wait().await.map_err(|_| ()) },
            )?;
            Ok::<_, ()>((out, err, out_truncated || err_truncated, status.code(), source_sent))
        })
        .await;

        match execution {
            Ok(Ok((out, err, truncated, Some(code), source_sent))) => {
                let Some(out) = out.strip_prefix(READY_MARKER.as_bytes()) else {
                    // CLI errors (including missing TLS files) do not consistently use exit 125.
                    return (json!({"status": "unavailable"}), false);
                };
                match code {
                    124 | 137 => (json!({"status": "stopped", "exit_code": code}), false),
                    _ if !source_sent => (json!({"status": "unavailable"}), false),
                    _ => (
                        json!({
                            "status": if code == 0 { "completed" } else { "script_error" },
                            "exit_code": code, "stdout": sanitize(out), "stderr": sanitize(&err), "truncated": truncated,
                        }),
                        true,
                    ),
                }
            }
            other => {
                let _ = child.kill().await;
                (
                    json!({"status": if other.is_err() { "timeout" } else { "unavailable" }}),
                    false,
                )
            }
        }
    }
}

fn valid_address(address: &str) -> bool {
    address
        .strip_prefix("tcp://")
        .and_then(|host| reqwest::Url::parse(&format!("https://{host}")).ok())
        .is_some_and(|url| {
            url.host().is_some()
                && url.port().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
        })
}

fn valid_image(image: &str) -> bool {
    let tail = image.strip_prefix("sha256:").or_else(|| {
        let (repository, digest) = image.rsplit_once("@sha256:")?;
        (!repository.is_empty()
            && repository.len() <= 180
            && !repository.starts_with('-')
            && repository.bytes().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'/' | b':')
            }))
        .then_some(digest)
    });
    tail.is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    })
}

async fn bounded_output(
    mut pipe: impl AsyncRead + Unpin,
    limit: usize,
) -> Result<(Vec<u8>, bool), ()> {
    let mut buffer = [0; 4096];
    let mut output = Vec::new();
    let mut truncated = false;
    loop {
        let count = pipe.read(&mut buffer).await.map_err(|_| ())?;
        if count == 0 {
            break;
        }
        let take = count.min(limit - output.len());
        output.extend_from_slice(&buffer[..take]);
        truncated |= take != count;
    }
    Ok((output, truncated))
}

fn sanitize(output: &[u8]) -> String {
    let raw = String::from_utf8_lossy(output);
    let (redacted, changed) = redact_memory_secrets(&raw);
    if changed {
        redacted
    } else {
        raw.into_owned()
    }
}

type Authorization = Arc<dyn Fn() -> futures_util::future::BoxFuture<'static, bool> + Send + Sync>;

#[derive(Clone, Copy)]
pub(crate) enum RunKind {
    AgentOps,
    Device,
}

pub(crate) struct ScriptSandboxTool {
    sandbox: ScriptSandbox,
    workspace: Mutex<WorkspaceSlot>,
    authorized: Authorization,
    attempts: AtomicUsize,
    cancelled: Option<tokio::sync::watch::Receiver<bool>>,
    device_evidence: Option<(sqlx::PgPool, TenantScope, String)>,
}

impl ScriptSandboxTool {
    fn new(sandbox: ScriptSandbox, authorized: Authorization, prior_calls: usize) -> Self {
        Self {
            sandbox,
            workspace: Mutex::new(if prior_calls == 0 {
                WorkspaceSlot::New
            } else {
                WorkspaceSlot::Lost
            }),
            authorized,
            attempts: AtomicUsize::new(prior_calls),
            cancelled: None,
            device_evidence: None,
        }
    }

    pub(crate) fn with_cancel_signal(mut self, signal: tokio::sync::watch::Receiver<bool>) -> Self {
        self.cancelled = Some(signal);
        self
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled
            .as_ref()
            .is_some_and(|signal| *signal.borrow())
    }

    pub(crate) fn for_run(
        pool: &sqlx::PgPool,
        scope: &TenantScope,
        run_id: &str,
        user_id: &str,
        kind: RunKind,
        prior_calls: usize,
    ) -> Option<Self> {
        let sandbox = ScriptSandbox::from_env()?;
        let query = match kind {
            RunKind::AgentOps => "SELECT EXISTS(SELECT 1 FROM agent_runs
                WHERE tenant_id=$1 AND project_id=$2 AND id=$3 AND owner_user_id=$4
                  AND status='running' AND execution_mode='live' AND execution_deadline_at > clock_timestamp())",
            RunKind::Device => "SELECT EXISTS(
                SELECT 1 FROM device_agent_runs r JOIN device_control_leases l
                  ON l.id=r.control_lease_id AND l.tenant_id=r.tenant_id AND l.project_id=r.project_id
                  AND l.lease_epoch=r.control_lease_epoch AND l.holder_user_id=r.owner_user_id
                WHERE r.tenant_id=$1 AND r.project_id=$2 AND r.id=$3 AND r.owner_user_id=$4
                  AND r.status='running' AND r.cancel_requested_at IS NULL
                  AND r.execution_deadline_at > clock_timestamp()
                  AND l.purpose='test_execution' AND l.state='active' AND l.expires_at > clock_timestamp())",
        };
        let device_evidence = matches!(kind, RunKind::Device)
            .then(|| (pool.clone(), scope.clone(), run_id.to_owned()));
        let (pool, scope, run_id, user_id) = (
            pool.clone(),
            scope.clone(),
            run_id.to_owned(),
            user_id.to_owned(),
        );
        let authorized = Arc::new(move || {
            let (pool, scope, run_id, user_id) =
                (pool.clone(), scope.clone(), run_id.clone(), user_id.clone());
            Box::pin(async move {
                let tenant = scope.tenant_id.clone();
                let Some(project) = scope.project_id.clone() else {
                    return false;
                };
                run_in_tenant_tx(&pool, &scope, move |tx| {
                    Box::pin(async move {
                        AuthzService::authorize_user_in_project_tx(tx, &tenant, &project, &user_id)
                            .await?
                            .require_action(PermissionKey::TestRun)?;
                        Ok(sqlx::query_scalar(query)
                            .bind(tenant)
                            .bind(project)
                            .bind(run_id)
                            .bind(user_id)
                            .fetch_one(&mut **tx)
                            .await?)
                    })
                })
                .await
                .unwrap_or(false)
            }) as futures_util::future::BoxFuture<'static, bool>
        });
        let mut tool = Self::new(sandbox, authorized, prior_calls);
        tool.device_evidence = device_evidence;
        Some(tool)
    }

    async fn execute_script(&self, args: Value) -> Value {
        let Ok(request) = serde_json::from_value::<ScriptRequest>(args) else {
            return json!({"status": "invalid_arguments"});
        };
        if request.source.trim().is_empty()
            || request.source.len() > MAX_SOURCE
            || request.source.contains("{{CRED:")
            || redact_memory_secrets(&request.source).1
        {
            return json!({"status": "invalid_source"});
        }
        let attempt = self.attempts.fetch_add(1, Ordering::Relaxed);
        if attempt >= MAX_CALLS {
            return json!({"status": "budget_exhausted"});
        }
        let mut workspace = self.workspace.lock().await;
        if !(self.authorized)().await || self.is_cancelled() {
            *workspace = WorkspaceSlot::Lost;
            return json!({"status": "forbidden"});
        }
        let result = if let Some(mut cancelled) = self.cancelled.clone() {
            tokio::select! {
                biased;
                _ = cancelled.wait_for(|stopped| *stopped) => {
                    *workspace = WorkspaceSlot::Lost;
                    return json!({"status": "forbidden"});
                }
                result = self.sandbox.execute_in(&mut workspace, request) => result
            }
        } else {
            self.sandbox.execute_in(&mut workspace, request).await
        };
        if !(self.authorized)().await || self.is_cancelled() {
            *workspace = WorkspaceSlot::Lost;
            return json!({"status": "forbidden"});
        }
        if let Some((pool, scope, run_id)) = &self.device_evidence {
            let tenant = scope.tenant_id.clone();
            let project = scope.project_id.clone();
            let run = run_id.clone();
            // Record results from the actual executor without keeping scripts,
            // standard output, or anything supplied by the Agent as evidence.
            let receipt = json!([{
                "attempt": attempt + 1,
                "status": result["status"],
                "exit_code": result["exit_code"],
                "workspace_state": result["workspace_state"]
            }]);
            if let Err(error) = run_in_tenant_tx(pool, scope, move |tx| Box::pin(async move {
                sqlx::query(
                    "UPDATE device_agent_runs SET evidence_summary=jsonb_set(
                         evidence_summary,'{sandbox_calls}',
                         COALESCE(evidence_summary->'sandbox_calls','[]'::jsonb) || $4)
                     WHERE tenant_id=$1 AND project_id=$2 AND id=$3 AND status='running'
                       AND cancel_requested_at IS NULL AND execution_deadline_at>clock_timestamp()",
                ).bind(tenant).bind(project).bind(run).bind(receipt)
                    .execute(&mut **tx).await?;
                Ok(())
            })).await {
                tracing::warn!(%error, "could not record device sandbox receipt metadata");
            }
        }
        result
    }
}

pub(crate) fn count_script_calls(events: &[Event]) -> usize {
    events
        .iter()
        .filter_map(|event| event.llm_response.content.as_ref())
        .flat_map(|content| &content.parts)
        .filter(|part| matches!(part, Part::FunctionCall { name, .. } if name == TOOL_NAME))
        .count()
}

/// Keep the invocation/result linkage in the persisted checkpoint without retaining source or output.
/// The live ADK session still receives the full bounded result for its next model turn.
pub(crate) fn redact_script_events(events: &mut [Event]) {
    if count_script_calls(events) == 0 {
        return;
    }
    for event in events {
        // ADK's UI/debug snapshots duplicate the request history and function arguments.
        event.llm_request = None;
        event
            .provider_metadata
            .remove("gcp.vertex.agent.llm_request");
        event
            .provider_metadata
            .remove("gcp.vertex.agent.llm_response");
        if let Some(content) = &mut event.llm_response.content {
            for part in &mut content.parts {
                match part {
                    Part::FunctionCall { name, args, .. } if name == TOOL_NAME => {
                        *args = json!({"language": args["language"], "source": "[not persisted]"});
                    }
                    Part::FunctionResponse {
                        function_response, ..
                    } if function_response.name == TOOL_NAME => {
                        let response = &mut function_response.response;
                        *response = json!({"status": response["status"], "exit_code": response["exit_code"],
                            "workspace_state": response["workspace_state"]});
                    }
                    _ => {}
                }
            }
        }
    }
}

#[async_trait]
impl Tool for ScriptSandboxTool {
    fn name(&self) -> &str {
        TOOL_NAME
    }
    fn description(&self) -> &str {
        "为当前任务运行 Python、JavaScript 或 POSIX shell。首次使用自动创建隔离工作区 /workspace，后续调用复用其中的文件：可以先保存脚本，再运行、读取短错误、修改并重试。没有网络、宿主文件或项目仓库；不要包含凭据。若返回 workspace_lost，不要声称文件仍存在或重放先前操作。"
    }
    fn parameters_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object", "additionalProperties": false,
            "properties": {"language": {"type": "string", "enum": ["python", "javascript", "shell"]},
                           "source": {"type": "string", "maxLength": MAX_SOURCE}},
            "required": ["language", "source"],
        }))
    }
    async fn execute(&self, _: Arc<dyn ToolContext>, args: Value) -> adk_rust::Result<Value> {
        Ok(self.execute_script(args).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_rust::{
        agent::LlmAgentBuilder,
        runner::Runner,
        session::{CreateRequest, InMemorySessionService, SessionService},
        Content, Llm, LlmRequest, LlmResponse, LlmResponseStream, SessionId, UserId,
    };
    use futures_util::StreamExt;
    static LIVE_DOCKER_TEST: Mutex<()> = Mutex::const_new(());

    #[test]
    fn container_settings_are_fixed_and_script_is_never_an_argument() {
        let config = ScriptSandbox {
            endpoint: DockerEndpoint::RemoteTls {
                address: "tcp://sandbox.internal:2376".into(),
                tls_dir: "/tls".into(),
            },
            image: format!("example/runner@sha256:{}", "a".repeat(64)),
        };
        assert!(valid_address("tcp://sandbox.internal:2376") && valid_image(&config.image));
        assert!(
            !valid_address("unix:///var/run/docker.sock")
                && !valid_address("tcp://user@host:2376")
                && !valid_image("node:latest")
        );
        let command = config.create_command("test-runner");
        let args: Vec<_> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy())
            .collect();
        for expected in [
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "runsc",
            "--pull=never",
            "--entrypoint=/bin/sleep",
            "--tlsverify",
        ] {
            assert!(args.iter().any(|arg| arg == expected));
        }
        assert!(!args
            .iter()
            .any(|arg| arg.contains("docker.sock") || arg.starts_with("--mount")));
        let exec = config.exec_command("test-runner", &Language::JavaScript);
        let args: Vec<_> = exec.as_std().get_args().collect();
        assert!(args.contains(&std::ffi::OsStr::new("--user=65534:65534")));
        assert!(args.contains(&std::ffi::OsStr::new("--workdir=/workspace")));
        assert_eq!(&args[args.len() - 3..], ["node", "--jitless", "-"]);
    }

    #[cfg(feature = "local-script-sandbox")]
    #[test]
    fn local_mode_uses_fixed_socket_and_isolated_runtime_options() {
        let sandbox = ScriptSandbox {
            endpoint: DockerEndpoint::LocalSocket,
            image: format!("sha256:{}", "a".repeat(64)),
        };
        let command = sandbox.create_command("test-runner");
        let args: Vec<_> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy())
            .collect();
        assert_eq!(&args[..2], ["--host", "unix:///run/workbench/docker.sock"]);
        assert!(args.windows(2).any(|pair| pair == ["--runtime", "runc"]));
        assert!(args.iter().any(|arg| arg == "--network=none"));
        assert!(!args.iter().any(|arg| arg == "--tlsverify"
            || arg.contains("--mount")
            || arg.contains("--volume")));
    }

    #[tokio::test]
    async fn output_collection_drains_without_retaining_unbounded_data() {
        let payload = vec![b'x'; MAX_OUTPUT + 5];
        let (out, truncated) = bounded_output(payload.as_slice(), MAX_OUTPUT)
            .await
            .unwrap();
        assert_eq!(out.len(), MAX_OUTPUT);
        assert!(truncated);
    }

    #[tokio::test]
    async fn policy_denies_before_launch_and_limits_attempts() {
        let config = ScriptSandbox {
            endpoint: DockerEndpoint::RemoteTls {
                address: "tcp://sandbox.invalid:2376".into(),
                tls_dir: "/not-present".into(),
            },
            image: format!("sha256:{}", "a".repeat(64)),
        };
        let tool =
            ScriptSandboxTool::new(config.clone(), Arc::new(|| Box::pin(async { false })), 0);
        let request = json!({"language": "python", "source": "print(42)"});
        assert_eq!(
            tool.execute_script(request.clone()).await["status"],
            "forbidden"
        );
        assert_eq!(
            tool.execute_script(json!({"language":"python", "source":"print(42)", "mount":"/"}))
                .await["status"],
            "invalid_arguments",
        );
        assert_eq!(
            tool.execute_script(
                json!({"language":"python", "source":"print('{{CRED:id:password}}')"})
            )
            .await["status"],
            "invalid_source",
        );
        let exhausted =
            ScriptSandboxTool::new(config.clone(), Arc::new(|| unreachable!()), MAX_CALLS);
        assert_eq!(
            exhausted.execute_script(request.clone()).await["status"],
            "budget_exhausted"
        );
        let resumed = ScriptSandboxTool::new(config, Arc::new(|| Box::pin(async { true })), 1);
        assert_eq!(
            resumed.execute_script(request).await["status"],
            "workspace_lost"
        );
    }

    struct ScriptChoosingModel;

    #[async_trait]
    impl Llm for ScriptChoosingModel {
        fn name(&self) -> &str {
            "script-test"
        }

        async fn generate_content(
            &self,
            req: LlmRequest,
            _: bool,
        ) -> adk_rust::Result<LlmResponseStream> {
            let results = req
                .contents
                .iter()
                .flat_map(|message| &message.parts)
                .filter_map(|part| match part {
                    Part::FunctionResponse {
                        function_response, ..
                    } if function_response.name == TOOL_NAME => Some(&function_response.response),
                    _ => None,
                })
                .collect::<Vec<_>>();
            let source = match results.as_slice() {
                [] => Some("require('fs').writeFileSync('task.js', 'console.log(6 * value)')"),
                [written] => {
                    assert_eq!(written["status"], "completed", "{written}");
                    assert_eq!(written["workspace_state"], "new");
                    Some("require('./task.js')")
                }
                [_, failed] => {
                    assert_eq!(failed["status"], "script_error", "{failed}");
                    assert_eq!(failed["workspace_state"], "reused");
                    assert!(failed["stderr"]
                        .as_str()
                        .unwrap()
                        .contains("value is not defined"));
                    Some("const fs = require('fs'); const source = fs.readFileSync('task.js', 'utf8'); fs.writeFileSync('task.js', source.replace('value', '7')); require('./task.js')")
                }
                [_, _, repaired] => {
                    assert_eq!(repaired["status"], "completed", "{repaired}");
                    assert_eq!(repaired["workspace_state"], "reused");
                    assert_eq!(repaired["stdout"], "42\n");
                    None
                }
                _ => panic!("unexpected number of tool results"),
            };
            let mut content = Content::new("model");
            if let Some(source) = source {
                content.parts.push(Part::FunctionCall {
                    name: TOOL_NAME.into(),
                    args: json!({"language":"javascript", "source":source}),
                    id: Some(format!("script_call_{}", results.len() + 1)),
                    thought_signature: None,
                });
            } else {
                content = content.with_text("computed 42");
            }
            Ok(Box::pin(futures_util::stream::iter([Ok(
                LlmResponse::new(content),
            )])))
        }
    }

    fn local_docker_fixture() -> ScriptSandbox {
        ScriptSandbox {
            endpoint: DockerEndpoint::LocalContext(
                std::env::var("WORKBENCH_TEST_SANDBOX_DOCKER_CONTEXT").unwrap(),
            ),
            image: std::env::var("WORKBENCH_TEST_SANDBOX_IMAGE").unwrap(),
        }
    }

    fn active_workspace_name(slot: &WorkspaceSlot) -> &str {
        let WorkspaceSlot::Active(workspace) = slot else {
            panic!("expected an active script workspace");
        };
        &workspace.name
    }

    async fn assert_workspace_removed(config: &ScriptSandbox, name: &str) {
        let filter = format!("name=^/{name}$");
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let listed = config
                    .docker()
                    .args(["container", "ls", "--all", "--quiet", "--filter", &filter])
                    .output()
                    .await
                    .unwrap();
                assert!(listed.status.success(), "Docker workspace lookup failed");
                if listed.stdout.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("script workspace was not removed");
    }

    async fn run_sandbox_fixture(
        config: ScriptSandbox,
        model: Arc<dyn Llm>,
        prompt: &str,
    ) -> Vec<Event> {
        let tool = Arc::new(ScriptSandboxTool::new(
            config.clone(),
            Arc::new(|| Box::pin(async { true })),
            0,
        ));
        let agent = LlmAgentBuilder::new("script_fixture")
            .model(model)
            .tool(Arc::clone(&tool) as Arc<dyn Tool>)
            .max_iterations(8)
            .build()
            .unwrap();
        let service = Arc::new(InMemorySessionService::new());
        service
            .create(CreateRequest {
                app_name: "sandbox-fixture".into(),
                user_id: "tester".into(),
                session_id: Some("fixture".into()),
                state: Default::default(),
            })
            .await
            .unwrap();
        let runner = Runner::builder()
            .app_name("sandbox-fixture")
            .agent(Arc::new(agent))
            .session_service(service)
            .build()
            .unwrap();
        let mut stream = runner
            .run(
                UserId::try_from("tester").unwrap(),
                SessionId::try_from("fixture").unwrap(),
                Content::new("user").with_text(prompt),
            )
            .await
            .unwrap();
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event.unwrap());
        }
        let name = active_workspace_name(&*tool.workspace.lock().await).to_owned();
        drop(stream);
        drop(runner);
        drop(tool);
        assert_workspace_removed(&config, &name).await;
        events
    }

    #[tokio::test]
    #[ignore = "needs a configured live text model, local Docker and the dedicated fixture image"]
    async fn live_model_debugs_script_in_shared_workspace() {
        let _test = LIVE_DOCKER_TEST.lock().await;
        let cfg = crate::config::AppConfig::from_env()
            .ok()
            .and_then(|cfg| cfg.resolve_llm_live().ok().flatten())
            .expect("configure a live model for the sandbox test");
        let llm = crate::modules::agent_ops::compaction::build_adk_llm_for_provider(
            Some("openai_compatible"),
            &cfg.base_url,
            Some(&cfg.api_key),
            &cfg.model,
        )
        .expect("initialize the live model");
        // The synthetic result only exists in a sandbox file until the repaired script reads it.
        let events = tokio::time::timeout(
            Duration::from_secs(90),
            run_sandbox_fixture(
                local_docker_fixture(),
                llm,
                "请验证一个跨多轮的脚本工作区。用第一次工具调用生成四个 10 至 99 的随机整数，\
                 只把它们以 ASCII 格式 SAMPLE:NN-NN-NN-NN 写入 sample.txt，不要打印。\
                 同一次调用写一份读取 sample.txt 的脚本，但刻意在文件名中留下拼写错误\
                 （用 sampl.txt），并运行它让它失败。等待工具返回错误后，下一次调用必须\
                 读取并修复同一份脚本，再运行它打印实际的样本行。不要重建 sample.txt。\
                 最后只回答修复后的脚本实际打印的一行。",
            ),
        )
        .await
        .expect("live model did not finish in time");
        let mut value = None;
        let mut found_answer = false;
        let mut saw_error = false;
        let mut statuses = Vec::new();
        for event in &events {
            if event.llm_response.error_message.is_some() {
                panic!("live model reported an error");
            }
            if let Some(content) = &event.llm_response.content {
                for part in &content.parts {
                    if let Part::FunctionResponse {
                        function_response, ..
                    } = part
                    {
                        if function_response.name != TOOL_NAME {
                            continue;
                        }
                        let response = &function_response.response;
                        statuses.push((
                            response["status"].as_str(),
                            response["workspace_state"].as_str(),
                        ));
                        if response["status"] == "script_error" {
                            assert!(!response["stderr"].as_str().unwrap_or("").is_empty());
                            saw_error = true;
                        }
                        if response["status"] != "completed"
                            || response["workspace_state"] != "reused"
                        {
                            continue;
                        }
                        let stdout = response["stdout"].as_str().unwrap_or("");
                        let Some(numbers) = stdout
                            .lines()
                            .find_map(|line| line.trim().strip_prefix("SAMPLE:").map(str::trim))
                        else {
                            continue;
                        };
                        let fields = numbers.split('-').collect::<Vec<_>>();
                        assert!(
                            fields.len() == 4
                                && fields.iter().all(|s| s.len() == 2
                                    && s.parse::<u8>().is_ok_and(|n| (10..=99).contains(&n))),
                            "sandbox did not return the agreed synthetic result format"
                        );
                        value = Some(numbers);
                    }
                    if let (Some(value), Some(text)) = (value, part.text()) {
                        found_answer |= text.contains(value);
                    }
                }
            }
        }
        assert!(count_script_calls(&events) >= 2 && saw_error);
        assert!(
            found_answer,
            "the live model did not return the script result (observed sample: {}, tool states: {statuses:?})",
            value.is_some()
        );
    }

    #[tokio::test]
    #[ignore = "needs local Docker and the dedicated fixture image"]
    async fn executes_script_in_local_docker_fixture() {
        let _test = LIVE_DOCKER_TEST.lock().await;
        let conf = local_docker_fixture();
        let mut events = run_sandbox_fixture(
            conf.clone(),
            Arc::new(ScriptChoosingModel),
            "Write and debug a script to compute 6 × 7.",
        )
        .await;
        assert!(events.iter().any(|e| {
            e.llm_response
                .content
                .as_ref()
                .is_some_and(|c| c.parts.iter().any(|p| p.text() == Some("computed 42")))
        }));
        assert_eq!(count_script_calls(&events), 3);
        redact_script_events(&mut events);
        let history = serde_json::to_string(&events).unwrap();
        assert!(!history.contains("console.log") && !history.contains("stdout"));
        assert!(!history.contains("value is not defined"));

        let mut workspace = WorkspaceSlot::New;
        let isolation = conf.execute_in(&mut workspace, ScriptRequest {
            language: Language::Python,
            source: "import os, socket\nassert os.getuid() != 0\nassert not any(name.startswith('eth') for _, name in socket.if_nameindex())\nassert len(open('/proc/net/route').read().splitlines()) == 1\nassert not os.path.exists('/var/run/docker.sock')\nassert not os.path.exists('/app')\nassert 'LLM_API_KEY' not in os.environ\nassert not os.path.exists('task.js')\nopen('fixture.txt', 'w').write('same workspace')\ntry:\n    open('/home/node/readonly', 'w')\nexcept OSError:\n    print('isolated')\n".into(),
        }).await;
        assert_eq!(isolation["stdout"], "isolated\n", "{isolation}");
        assert_eq!(isolation["workspace_state"], "new");
        let output = conf
            .execute_in(&mut workspace, ScriptRequest {
                language: Language::Shell,
                source: "test \"$(cat fixture.txt)\" = 'same workspace' || exit 1; yes result | head -c 10000".into(),
            })
            .await;
        assert_eq!(output["status"], "completed", "{output}");
        assert_eq!(output["workspace_state"], "reused");
        assert_eq!(output["stdout"].as_str().unwrap().len(), MAX_OUTPUT);
        assert_eq!(output["truncated"], true);
        let name = active_workspace_name(&workspace).to_owned();
        let timed = conf
            .execute_in(
                &mut workspace,
                ScriptRequest {
                    language: Language::Python,
                    source: "import time\ntime.sleep(30)\n".into(),
                },
            )
            .await;
        assert_eq!(timed["status"], "stopped", "{timed}");
        assert_eq!(timed["workspace_state"], "lost");
        assert_eq!(
            conf.execute_in(
                &mut workspace,
                ScriptRequest {
                    language: Language::Python,
                    source: "print('unexpected restart')".into(),
                }
            )
            .await["status"],
            "workspace_lost"
        );
        assert_workspace_removed(&conf, &name).await;
    }
}
