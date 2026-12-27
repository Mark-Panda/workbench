pub mod coding_cli;
pub mod credentials;
pub mod discovery;
pub mod doctor;
pub mod host_pc_driver;
pub mod mobile_driver;
pub mod perception;
pub mod privacy_gate;
pub mod runtime;
pub mod sleep_guard;
pub mod tunnel_client;
pub mod webrtc_streamer;
pub mod workspace_sandbox;

pub use runtime::EdgeRuntime;

/// 当同一进程同时链接 `reqwest` (`aws-lc-rs`) 与 `webrtc-dtls` (`ring`) 时，
/// 提前安装全局默认 `ring` `CryptoProvider`，避免 DTLS 握手初始化报错。
#[allow(deprecated)]
pub fn init_tls_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}
