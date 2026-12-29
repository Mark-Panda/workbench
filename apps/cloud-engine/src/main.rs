use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use shared_protocol::RunStatus;
use tokio::net::TcpListener;
use tracing::{info, warn};
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::prelude::*;
use tracing_subscriber::EnvFilter;

use cloud_engine::config::AppConfig;
use cloud_engine::infra::db::{connect_pool, run_migrations, verify_non_privileged_app_role};
use cloud_engine::infra::events::EventBus;
use cloud_engine::infra::mail::InMemoryMailDelivery;
use cloud_engine::infra::seed::run_idempotent_dev_seed;
use cloud_engine::infra::storage::ObjectStorage;
use cloud_engine::modules::agent_ops::reconciliation::mark_expired_agent_runs;
use cloud_engine::modules::requirements::feishu_live::FeishuAuthClient;
use cloud_engine::modules::requirements::llm_live::LiveCloudDraftAgent;
use cloud_engine::modules::test_runs::executor::PlaywrightWebExecutor;
use cloud_engine::modules::test_runs::service::StepDispatchResult;
use cloud_engine::modules::tunnel::{build_tunnel_router, TunnelGatewayState};
use cloud_engine::{build_api_router, AppState};

#[derive(Debug, Parser)]
#[command(name = "cloud-engine", about = "AI Workbench 云端单二进制三角色服务")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ServiceRole {
    ApiOrchestrator,
    AsyncWorker,
    TunnelGateway,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// 启动指定云端角色进程（api-orchestrator | async-worker | tunnel-gateway）
    Serve {
        #[arg(long, value_enum)]
        role: ServiceRole,
    },
    /// 以迁移连接执行 PostgreSQL 16+ 结构迁移，并校验应用角色无特权
    Migrate,
    /// 幂等写入 P0 本地开发样例（含 MinIO 私有桶与样例证据对象）
    Seed,
    /// MinIO 持久卷冒烟：支持写入/读回两阶段，便于验证重建 MinIO 容器后数据不丢失
    SmokeStorage {
        #[arg(long, default_value = "write-and-read")]
        mode: String,
        #[arg(
            long,
            default_value = "tenants/ten_pilot/artifacts/smoke/p0_01_persistence.txt"
        )]
        key: String,
        #[arg(long, default_value = "ai-workbench-p0-01-minio-persistence-ok")]
        expected: String,
    },
    /// 探测当前环境配置的真实外部连接（飞书与云端模型，仅合成样本与只读信息，不输出任何密钥）
    ProbeIntegrations,
    /// 使用固定黄金用例集评估用例修改 Agent（仅生成提案，不写业务数据）
    EvalCaseEditAgent,
}

#[tokio::main]
async fn main() -> Result<()> {
    // 使用 ring provider 避免 slim 容器引入 cmake/nasm 依赖，确保 tokio-tungstenite TLS 握手稳定
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cli = Cli::parse();
    use adk_rust::telemetry::config::{set_capture_content, CaptureContent};
    use adk_rust::telemetry::{build_otlp_layer, shutdown_telemetry};
    set_capture_content(CaptureContent::NoContent);
    let endpoint = std::env::var("WORKBENCH_ADK_OTLP_ENDPOINT")
        .ok()
        .filter(|url| !url.trim().is_empty());
    let otlp = match (&cli.command, endpoint) {
        (Command::Serve { role }, Some(endpoint)) => {
            let service = match role {
                ServiceRole::ApiOrchestrator => "workbench-api-orchestrator",
                ServiceRole::AsyncWorker => "workbench-async-worker",
                ServiceRole::TunnelGateway => "workbench-tunnel-gateway",
            };
            let layer = build_otlp_layer(service, &endpoint)
                .map_err(|_| anyhow::anyhow!("无法初始化 ADK OTLP 导出器"))?;
            Some(layer.with_filter(filter_fn(|metadata| {
                metadata.is_span()
                    && metadata.target().starts_with("adk_telemetry::")
                    && matches!(
                        metadata.name(),
                        "agent.run" | "gen_ai.generate" | "tool.execute"
                    )
            })))
        }
        _ => None,
    };
    tracing_subscriber::registry()
        .with(otlp)
        .with(
            tracing_subscriber::fmt::layer().with_filter(
                EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| EnvFilter::new("cloud_engine=info,tower_http=info")),
            ),
        )
        .init();
    let result = run(cli).await;
    shutdown_telemetry();
    result
}

async fn run(cli: Cli) -> Result<()> {
    let config = AppConfig::from_env()?;

    match cli.command {
        Command::Migrate => {
            let admin_pool = connect_pool(&config.database_admin_url, 4).await?;
            run_migrations(&admin_pool).await?;
            let app_pool = connect_pool(&config.database_url, 2).await?;
            verify_non_privileged_app_role(&app_pool).await?;
            info!("migrations applied and non-privileged workbench_app role verified");
        }
        Command::Seed => {
            let admin_pool = connect_pool(&config.database_admin_url, 4).await?;
            let storage = ObjectStorage::from_config(&config);
            run_idempotent_dev_seed(&admin_pool, &storage).await?;
            info!(bucket = %storage.bucket(), "idempotent local dev seed completed");
        }
        Command::SmokeStorage {
            mode,
            key,
            expected,
        } => {
            let storage = ObjectStorage::from_config(&config);
            storage.ensure_private_bucket().await?;
            match mode.as_str() {
                "write-and-read" => {
                    storage
                        .put_object(&key, expected.as_bytes().to_vec(), "text/plain")
                        .await?;
                    let got = storage
                        .get_object(&key, None, None)
                        .await
                        .map_err(|e| anyhow::anyhow!("read back failed: {e}"))?;
                    if got.bytes != expected.as_bytes() {
                        bail!("smoke storage payload mismatch after write");
                    }
                    info!(bucket = %storage.bucket(), key = %key, "minio smoke write-and-read passed");
                }
                "read-only" => {
                    let got = storage
                        .get_object(&key, None, None)
                        .await
                        .map_err(|e| anyhow::anyhow!("read back after recreate failed: {e}"))?;
                    if got.bytes != expected.as_bytes() {
                        bail!("smoke storage payload mismatch after container recreate");
                    }
                    info!(bucket = %storage.bucket(), key = %key, "minio smoke read-only persistence passed");
                }
                other => bail!("unsupported smoke-storage mode '{other}'"),
            }
        }
        Command::ProbeIntegrations => {
            let mut all_ok = true;
            let feishu_summary = match config.resolve_feishu_live()? {
                Some(live_cfg) => {
                    let auth = FeishuAuthClient::new(&live_cfg)
                        .map_err(|_| anyhow::anyhow!("failed to build feishu auth client"))?;
                    let probe = auth.probe_connection().await;
                    if !probe.ok {
                        all_ok = false;
                    }
                    serde_json::json!({
                        "mode": "live",
                        "ok": probe.ok,
                        "bot_name": probe.bot_name,
                        "bot_open_id": probe.bot_open_id,
                        "detail": probe.detail,
                    })
                }
                None => serde_json::json!({
                    "mode": "stub",
                    "ok": true,
                    "detail": "feishu live credentials not enabled"
                }),
            };

            let llm_summary = match config.resolve_llm_live()? {
                Some(live_cfg) => {
                    let agent = LiveCloudDraftAgent::new(&live_cfg)
                        .map_err(|_| anyhow::anyhow!("failed to build cloud llm client"))?;
                    let probe = agent.probe_connection().await;
                    if !probe.ok {
                        all_ok = false;
                    }
                    serde_json::json!({
                        "mode": "live",
                        "ok": probe.ok,
                        "configured_model": probe.configured_model,
                        "response_model": probe.response_model,
                        "detail": probe.detail,
                    })
                }
                None => serde_json::json!({
                    "mode": "stub",
                    "ok": true,
                    "detail": "llm live credentials not enabled"
                }),
            };

            let report = serde_json::json!({
                "feishu": feishu_summary,
                "llm": llm_summary,
            });
            println!("{}", serde_json::to_string_pretty(&report)?);
            if !all_ok {
                bail!("one or more configured live integrations failed probe");
            }
        }
        Command::EvalCaseEditAgent => {
            use cloud_engine::modules::requirements::case_edit_agent::{
                CaseEditAgent, LiveCaseEditAgent, StubCaseEditAgent,
            };
            use cloud_engine::modules::requirements::case_edit_eval::evaluate_case_edit_agent;
            let agent: Arc<dyn CaseEditAgent> = match config.resolve_llm_live()? {
                Some(live_cfg) => Arc::new(
                    LiveCaseEditAgent::new(&live_cfg)
                        .map_err(|_| anyhow::anyhow!("failed to build live case edit agent"))?,
                ),
                None => Arc::new(StubCaseEditAgent),
            };
            let summary = evaluate_case_edit_agent(agent.as_ref(), None, None)
                .await
                .map_err(|e| anyhow::anyhow!("case edit agent evaluation failed: {e}"))?;
            println!("{}", serde_json::to_string_pretty(&summary)?);
            if summary.passed < summary.total {
                bail!("case edit agent golden evaluation did not pass all cases");
            }
        }
        Command::Serve { role } => match role {
            ServiceRole::ApiOrchestrator => {
                let pool = connect_pool(&config.database_url, 16).await?;
                verify_non_privileged_app_role(&pool).await?;
                let storage = ObjectStorage::from_config(&config);
                storage.ensure_private_bucket().await?;
                let events = EventBus::connect(&config.redis_url).await;
                let mail = Arc::new(InMemoryMailDelivery::new());
                let state = AppState::new(config.clone(), pool, storage, events, mail);
                let feishu_mode = state.feishu_connector_mode;
                let llm_mode = state.llm_connector_mode;
                if feishu_mode == "live" {
                    cloud_engine::modules::feishu_bot::ws_longconn::spawn_feishu_longconn_supervisor(
                        state.feishu_bot.clone(),
                    );
                }
                state.device_agent.spawn_dispatcher();
                let router = build_api_router(state);

                let listener = TcpListener::bind(config.api_bind_addr)
                    .await
                    .with_context(|| format!("failed binding {}", config.api_bind_addr))?;
                info!(
                    addr = %config.api_bind_addr,
                    role = "api-orchestrator",
                    feishu_connector = feishu_mode,
                    llm_connector = llm_mode,
                    "listening"
                );
                axum::serve(listener, router)
                    .with_graceful_shutdown(shutdown_signal())
                    .await?;
            }
            ServiceRole::AsyncWorker => {
                let pool = connect_pool(&config.database_url, 8).await?;
                verify_non_privileged_app_role(&pool).await?;
                let storage = ObjectStorage::from_config(&config);
                storage.ensure_private_bucket().await?;
                let events = EventBus::connect(&config.redis_url).await;
                let mail = Arc::new(InMemoryMailDelivery::new());
                let state = AppState::new(config.clone(), pool, storage, events.clone(), mail);
                let executor = PlaywrightWebExecutor::from_workspace_root();
                let worker_id = format!("worker_{}", ulid::Ulid::generate());
                let pilot_tenant = std::env::var("WORKBENCH_PILOT_TENANT_ID")
                    .unwrap_or_else(|_| "ten_pilot".to_string());
                let pilot_project = std::env::var("WORKBENCH_PILOT_PROJECT_ID")
                    .unwrap_or_else(|_| "prj_web_pilot".to_string());
                let pilot_target_url = std::env::var("WORKBENCH_PILOT_TARGET_URL").ok();

                info!(
                    role = "async-worker",
                    worker_id = %worker_id,
                    redis_ready = events.ping_redis().await,
                    "async-worker started"
                );
                let mut interval = tokio::time::interval(Duration::from_secs(1));
                tokio::select! {
                    _ = shutdown_signal() => {
                        info!(role = "async-worker", worker_id = %worker_id, "graceful shutdown requested");
                    }
                    _ = async {
                        let mut imports = tokio::time::interval(Duration::from_secs(2));
                        imports.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                        loop {
                            imports.tick().await;
                            if let Err(error) = state.requirements.process_import_job().await {
                                warn!(%error, "requirement import job sweep failed");
                            }
                        }
                    } => {}
                    _ = async {
                        let mut reconcile = tokio::time::interval(Duration::from_secs(15));
                        loop {
                            reconcile.tick().await;
                            if let Err(error) = mark_expired_agent_runs(&state.pool, &pilot_tenant, &pilot_project).await {
                                warn!(%error, "Agent run reconciliation sweep failed");
                            }
                        }
                    } => {}
                    _ = async {
                        loop {
                            interval.tick().await;
                            let _ = state.test_runs.process_timeouts(&pilot_tenant, &pilot_project).await;
                            if let Some(ref target_url) = pilot_target_url {
                                while let Ok(Some(claimed)) = state.test_runs.worker_claim_run(
                                    &pilot_tenant,
                                    &pilot_project,
                                    None,
                                    &worker_id,
                                    "web-slot-default",
                                    chrono::Duration::seconds(120),
                                ).await {
                                    loop {
                                        match state.test_runs.worker_execute_next_step(
                                            &claimed,
                                            &executor,
                                            target_url,
                                        ).await {
                                            Ok(StepDispatchResult::StepCompleted {
                                                run_status: RunStatus::Running,
                                                ..
                                            }) => continue,
                                            Ok(_) => break,
                                            Err(err) => {
                                                warn!(
                                                    run_id = %claimed.run_id,
                                                    error = %err,
                                                    "async-worker step dispatch failed"
                                                );
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } => {}
                }
            }
            ServiceRole::TunnelGateway => {
                let pool = connect_pool(&config.database_url, 12).await?;
                verify_non_privileged_app_role(&pool).await?;
                let storage = ObjectStorage::from_config(&config);
                let events = EventBus::connect(&config.redis_url).await;
                let mail = Arc::new(InMemoryMailDelivery::new());
                let app_state = AppState::new(config.clone(), pool, storage, events, mail);
                let gateway_state = TunnelGatewayState::new(app_state);
                let router = build_tunnel_router(gateway_state);

                let listener = TcpListener::bind(config.tunnel_bind_addr)
                    .await
                    .with_context(|| format!("failed binding {}", config.tunnel_bind_addr))?;
                info!(addr = %config.tunnel_bind_addr, role = "tunnel-gateway", "listening");
                axum::serve(listener, router)
                    .with_graceful_shutdown(shutdown_signal())
                    .await?;
            }
        },
    }

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}
