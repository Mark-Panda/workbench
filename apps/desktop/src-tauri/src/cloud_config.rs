use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use url::Url;

pub const BUILTIN_LOCAL_PROFILE_ID: &str = "local-docker";
const CONFIG_FILE_NAME: &str = "cloud-endpoints.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CloudEndpointProfile {
    pub id: String,
    pub name: String,
    pub api_base_url: String,
    pub tunnel_ws_url: String,
    #[serde(default)]
    pub is_builtin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudEndpointsState {
    pub active_profile_id: String,
    pub profiles: Vec<CloudEndpointProfile>,
}

#[derive(Debug, Deserialize)]
pub struct UpsertCloudEndpointPayload {
    pub id: Option<String>,
    pub name: String,
    pub api_base_url: String,
    #[serde(default)]
    pub tunnel_ws_url: Option<String>,
    #[serde(default)]
    pub activate: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudEndpointProbeResult {
    pub reachable: bool,
    pub api_status: Option<u16>,
    pub latency_ms: u64,
    pub message: String,
    pub normalized_api_url: String,
    pub normalized_tunnel_url: String,
}

fn default_api_url_from_env() -> String {
    std::env::var("WORKBENCH_API_URL")
        .ok()
        .and_then(|raw| normalize_api_url(&raw).ok())
        .unwrap_or_else(|| "http://127.0.0.1:18080".to_string())
}

fn default_tunnel_url_from_env(api_url: &str) -> String {
    std::env::var("WORKBENCH_TUNNEL_URL")
        .ok()
        .and_then(|raw| normalize_tunnel_url(Some(&raw), api_url).ok())
        .unwrap_or_else(|| {
            derive_tunnel_ws_url(api_url).unwrap_or_else(|_| "ws://127.0.0.1:18081".to_string())
        })
}

fn builtin_local_profile() -> CloudEndpointProfile {
    let api_base_url = default_api_url_from_env();
    let tunnel_ws_url = default_tunnel_url_from_env(&api_base_url);
    CloudEndpointProfile {
        id: BUILTIN_LOCAL_PROFILE_ID.to_string(),
        name: "本地 Docker 云端".to_string(),
        api_base_url,
        tunnel_ws_url,
        is_builtin: true,
    }
}

/// 校验并规范化云端 API 地址（仅允许 http / https，严禁在 URL 中携带凭据）。
pub fn normalize_api_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("云端 API 地址不能为空".to_string());
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let parsed = Url::parse(&candidate)
        .map_err(|_| "云端 API 地址格式无效，请填写如 http://127.0.0.1:18080 或 https://workbench.example.com".to_string())?;
    match parsed.scheme() {
        "http" | "https" => {}
        _ => return Err("云端 API 地址仅支持 http:// 或 https:// 协议".to_string()),
    }
    if parsed.host_str().unwrap_or("").is_empty() {
        return Err("云端 API 地址缺少主机名或 IP".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("出于安全规范，云端地址中不允许内嵌用户名或密码".to_string());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("云端 API 地址不应包含查询参数或哈希片段".to_string());
    }
    let normalized = parsed.as_str().trim_end_matches('/').to_string();
    Ok(normalized)
}

/// 根据云端 API 地址智能推导默认反向隧道 WebSocket 地址。
pub fn derive_tunnel_ws_url(api_url: &str) -> Result<String, String> {
    let normalized_api = normalize_api_url(api_url)?;
    let mut parsed =
        Url::parse(&normalized_api).map_err(|_| "无法解析云端 API 地址以推导隧道地址".to_string())?;
    let ws_scheme = match parsed.scheme() {
        "https" => "wss",
        _ => "ws",
    };
    let _ = parsed.set_scheme(ws_scheme);
    if matches!(parsed.port(), Some(18080) | Some(18088)) {
        let _ = parsed.set_port(Some(18081));
    }
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

/// 校验并规范化边缘隧道 WebSocket 地址；留空时自动由 API 地址推导。
pub fn normalize_tunnel_url(raw: Option<&str>, api_url: &str) -> Result<String, String> {
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        return derive_tunnel_ws_url(api_url);
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| "隧道网关地址格式无效，请填写如 ws://127.0.0.1:18081 或 wss://tunnel.example.com".to_string())?;
    match parsed.scheme() {
        "ws" | "wss" => {}
        _ => return Err("隧道网关地址仅支持 ws:// 或 wss:// 协议".to_string()),
    }
    if parsed.host_str().unwrap_or("").is_empty() {
        return Err("隧道网关地址缺少主机名或 IP".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("出于安全规范，隧道地址中不允许内嵌凭据".to_string());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("隧道网关地址不应包含查询参数或哈希片段".to_string());
    }
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

#[derive(Clone)]
pub struct CloudConfigStore {
    path: PathBuf,
    state: Arc<Mutex<CloudEndpointsState>>,
}

impl CloudConfigStore {
    pub fn load_from_dir(dir: &Path) -> Self {
        let path = dir.join(CONFIG_FILE_NAME);
        let initial = Self::read_or_default(&path);
        Self {
            path,
            state: Arc::new(Mutex::new(initial)),
        }
    }

    fn read_or_default(path: &Path) -> CloudEndpointsState {
        let mut state = fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<CloudEndpointsState>(&raw).ok())
            .unwrap_or_else(|| {
                let builtin = builtin_local_profile();
                CloudEndpointsState {
                    active_profile_id: builtin.id.clone(),
                    profiles: vec![builtin],
                }
            });

        // 确保内置本地 Docker 配置始终存在，且所有持久化条目都通过安全规范校验
        state.profiles.retain(|p| {
            !p.id.trim().is_empty()
                && normalize_api_url(&p.api_base_url).is_ok()
                && normalize_tunnel_url(Some(&p.tunnel_ws_url), &p.api_base_url).is_ok()
        });
        if !state
            .profiles
            .iter()
            .any(|p| p.id == BUILTIN_LOCAL_PROFILE_ID)
        {
            state.profiles.insert(0, builtin_local_profile());
        } else if let Some(local) = state
            .profiles
            .iter_mut()
            .find(|p| p.id == BUILTIN_LOCAL_PROFILE_ID)
        {
            local.is_builtin = true;
        }
        if !state
            .profiles
            .iter()
            .any(|p| p.id == state.active_profile_id)
        {
            state.active_profile_id = BUILTIN_LOCAL_PROFILE_ID.to_string();
        }
        state
    }

    fn persist_locked(&self, state: &CloudEndpointsState) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("无法创建配置目录: {e}"))?;
        }
        let serialized = serde_json::to_string_pretty(state)
            .map_err(|e| format!("序列化云端连接配置失败: {e}"))?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, serialized).map_err(|e| format!("写入临时配置文件失败: {e}"))?;
        fs::rename(&tmp, &self.path).map_err(|e| format!("保存云端连接配置失败: {e}"))?;
        Ok(())
    }

    pub fn state(&self) -> CloudEndpointsState {
        self.state
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| {
                let builtin = builtin_local_profile();
                CloudEndpointsState {
                    active_profile_id: builtin.id.clone(),
                    profiles: vec![builtin],
                }
            })
    }

    pub fn active_profile(&self) -> CloudEndpointProfile {
        let st = self.state();
        st.profiles
            .iter()
            .find(|p| p.id == st.active_profile_id)
            .cloned()
            .unwrap_or_else(builtin_local_profile)
    }

    pub fn upsert_profile(
        &self,
        payload: UpsertCloudEndpointPayload,
    ) -> Result<(CloudEndpointsState, CloudEndpointProfile, bool), String> {
        let name = payload.name.trim();
        if name.is_empty() || name.chars().count() > 48 {
            return Err("环境名称长度需在 1~48 个字符之间".to_string());
        }
        let api_base_url = normalize_api_url(&payload.api_base_url)?;
        let tunnel_ws_url = normalize_tunnel_url(payload.tunnel_ws_url.as_deref(), &api_base_url)?;

        let mut guard = self
            .state
            .lock()
            .map_err(|_| "云端配置状态锁异常".to_string())?;

        let target_id = payload
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                format!(
                    "cloud_{}",
                    ulid::Ulid::generate().to_string().to_ascii_lowercase()
                )
            });

        let mut switched_or_changed_active = false;
        let current_active_id = guard.active_profile_id.clone();
        let saved_profile = if let Some(existing) = guard.profiles.iter_mut().find(|p| p.id == target_id)
        {
            let url_changed =
                existing.api_base_url != api_base_url || existing.tunnel_ws_url != tunnel_ws_url;
            existing.name = name.to_string();
            existing.api_base_url = api_base_url;
            existing.tunnel_ws_url = tunnel_ws_url;
            if current_active_id == existing.id && url_changed {
                switched_or_changed_active = true;
            }
            existing.clone()
        } else {
            let created = CloudEndpointProfile {
                id: target_id.clone(),
                name: name.to_string(),
                api_base_url,
                tunnel_ws_url,
                is_builtin: false,
            };
            guard.profiles.push(created.clone());
            created
        };

        if payload.activate && guard.active_profile_id != saved_profile.id {
            guard.active_profile_id = saved_profile.id.clone();
            switched_or_changed_active = true;
        }

        self.persist_locked(&guard)?;
        Ok((guard.clone(), saved_profile, switched_or_changed_active))
    }

    pub fn select_profile(
        &self,
        profile_id: &str,
    ) -> Result<(CloudEndpointsState, CloudEndpointProfile), String> {
        let id = profile_id.trim();
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "云端配置状态锁异常".to_string())?;
        let profile = guard
            .profiles
            .iter()
            .find(|p| p.id == id)
            .cloned()
            .ok_or_else(|| "未找到指定的云端环境配置".to_string())?;
        guard.active_profile_id = profile.id.clone();
        self.persist_locked(&guard)?;
        Ok((guard.clone(), profile))
    }

    pub fn delete_profile(
        &self,
        profile_id: &str,
    ) -> Result<(CloudEndpointsState, bool, CloudEndpointProfile), String> {
        let id = profile_id.trim();
        if id == BUILTIN_LOCAL_PROFILE_ID {
            return Err("默认本地 Docker 云端配置不可删除（但可编辑修改地址）".to_string());
        }
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "云端配置状态锁异常".to_string())?;
        let before_len = guard.profiles.len();
        guard.profiles.retain(|p| p.id != id);
        if guard.profiles.len() == before_len {
            return Err("未找到要删除的云端环境配置".to_string());
        }
        let active_changed = guard.active_profile_id == id;
        if active_changed {
            guard.active_profile_id = BUILTIN_LOCAL_PROFILE_ID.to_string();
        }
        let active = guard
            .profiles
            .iter()
            .find(|p| p.id == guard.active_profile_id)
            .cloned()
            .unwrap_or_else(builtin_local_profile);
        self.persist_locked(&guard)?;
        Ok((guard.clone(), active_changed, active))
    }

    /// 校验外链是否允许被系统浏览器打开（https、localhost，或与当前已配置云端 API 同源）。
    pub fn is_allowed_external_url(&self, target_url: &str) -> bool {
        let Ok(target) = Url::parse(target_url.trim()) else {
            return false;
        };
        if target.scheme() == "https" {
            return true;
        }
        if target.scheme() == "http" {
            if matches!(target.host_str(), Some("127.0.0.1") | Some("localhost")) {
                return true;
            }
            let active = self.active_profile();
            if let Ok(active_url) = Url::parse(&active.api_base_url) {
                return target.origin() == active_url.origin();
            }
        }
        false
    }
}

/// 从桌面端 Rust 侧探测目标云端 API `/healthz` 健康检查端点，绕开浏览器 CORS 限制，提供精确延迟与可诊断错误。
pub async fn probe_cloud_endpoint(
    api_base_url: &str,
    tunnel_ws_url: Option<&str>,
) -> Result<CloudEndpointProbeResult, String> {
    let normalized_api_url = normalize_api_url(api_base_url)?;
    let normalized_tunnel_url = normalize_tunnel_url(tunnel_ws_url, &normalized_api_url)?;
    let health_url = format!("{normalized_api_url}/healthz");

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| format!("初始化探测客户端失败: {e}"))?;

    let started = Instant::now();
    match client.get(&health_url).send().await {
        Ok(resp) => {
            let latency_ms = started.elapsed().as_millis() as u64;
            let status = resp.status().as_u16();
            if resp.status().is_success() {
                Ok(CloudEndpointProbeResult {
                    reachable: true,
                    api_status: Some(status),
                    latency_ms,
                    message: format!("云端服务已连通（HTTP {status}，延迟 {latency_ms} ms）"),
                    normalized_api_url,
                    normalized_tunnel_url,
                })
            } else {
                Ok(CloudEndpointProbeResult {
                    reachable: false,
                    api_status: Some(status),
                    latency_ms,
                    message: format!(
                        "云端地址可访问，但 /healthz 返回异常状态码 HTTP {status}（请确认是否为 AI Workbench 后端）"
                    ),
                    normalized_api_url,
                    normalized_tunnel_url,
                })
            }
        }
        Err(err) => {
            let latency_ms = started.elapsed().as_millis() as u64;
            let reason = if err.is_timeout() {
                "连接超时（5 秒内未收到云端响应）"
            } else if err.is_connect() {
                "无法建立 TCP/TLS 连接，请检查主机地址、端口或防火墙"
            } else {
                "请求失败，请检查云端地址与证书配置"
            };
            Ok(CloudEndpointProbeResult {
                reachable: false,
                api_status: None,
                latency_ms,
                message: reason.to_string(),
                normalized_api_url,
                normalized_tunnel_url,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_api_and_derives_tunnel_urls() {
        assert_eq!(
            normalize_api_url("  http://192.168.1.50:18080/ ").unwrap(),
            "http://192.168.1.50:18080"
        );
        assert_eq!(
            derive_tunnel_ws_url("http://192.168.1.50:18080").unwrap(),
            "ws://192.168.1.50:18081"
        );
        assert_eq!(
            derive_tunnel_ws_url("https://workbench.example.com/").unwrap(),
            "wss://workbench.example.com"
        );
        assert!(normalize_api_url("http://user:pass@127.0.0.1:18080").is_err());
        assert!(normalize_api_url("ftp://127.0.0.1:18080").is_err());
    }

    #[test]
    fn persists_and_switches_profiles_safely() {
        let dir = std::env::temp_dir().join(format!("aiw_cloud_cfg_{}", ulid::Ulid::generate()));
        let store = CloudConfigStore::load_from_dir(&dir);
        assert_eq!(store.active_profile().id, BUILTIN_LOCAL_PROFILE_ID);

        let (state, created, switched) = store
            .upsert_profile(UpsertCloudEndpointPayload {
                id: None,
                name: "测试环境云端".to_string(),
                api_base_url: "https://staging.workbench.internal/".to_string(),
                tunnel_ws_url: None,
                activate: true,
            })
            .unwrap();
        assert!(switched);
        assert_eq!(state.active_profile_id, created.id);
        assert_eq!(created.tunnel_ws_url, "wss://staging.workbench.internal");

        // Reload from disk and verify persistence
        let reloaded = CloudConfigStore::load_from_dir(&dir);
        assert_eq!(reloaded.active_profile().id, created.id);
        assert_eq!(reloaded.state().profiles.len(), 2);

        // Builtin cannot be deleted
        assert!(reloaded.delete_profile(BUILTIN_LOCAL_PROFILE_ID).is_err());

        // Deleting active custom profile falls back cleanly to local-docker
        let (after_del, active_changed, active) = reloaded.delete_profile(&created.id).unwrap();
        assert!(active_changed);
        assert_eq!(active.id, BUILTIN_LOCAL_PROFILE_ID);
        assert_eq!(after_del.profiles.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }
}
