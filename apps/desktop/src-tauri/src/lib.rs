mod cloud_config;

use std::path::PathBuf;
use std::time::Duration;

use cloud_config::{
    probe_cloud_endpoint, CloudConfigStore, CloudEndpointProbeResult, CloudEndpointProfile,
    CloudEndpointsState, UpsertCloudEndpointPayload,
};
use edge_runtime::EdgeRuntime;
use serde::Deserialize;
use shared_protocol::{
    AuthorizedCodeWorkspace, CodingCliCandidate, CodingCliKind, DependencyHealthItem,
    DevicePrivacyHygienePolicy, EdgeRevokeResult, LocalDeviceSummary, TunnelRuntimeMetrics,
};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

#[derive(Debug, Deserialize)]
pub struct SaveCredentialsPayload {
    pub access_token: Option<String>,
    #[serde(default)]
    pub clear_access_token: bool,
    pub edge_agent_token: Option<String>,
    #[serde(default)]
    pub clear_edge_agent_token: bool,
}

#[derive(Debug, Deserialize)]
pub struct UpdateDevicePolicyPayload {
    pub edge_ref: String,
    pub allow_schedule: bool,
    pub visibility_scope: String,
    pub privacy_policy: DevicePrivacyHygienePolicy,
}

#[derive(Debug, Deserialize)]
pub struct OwnerForceRevokePayload {
    pub edge_ref: String,
    pub reason: String,
}

#[derive(Debug, Deserialize)]
pub struct ProbeCloudEndpointPayload {
    pub api_base_url: String,
    #[serde(default)]
    pub tunnel_ws_url: Option<String>,
}

fn apply_active_cloud_profile(rt: &EdgeRuntime, profile: &CloudEndpointProfile) {
    rt.stop_embedded_tunnel();
    rt.set_credential_namespace(&profile.id);
    rt.set_gateway_endpoint(Some(profile.tunnel_ws_url.clone()));
    if rt.get_edge_agent_token().ok().flatten().is_some() {
        rt.start_embedded_tunnel(profile.tunnel_ws_url.clone(), profile.api_base_url.clone());
    }
}

#[tauri::command]
fn cloud_get_endpoints(cloud: State<'_, CloudConfigStore>) -> CloudEndpointsState {
    cloud.state()
}

#[tauri::command]
async fn cloud_upsert_endpoint(
    cloud: State<'_, CloudConfigStore>,
    runtime: State<'_, EdgeRuntime>,
    payload: UpsertCloudEndpointPayload,
) -> Result<CloudEndpointsState, String> {
    let (state, saved, active_changed) = cloud.upsert_profile(payload)?;
    if active_changed {
        let rt = runtime.inner().clone();
        let active = cloud.active_profile();
        tracing::info!(
            profile_id = %active.id,
            api_base_url = %active.api_base_url,
            tunnel_ws_url = %active.tunnel_ws_url,
            saved_id = %saved.id,
            "switching active desktop cloud endpoint after upsert"
        );
        let _ = tokio::task::spawn_blocking(move || apply_active_cloud_profile(&rt, &active)).await;
    }
    Ok(state)
}

#[tauri::command]
async fn cloud_select_endpoint(
    cloud: State<'_, CloudConfigStore>,
    runtime: State<'_, EdgeRuntime>,
    profile_id: String,
) -> Result<CloudEndpointsState, String> {
    let (state, active) = cloud.select_profile(&profile_id)?;
    let rt = runtime.inner().clone();
    tracing::info!(
        profile_id = %active.id,
        api_base_url = %active.api_base_url,
        tunnel_ws_url = %active.tunnel_ws_url,
        "switched desktop active cloud endpoint"
    );
    let _ = tokio::task::spawn_blocking(move || apply_active_cloud_profile(&rt, &active)).await;
    Ok(state)
}

#[tauri::command]
async fn cloud_delete_endpoint(
    cloud: State<'_, CloudConfigStore>,
    runtime: State<'_, EdgeRuntime>,
    profile_id: String,
) -> Result<CloudEndpointsState, String> {
    let (state, active_changed, active) = cloud.delete_profile(&profile_id)?;
    let rt = runtime.inner().clone();
    let deleted_id = profile_id;
    let _ = tokio::task::spawn_blocking(move || {
        rt.clear_namespace_credentials(&deleted_id);
        if active_changed {
            apply_active_cloud_profile(&rt, &active);
        }
    })
    .await;
    Ok(state)
}

#[tauri::command]
async fn cloud_probe_endpoint(
    payload: ProbeCloudEndpointPayload,
) -> Result<CloudEndpointProbeResult, String> {
    probe_cloud_endpoint(&payload.api_base_url, payload.tunnel_ws_url.as_deref()).await
}

#[tauri::command]
async fn edge_get_runtime_status(
    runtime: State<'_, EdgeRuntime>,
) -> Result<TunnelRuntimeMetrics, String> {
    let rt = runtime.inner().clone();
    tokio::task::spawn_blocking(move || rt.get_runtime_status())
        .await
        .map_err(|_| "runtime status task panicked".to_string())
}

#[tauri::command]
async fn edge_get_access_token(runtime: State<'_, EdgeRuntime>) -> Result<Option<String>, String> {
    let rt = runtime.inner().clone();
    match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::task::spawn_blocking(move || rt.get_access_token()),
    )
    .await
    {
        Ok(Ok(Ok(token))) => Ok(token),
        Ok(Ok(Err(_))) => Err("failed to read access token from os keychain".to_string()),
        Ok(Err(_)) => Ok(None),
        Err(_) => {
            tracing::warn!("timed out reading access token from os keychain; falling back to unauthenticated boot");
            Ok(None)
        }
    }
}

#[tauri::command]
async fn edge_get_edge_agent_token(
    runtime: State<'_, EdgeRuntime>,
) -> Result<Option<String>, String> {
    let rt = runtime.inner().clone();
    match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::task::spawn_blocking(move || rt.get_edge_agent_token()),
    )
    .await
    {
        Ok(Ok(Ok(token))) => Ok(token),
        Ok(Ok(Err(_))) => Err("failed to read edge token from os keychain".to_string()),
        Ok(Err(_)) => Ok(None),
        Err(_) => {
            tracing::warn!("timed out reading edge agent token from os keychain");
            Ok(None)
        }
    }
}

#[tauri::command]
async fn edge_save_credentials(
    cloud: State<'_, CloudConfigStore>,
    runtime: State<'_, EdgeRuntime>,
    payload: SaveCredentialsPayload,
) -> Result<(), String> {
    let rt = runtime.inner().clone();
    let active = cloud.active_profile();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        if payload.clear_access_token {
            rt.set_access_token(None)
                .map_err(|_| "failed to clear access token".to_string())?;
        } else if let Some(ref tok) = payload.access_token {
            rt.set_access_token(Some(tok))
                .map_err(|_| "failed to store access token".to_string())?;
        }

        if payload.clear_edge_agent_token {
            rt.stop_embedded_tunnel();
            rt.set_edge_agent_token(None)
                .map_err(|_| "failed to clear edge token".to_string())?;
        } else if let Some(ref tok) = payload.edge_agent_token {
            rt.set_edge_agent_token(Some(tok))
                .map_err(|_| "failed to store edge token".to_string())?;
            rt.start_embedded_tunnel(active.tunnel_ws_url.clone(), active.api_base_url.clone());
        }
        Ok(())
    })
    .await
    .map_err(|_| "credential task panicked".to_string())?
}

#[tauri::command]
async fn edge_list_local_devices(
    runtime: State<'_, EdgeRuntime>,
) -> Result<Vec<LocalDeviceSummary>, String> {
    let rt = runtime.inner().clone();
    tokio::task::spawn_blocking(move || rt.list_local_devices())
        .await
        .map_err(|_| "device discovery task panicked".to_string())
}

#[tauri::command]
async fn edge_discover_coding_clis() -> Result<Vec<CodingCliCandidate>, String> {
    tokio::task::spawn_blocking(edge_runtime::coding_cli::discover_coding_clis)
        .await
        .map_err(|_| "本机 Agent CLI 扫描失败".to_string())
}

#[tauri::command]
async fn edge_register_coding_clis(
    runtime: State<'_, EdgeRuntime>,
    cloud: State<'_, CloudConfigStore>,
    expected_profile_id: String,
    tenant_id: String,
    kinds: Vec<CodingCliKind>,
) -> Result<(), String> {
    let active = cloud.active_profile();
    if active.id != expected_profile_id {
        return Err("云环境已切换，请重新扫描".to_string());
    }
    let profile_id = active.id.clone();
    let rt = runtime.inner().clone();
    let checks = tokio::task::spawn_blocking(move || {
        let credentials = rt.coding_cli_registration_credentials(&profile_id);
        let detected = if kinds.is_empty() {
            Vec::new()
        } else {
            edge_runtime::coding_cli::discover_coding_clis()
        };
        let selected: Vec<_> = detected
            .into_iter()
            .filter(|candidate| kinds.contains(&candidate.kind))
            .collect();
        (credentials, selected.len() == kinds.len(), selected)
    })
    .await
    .map_err(|_| "本机注册检查失败".to_string())?;
    let (credentials, complete, candidates) = checks;
    if !complete {
        return Err("所选 CLI 已变化，请重新扫描".to_string());
    }
    let (Some(access_token), Some(edge_token)) =
        credentials.map_err(|_| "无法读取系统钥匙串".to_string())?
    else {
        return Err("请先登录并配对本机节点".to_string());
    };
    let current = cloud.active_profile();
    if current.id != active.id || current.api_base_url != active.api_base_url {
        return Err("云环境已切换，请重新扫描".to_string());
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "无法创建云端注册客户端".to_string())?;
    let status = client
        .put(format!(
            "{}/api/v1/edge/coding-cli-inventory",
            active.api_base_url.trim_end_matches('/')
        ))
        .bearer_auth(access_token)
        .header("X-Edge-Token", edge_token)
        .header("X-Tenant-Id", tenant_id)
        .json(&candidates)
        .send()
        .await
        .map_err(|_| "无法连接云端完成 CLI 注册".to_string())?
        .status();
    if status.is_success() {
        Ok(())
    } else {
        Err(match status.as_u16() {
            401 => "登录已失效，请重新登录后重试",
            403 | 404 => "当前账号无权登记此节点，请检查租户、配对及节点归属",
            _ => "云端拒绝登记，请稍后重试",
        }
        .to_string())
    }
}

#[tauri::command]
fn edge_update_device_policy(
    runtime: State<'_, EdgeRuntime>,
    payload: UpdateDevicePolicyPayload,
) -> Result<(), String> {
    runtime.update_device_policy(
        &payload.edge_ref,
        payload.allow_schedule,
        &payload.visibility_scope,
        payload.privacy_policy,
    )
}

#[tauri::command]
fn edge_owner_force_revoke(
    runtime: State<'_, EdgeRuntime>,
    payload: OwnerForceRevokePayload,
) -> EdgeRevokeResult {
    runtime.owner_force_revoke(&payload.edge_ref, &payload.reason)
}

#[tauri::command]
fn edge_list_authorized_workspaces(
    runtime: State<'_, EdgeRuntime>,
) -> Vec<AuthorizedCodeWorkspace> {
    runtime.list_authorized_workspaces()
}

#[tauri::command]
fn edge_authorize_code_dir(
    runtime: State<'_, EdgeRuntime>,
    workspace_path: String,
    isolation_mode: String,
) -> Result<AuthorizedCodeWorkspace, String> {
    runtime
        .authorize_code_dir(&PathBuf::from(workspace_path), &isolation_mode)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn edge_pick_and_authorize_code_dir(
    app: AppHandle,
    runtime: State<'_, EdgeRuntime>,
    isolation_mode: String,
) -> Result<Option<AuthorizedCodeWorkspace>, String> {
    let picked = app.dialog().file().blocking_pick_folder();
    let Some(folder) = picked else {
        return Ok(None);
    };
    let path = folder
        .into_path()
        .map_err(|_| "selected folder cannot be represented as a local file path".to_string())?;
    let registered = runtime
        .authorize_code_dir(&path, &isolation_mode)
        .map_err(|e| e.to_string())?;
    Ok(Some(registered))
}

#[tauri::command]
async fn edge_run_env_doctor(
    runtime: State<'_, EdgeRuntime>,
) -> Result<Vec<DependencyHealthItem>, String> {
    let rt = runtime.inner().clone();
    tokio::task::spawn_blocking(move || rt.run_env_doctor())
        .await
        .map_err(|_| "env doctor task panicked".to_string())
}

#[tauri::command]
fn edge_set_sleep_inhibitor(runtime: State<'_, EdgeRuntime>, enabled: bool) -> bool {
    runtime.set_sleep_inhibitor(enabled)
}

#[tauri::command]
fn edge_open_external_url(
    app: AppHandle,
    cloud: State<'_, CloudConfigStore>,
    url: String,
) -> Result<(), String> {
    if !cloud.is_allowed_external_url(&url) {
        return Err(
            "only https://, localhost, or the active configured cloud origin may be opened externally"
                .to_string(),
        );
    }
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| e.to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new("ai_workbench_desktop=info,edge_runtime=info")
            }),
        )
        .try_init();
    edge_runtime::init_tls_crypto_provider();
    let embedded_assets = !tauri::is_dev();
    if !embedded_assets && !cfg!(debug_assertions) {
        tracing::warn!(
            "ai-workbench-desktop compiled in release mode without `custom-protocol` feature; webview will attempt to load devUrl instead of embedded dist assets"
        );
    }
    let use_ephemeral_store = std::env::var("WORKBENCH_EDGE_TOKEN")
        .ok()
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    let runtime = if use_ephemeral_store {
        EdgeRuntime::new_with_store(std::sync::Arc::new(
            edge_runtime::credentials::InMemoryCredentialStore::default(),
        ))
    } else {
        EdgeRuntime::new_with_os_keychain()
    };
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(runtime)
        .setup(move |app| {
            let config_dir = app
                .path()
                .app_config_dir()
                .unwrap_or_else(|_| std::env::temp_dir().join("ai-workbench-desktop"));
            let cloud_store = CloudConfigStore::load_from_dir(&config_dir);
            let active = cloud_store.active_profile();
            tracing::info!(
                embedded_assets,
                active_profile_id = %active.id,
                api_base_url = %active.api_base_url,
                tunnel_ws_url = %active.tunnel_ws_url,
                "starting AI Workbench desktop runtime"
            );
            app.manage(cloud_store);

            let rt = app.state::<EdgeRuntime>().inner().clone();
            rt.set_credential_namespace(&active.id);
            rt.set_gateway_endpoint(Some(active.tunnel_ws_url.clone()));

            tauri::async_runtime::spawn(async move {
                let _ = tokio::task::spawn_blocking(move || {
                    if let Ok(env_tok) = std::env::var("WORKBENCH_EDGE_TOKEN") {
                        if !env_tok.trim().is_empty() {
                            let _ = rt.set_edge_agent_token(Some(env_tok.trim()));
                        }
                    }
                    if rt.get_edge_agent_token().ok().flatten().is_some() {
                        rt.start_embedded_tunnel(active.tunnel_ws_url, active.api_base_url);
                    }
                })
                .await;
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            cloud_get_endpoints,
            cloud_upsert_endpoint,
            cloud_select_endpoint,
            cloud_delete_endpoint,
            cloud_probe_endpoint,
            edge_get_runtime_status,
            edge_get_access_token,
            edge_get_edge_agent_token,
            edge_save_credentials,
            edge_list_local_devices,
            edge_update_device_policy,
            edge_owner_force_revoke,
            edge_list_authorized_workspaces,
            edge_authorize_code_dir,
            edge_pick_and_authorize_code_dir,
            edge_run_env_doctor,
            edge_discover_coding_clis,
            edge_register_coding_clis,
            edge_set_sleep_inhibitor,
            edge_open_external_url,
        ])
        .run(tauri::generate_context!())
        .expect("error while running AI Workbench desktop application");
}
