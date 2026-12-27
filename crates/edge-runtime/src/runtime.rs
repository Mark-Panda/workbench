use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use shared_protocol::{
    AuthorizedCodeWorkspace, DependencyHealthItem, DevicePrivacyHygienePolicy, EdgeRevokeResult,
    LocalDeviceSummary, TunnelRuntimeMetrics,
};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::credentials::{CredentialStore, OsKeychainStore};
use crate::discovery::HardwareDiscovery;
use crate::doctor::run_environment_doctor;
use crate::mobile_driver::HardwareDeviceExecutor;
use crate::sleep_guard::SleepInhibitor;
use crate::tunnel_client::{run_edge_tunnel_session, EdgeTunnelConfig};
use crate::workspace_sandbox::validate_and_register_workspace;

const ACCESS_TOKEN_KEY: &str = "session_access_token";
const EDGE_AGENT_TOKEN_KEY: &str = "edge_agent_token";
const DEFAULT_CREDENTIAL_NAMESPACE: &str = "local-docker";

fn scoped_credential_key(namespace: &str, base: &str) -> String {
    let trimmed = namespace.trim();
    if trimmed.is_empty() || trimmed == DEFAULT_CREDENTIAL_NAMESPACE {
        base.to_string()
    } else {
        format!("{trimmed}:{base}")
    }
}

/// 桌面端与无头边缘守护进程共享的零 AI 边缘运行时内核（04 专册 §2.1）。
#[derive(Clone)]
pub struct EdgeRuntime {
    credentials: Arc<dyn CredentialStore>,
    credential_namespace: Arc<Mutex<String>>,
    discovery: Arc<Mutex<HardwareDiscovery>>,
    sleep_guard: Arc<Mutex<SleepInhibitor>>,
    authorized_workspaces: Arc<Mutex<Vec<AuthorizedCodeWorkspace>>>,
    gateway_endpoint: Arc<Mutex<Option<String>>>,
    tunnel_live_state: Arc<Mutex<String>>,
    tunnel_shutdown: Arc<Mutex<Option<watch::Sender<bool>>>>,
}

impl Default for EdgeRuntime {
    fn default() -> Self {
        Self::new_with_os_keychain()
    }
}

impl EdgeRuntime {
    pub fn new_with_os_keychain() -> Self {
        Self::new_with_store(Arc::new(OsKeychainStore::new()))
    }

    pub fn new_with_store(credentials: Arc<dyn CredentialStore>) -> Self {
        Self {
            credentials,
            credential_namespace: Arc::new(Mutex::new(DEFAULT_CREDENTIAL_NAMESPACE.to_string())),
            discovery: Arc::new(Mutex::new(HardwareDiscovery::default())),
            sleep_guard: Arc::new(Mutex::new(SleepInhibitor::default())),
            authorized_workspaces: Arc::new(Mutex::new(Vec::new())),
            gateway_endpoint: Arc::new(Mutex::new(None)),
            tunnel_live_state: Arc::new(Mutex::new("standby".to_string())),
            tunnel_shutdown: Arc::new(Mutex::new(None)),
        }
    }

    /// 切换桌面端当前云端环境对应的凭据隔离命名空间，确保不同云端环境的 JWT / Edge Token 严格隔离、绝不跨环境混用。
    pub fn set_credential_namespace(&self, namespace: &str) {
        let normalized = namespace.trim();
        let target = if normalized.is_empty() {
            DEFAULT_CREDENTIAL_NAMESPACE.to_string()
        } else {
            normalized.to_string()
        };
        if let Ok(mut ns) = self.credential_namespace.lock() {
            *ns = target;
        }
    }

    /// 清理指定云端环境命名空间下的全部本机凭据（用于删除自定义云端环境配置）。
    pub fn clear_namespace_credentials(&self, namespace: &str) {
        let access_key = scoped_credential_key(namespace, ACCESS_TOKEN_KEY);
        let edge_key = scoped_credential_key(namespace, EDGE_AGENT_TOKEN_KEY);
        let _ = self.credentials.set_secret(&access_key, None);
        let _ = self.credentials.set_secret(&edge_key, None);
    }

    fn current_scoped_key(&self, base: &str) -> String {
        let ns = self
            .credential_namespace
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| DEFAULT_CREDENTIAL_NAMESPACE.to_string());
        scoped_credential_key(&ns, base)
    }

    pub fn set_gateway_endpoint(&self, endpoint: Option<String>) {
        if let Ok(mut g) = self.gateway_endpoint.lock() {
            *g = endpoint;
        }
    }

    /// 停止桌面端内置反向隧道连接（解绑/吊销或切换令牌时调用）。
    pub fn stop_embedded_tunnel(&self) {
        if let Ok(mut guard) = self.tunnel_shutdown.lock() {
            if let Some(tx) = guard.take() {
                let _ = tx.send(true);
            }
        }
        if let Ok(mut st) = self.tunnel_live_state.lock() {
            *st = "standby".to_string();
        }
    }

    /// 在桌面端进程内拉起真实出站 WSS 反向隧道（含真机 ADB/HDC 驱动 + WebRTC P2P H.264 60fps + 自动库存快照上报）。
    pub fn start_embedded_tunnel(&self, gateway_ws_url: String, api_base_url: String) {
        self.stop_embedded_tunnel();
        let Ok(Some(edge_token)) = self.get_edge_agent_token() else {
            return;
        };
        if edge_token.trim().is_empty() {
            return;
        }

        self.set_gateway_endpoint(Some(gateway_ws_url.clone()));
        let (tx, rx) = watch::channel(false);
        if let Ok(mut guard) = self.tunnel_shutdown.lock() {
            *guard = Some(tx);
        }

        let live_state = Arc::clone(&self.tunnel_live_state);
        let hostname = std::env::var("HOSTNAME")
            .or_else(|_| std::env::var("COMPUTERNAME"))
            .unwrap_or_else(|_| "workbench-desktop".to_string());
        let executor = Arc::new(HardwareDeviceExecutor::default());

        tokio::spawn(async move {
            let mut resume_seq: Option<u64> = None;
            loop {
                if *rx.borrow() {
                    break;
                }
                if let Ok(mut st) = live_state.lock() {
                    *st = "connected".to_string();
                }
                let cfg = EdgeTunnelConfig {
                    gateway_ws_url: gateway_ws_url.clone(),
                    edge_token: edge_token.clone(),
                    hostname: hostname.clone(),
                    app_version: env!("CARGO_PKG_VERSION").to_string(),
                    resume_from_cloud_seq: resume_seq,
                    api_base_url: Some(api_base_url.clone()),
                };
                info!(gateway = %cfg.gateway_ws_url, "desktop embedded edge tunnel connecting");
                match run_edge_tunnel_session(cfg, executor.clone(), rx.clone()).await {
                    Ok(summary) => {
                        if summary.last_acked_seq > 0 {
                            resume_seq = Some(summary.last_acked_seq);
                        }
                        if let Some(reason) = summary.revoked_reason {
                            warn!(reason = %reason, "desktop embedded tunnel revoked");
                            if let Ok(mut st) = live_state.lock() {
                                *st = "revoked".to_string();
                            }
                            break;
                        }
                        if *rx.borrow() {
                            break;
                        }
                    }
                    Err(err) => {
                        warn!(error = %err, "desktop embedded tunnel disconnected; retrying");
                    }
                }
                if let Ok(mut st) = live_state.lock() {
                    *st = "reconnecting".to_string();
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
    }

    pub fn get_runtime_status(&self) -> TunnelRuntimeMetrics {
        let edge_key = self.current_scoped_key(EDGE_AGENT_TOKEN_KEY);
        let edge_agent_paired = self
            .credentials
            .get_secret(&edge_key)
            .ok()
            .flatten()
            .is_some();
        let prevent_sleep = self
            .sleep_guard
            .lock()
            .map(|g| g.is_active())
            .unwrap_or(false);
        let gateway_endpoint = self.gateway_endpoint.lock().ok().and_then(|g| g.clone());
        let live_state = self
            .tunnel_live_state
            .lock()
            .ok()
            .map(|s| s.clone())
            .unwrap_or_else(|| "standby".to_string());
        let state = if !edge_agent_paired {
            "local_only".to_string()
        } else if live_state == "connected" || live_state == "reconnecting" {
            live_state
        } else {
            "paired_standby".to_string()
        };
        let hostname = std::env::var("HOSTNAME")
            .or_else(|_| std::env::var("COMPUTERNAME"))
            .unwrap_or_else(|_| "workbench-desktop".to_string());

        TunnelRuntimeMetrics {
            state,
            rtt_ms: None,
            gateway_endpoint,
            pending_spool: 0,
            prevent_sleep,
            edge_agent_paired,
            os_type: std::env::consts::OS.to_string(),
            hostname,
        }
    }

    pub fn get_access_token(&self) -> Result<Option<String>> {
        let key = self.current_scoped_key(ACCESS_TOKEN_KEY);
        self.credentials.get_secret(&key)
    }

    pub fn set_access_token(&self, token: Option<&str>) -> Result<()> {
        let key = self.current_scoped_key(ACCESS_TOKEN_KEY);
        self.credentials.set_secret(&key, token)
    }

    pub fn get_edge_agent_token(&self) -> Result<Option<String>> {
        let key = self.current_scoped_key(EDGE_AGENT_TOKEN_KEY);
        self.credentials.get_secret(&key)
    }

    /// Fetch both credentials using the same immutable cloud profile as the request URL.
    pub fn coding_cli_registration_credentials(
        &self,
        profile_id: &str,
    ) -> Result<(Option<String>, Option<String>)> {
        Ok((
            self.credentials
                .get_secret(&scoped_credential_key(profile_id, ACCESS_TOKEN_KEY))?,
            self.credentials
                .get_secret(&scoped_credential_key(profile_id, EDGE_AGENT_TOKEN_KEY))?,
        ))
    }

    pub fn set_edge_agent_token(&self, token: Option<&str>) -> Result<()> {
        let key = self.current_scoped_key(EDGE_AGENT_TOKEN_KEY);
        self.credentials.set_secret(&key, token)
    }

    pub fn list_local_devices(&self) -> Vec<LocalDeviceSummary> {
        self.discovery
            .lock()
            .map(|mut d| d.scan_local_devices())
            .unwrap_or_default()
    }

    pub fn update_device_policy(
        &self,
        edge_ref: &str,
        allow_schedule: bool,
        visibility_scope: &str,
        privacy_policy: DevicePrivacyHygienePolicy,
    ) -> Result<(), String> {
        let mut guard = self
            .discovery
            .lock()
            .map_err(|_| "edge discovery lock poisoned".to_string())?;
        guard.update_policy(edge_ref, allow_schedule, visibility_scope, privacy_policy)
    }

    /// 机主最高主权：立即切断设备调度权限并触发本地洗消。
    pub fn owner_force_revoke(&self, edge_ref: &str, reason: &str) -> EdgeRevokeResult {
        let revoked_run_id = self
            .discovery
            .lock()
            .ok()
            .and_then(|mut d| d.owner_force_revoke(edge_ref));
        EdgeRevokeResult {
            edge_ref: edge_ref.to_string(),
            revoked_run_id,
            hygiene_applied: true,
            reason: reason.to_string(),
        }
    }

    pub fn authorize_code_dir(
        &self,
        raw_path: &Path,
        isolation_mode: &str,
    ) -> Result<AuthorizedCodeWorkspace> {
        let registered = validate_and_register_workspace(raw_path, isolation_mode)?;
        if let Ok(mut list) = self.authorized_workspaces.lock() {
            list.retain(|w| w.workspace_path != registered.workspace_path);
            list.push(registered.clone());
        }
        Ok(registered)
    }

    pub fn list_authorized_workspaces(&self) -> Vec<AuthorizedCodeWorkspace> {
        self.authorized_workspaces
            .lock()
            .map(|l| l.clone())
            .unwrap_or_default()
    }

    pub fn run_env_doctor(&self) -> Vec<DependencyHealthItem> {
        run_environment_doctor()
    }

    pub fn set_sleep_inhibitor(&self, enabled: bool) -> bool {
        self.sleep_guard
            .lock()
            .map(|mut s| s.set_enabled(enabled))
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::InMemoryCredentialStore;

    #[test]
    fn runtime_manages_credentials_devices_and_owner_revoke() {
        let rt = EdgeRuntime::new_with_store(Arc::new(InMemoryCredentialStore::default()));
        assert!(!rt.get_runtime_status().edge_agent_paired);

        rt.set_edge_agent_token(Some("eak_test_local_token"))
            .unwrap();
        assert!(rt.get_runtime_status().edge_agent_paired);
        assert_eq!(
            rt.get_edge_agent_token().unwrap().as_deref(),
            Some("eak_test_local_token")
        );

        let devices = rt.list_local_devices();
        assert!(!devices.is_empty());
        let first_ref = devices[0].edge_ref.clone();

        let revoked = rt.owner_force_revoke(&first_ref, "owner reclaimed device");
        assert!(revoked.hygiene_applied);

        let after = rt.list_local_devices();
        let target = after.iter().find(|d| d.edge_ref == first_ref).unwrap();
        assert!(!target.allow_schedule);
        assert_eq!(target.visibility_scope, "owner_only");
    }

    #[test]
    fn credentials_are_isolated_per_cloud_environment_namespace() {
        let rt = EdgeRuntime::new_with_store(Arc::new(InMemoryCredentialStore::default()));
        rt.set_access_token(Some("local_jwt")).unwrap();
        rt.set_edge_agent_token(Some("local_edge")).unwrap();

        rt.set_credential_namespace("cloud_staging");
        assert_eq!(rt.get_access_token().unwrap(), None);
        assert_eq!(rt.get_edge_agent_token().unwrap(), None);

        rt.set_access_token(Some("staging_jwt")).unwrap();
        assert_eq!(
            rt.get_access_token().unwrap().as_deref(),
            Some("staging_jwt")
        );

        rt.set_credential_namespace("local-docker");
        assert_eq!(rt.get_access_token().unwrap().as_deref(), Some("local_jwt"));

        rt.clear_namespace_credentials("cloud_staging");
        rt.set_credential_namespace("cloud_staging");
        assert_eq!(rt.get_access_token().unwrap(), None);
    }
}
