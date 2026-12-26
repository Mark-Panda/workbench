use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::{Context, Result};
use tracing::warn;

const KEYRING_SERVICE: &str = "com.ai-workbench.desktop";
const ACCESS_TOKEN_ACCOUNT: &str = "session_access_token";
const EDGE_AGENT_TOKEN_ACCOUNT: &str = "edge_agent_token";

/// 桌面端凭据安全存储（macOS Keychain / Windows Credential Manager / Linux Secret Service）。
/// 严禁明文落盘，严禁向日志输出任何凭据值。
pub trait CredentialStore: Send + Sync {
    fn get_secret(&self, account: &str) -> Result<Option<String>>;
    fn set_secret(&self, account: &str, value: Option<&str>) -> Result<()>;
}

/// 系统钥匙串实现（当运行在无钥匙串守护进程的受限无头环境时，自动在进程内安全内存中降级且不写磁盘）。
pub struct OsKeychainStore {
    memory_fallback: Mutex<HashMap<String, String>>,
}

impl Default for OsKeychainStore {
    fn default() -> Self {
        Self::new()
    }
}

impl OsKeychainStore {
    pub fn new() -> Self {
        Self {
            memory_fallback: Mutex::new(HashMap::new()),
        }
    }

    pub fn get_access_token(&self) -> Result<Option<String>> {
        self.get_secret(ACCESS_TOKEN_ACCOUNT)
    }

    pub fn set_access_token(&self, token: Option<&str>) -> Result<()> {
        self.set_secret(ACCESS_TOKEN_ACCOUNT, token)
    }

    pub fn get_edge_agent_token(&self) -> Result<Option<String>> {
        self.get_secret(EDGE_AGENT_TOKEN_ACCOUNT)
    }

    pub fn set_edge_agent_token(&self, token: Option<&str>) -> Result<()> {
        self.set_secret(EDGE_AGENT_TOKEN_ACCOUNT, token)
    }
}

impl CredentialStore for OsKeychainStore {
    fn get_secret(&self, account: &str) -> Result<Option<String>> {
        if let Some(cached) = self
            .memory_fallback
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(account)
            .cloned()
        {
            return Ok(Some(cached));
        }
        match keyring::Entry::new(KEYRING_SERVICE, account) {
            Ok(entry) => match entry.get_password() {
                Ok(secret) if !secret.is_empty() => Ok(Some(secret)),
                _ => Ok(None),
            },
            Err(_) => Ok(None),
        }
    }

    fn set_secret(&self, account: &str, value: Option<&str>) -> Result<()> {
        let mut mem = self
            .memory_fallback
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match value.map(str::trim).filter(|v| !v.is_empty()) {
            Some(secret) => {
                mem.insert(account.to_string(), secret.to_string());
                if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, account) {
                    if entry.set_password(secret).is_err() {
                        warn!(
                            account,
                            "os keychain write unavailable; keeping credential strictly in process memory"
                        );
                    }
                }
            }
            None => {
                mem.remove(account);
                if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, account) {
                    let _ = entry.delete_credential();
                }
            }
        }
        Ok(())
    }
}

/// 仅用于单元测试的纯内存凭据仓，绝不触碰宿主机真实 Keychain。
#[derive(Default)]
pub struct InMemoryCredentialStore {
    entries: Mutex<HashMap<String, String>>,
}

impl CredentialStore for InMemoryCredentialStore {
    fn get_secret(&self, account: &str) -> Result<Option<String>> {
        let guard = self
            .entries
            .lock()
            .map_err(|_| anyhow::anyhow!("credential lock poisoned"))
            .context("read memory credentials")?;
        Ok(guard.get(account).cloned())
    }

    fn set_secret(&self, account: &str, value: Option<&str>) -> Result<()> {
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| anyhow::anyhow!("credential lock poisoned"))
            .context("write memory credentials")?;
        match value.map(str::trim).filter(|v| !v.is_empty()) {
            Some(secret) => {
                guard.insert(account.to_string(), secret.to_string());
            }
            None => {
                guard.remove(account);
            }
        }
        Ok(())
    }
}
