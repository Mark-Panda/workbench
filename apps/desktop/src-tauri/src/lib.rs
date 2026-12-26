use std::path::PathBuf;

use edge_runtime::EdgeRuntime;
use serde::Deserialize;
use shared_protocol::{
    AuthorizedCodeWorkspace, DependencyHealthItem, DevicePrivacyHygienePolicy, EdgeRevokeResult,
    LocalDeviceSummary, TunnelRuntimeMetrics,
};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

fn default_tunnel_ws_url() -> String {
    std::env::var("WORKBENCH_TUNNEL_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "ws://127.0.0.1:18081".to_string())
}

fn default_api_base_url() -> String {
    std::env::var("WORKBENCH_API_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:18080".to_string())
}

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

#[tauri::command]
fn edge_get_runtime_status(runtime: State<'_, EdgeRuntime>) -> TunnelRuntimeMetrics {
    runtime.get_runtime_status()
}

#[tauri::command]
fn edge_get_access_token(runtime: State<'_, EdgeRuntime>) -> Result<Option<String>, String> {
    runtime
        .get_access_token()
        .map_err(|_| "failed to read access token from os keychain".to_string())
}

#[tauri::command]
fn edge_get_edge_agent_token(runtime: State<'_, EdgeRuntime>) -> Result<Option<String>, String> {
    runtime
        .get_edge_agent_token()
        .map_err(|_| "failed to read edge token from os keychain".to_string())
}

#[tauri::command]
async fn edge_save_credentials(
    runtime: State<'_, EdgeRuntime>,
    payload: SaveCredentialsPayload,
) -> Result<(), String> {
    if payload.clear_access_token {
        runtime
            .set_access_token(None)
            .map_err(|_| "failed to clear access token".to_string())?;
    } else if let Some(ref tok) = payload.access_token {
        runtime
            .set_access_token(Some(tok))
            .map_err(|_| "failed to store access token".to_string())?;
    }

    if payload.clear_edge_agent_token {
        runtime.stop_embedded_tunnel();
        runtime
            .set_edge_agent_token(None)
            .map_err(|_| "failed to clear edge token".to_string())?;
    } else if let Some(ref tok) = payload.edge_agent_token {
        runtime
            .set_edge_agent_token(Some(tok))
            .map_err(|_| "failed to store edge token".to_string())?;
        runtime.start_embedded_tunnel(default_tunnel_ws_url(), default_api_base_url());
    }
    Ok(())
}

#[tauri::command]
fn edge_list_local_devices(runtime: State<'_, EdgeRuntime>) -> Vec<LocalDeviceSummary> {
    runtime.list_local_devices()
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
fn edge_run_env_doctor(runtime: State<'_, EdgeRuntime>) -> Vec<DependencyHealthItem> {
    runtime.run_env_doctor()
}

#[tauri::command]
fn edge_set_sleep_inhibitor(runtime: State<'_, EdgeRuntime>, enabled: bool) -> bool {
    runtime.set_sleep_inhibitor(enabled)
}

#[tauri::command]
fn edge_open_external_url(app: AppHandle, url: String) -> Result<(), String> {
    if !url.starts_with("https://") && !url.starts_with("http://127.0.0.1") {
        return Err("only https:// or localhost URLs may be opened externally".to_string());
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
        .setup(|app| {
            let rt = app.state::<EdgeRuntime>().inner().clone();
            tauri::async_runtime::spawn(async move {
                if let Ok(env_tok) = std::env::var("WORKBENCH_EDGE_TOKEN") {
                    if !env_tok.trim().is_empty() {
                        let _ = rt.set_edge_agent_token(Some(env_tok.trim()));
                    }
                }
                if rt.get_edge_agent_token().ok().flatten().is_some() {
                    rt.start_embedded_tunnel(default_tunnel_ws_url(), default_api_base_url());
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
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
            edge_set_sleep_inhibitor,
            edge_open_external_url,
        ])
        .run(tauri::generate_context!())
        .expect("error while running AI Workbench desktop application");
}
