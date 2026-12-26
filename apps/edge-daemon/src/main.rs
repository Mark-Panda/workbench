use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use edge_runtime::mobile_driver::HardwareDeviceExecutor;
use edge_runtime::tunnel_client::{run_edge_tunnel_session, EdgeTunnelConfig};
use tokio::sync::watch;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "edge-daemon",
    about = "AI Workbench 无头边缘守护进程（共用 crates/edge-runtime，零本地 AI）"
)]
struct Cli {
    /// tunnel-gateway WebSocket 地址（例如 ws://127.0.0.1:18081）
    #[arg(
        long,
        env = "WORKBENCH_TUNNEL_URL",
        default_value = "ws://127.0.0.1:18081"
    )]
    gateway_url: String,
    /// api-orchestrator HTTP 地址（用于连接成功后自动上报本地真机库存快照）
    #[arg(
        long,
        env = "WORKBENCH_API_URL",
        default_value = "http://127.0.0.1:18080"
    )]
    api_url: String,
    /// 云端签发的边缘节点配对令牌（建议通过环境变量或凭据文件注入，严禁记入日志）
    #[arg(long, env = "WORKBENCH_EDGE_TOKEN")]
    edge_token: String,
    /// 节点主机名
    #[arg(long, env = "HOSTNAME", default_value = "edge-daemon-node")]
    hostname: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    edge_runtime::init_tls_crypto_provider();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("edge_daemon=info,edge_runtime=info")),
        )
        .init();

    let cli = Cli::parse();
    let executor = Arc::new(HardwareDeviceExecutor::default());
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        let _ = shutdown_tx.send(true);
    });

    let mut resume_seq: Option<u64> = None;
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        let cfg = EdgeTunnelConfig {
            gateway_ws_url: cli.gateway_url.clone(),
            edge_token: cli.edge_token.clone(),
            hostname: cli.hostname.clone(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            resume_from_cloud_seq: resume_seq,
            api_base_url: Some(cli.api_url.clone()),
        };
        info!(gateway = %cfg.gateway_ws_url, hostname = %cfg.hostname, "connecting edge-daemon to tunnel-gateway");
        match run_edge_tunnel_session(cfg, executor.clone(), shutdown_rx.clone()).await {
            Ok(summary) => {
                if summary.last_acked_seq > 0 {
                    resume_seq = Some(summary.last_acked_seq);
                }
                if let Some(reason) = summary.revoked_reason {
                    warn!(reason = %reason, "edge-daemon token revoked; stopping reconnect loop");
                    break;
                }
                if *shutdown_rx.borrow() {
                    break;
                }
                warn!("edge tunnel disconnected; reconnecting in 2s");
            }
            Err(err) => {
                if *shutdown_rx.borrow() {
                    break;
                }
                warn!(error = %err, "edge tunnel error; retrying in 2s");
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    Ok(())
}
