import { invoke } from "@tauri-apps/api/core";
import type {
  AuthorizedCodeWorkspace,
  CloudEndpointProbeResult,
  CloudEndpointsState,
  CodingCliCandidate,
  CodingCliKind,
  DependencyHealthItem,
  DevicePrivacyHygienePolicy,
  EdgeRevokeResult,
  LocalDeviceSummary,
  PlatformAdapter,
  TunnelRuntimeMetrics,
  UpsertCloudEndpointInput,
} from "@ai-workbench/workbench-ui";

function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/**
 * Tauri v2 桌面端平台适配器（唯一允许调用 @tauri-apps/api 的薄适配层）。
 * 凭据按云端环境命名空间写入系统钥匙串，严禁写入 localStorage / sessionStorage。
 */
export function createTauriPlatformAdapter(): PlatformAdapter {
  let memoryAccessToken: string | null = null;
  let memoryEdgeToken: string | null = null;
  let currentApiBaseUrl =
    (import.meta.env.VITE_API_ORIGIN as string | undefined) ?? "http://127.0.0.1:18080";
  let currentActiveProfileId = "local-docker";

  function syncActiveCloudState(state: CloudEndpointsState): CloudEndpointsState {
    const active =
      state.profiles.find((p) => p.id === state.active_profile_id) ?? state.profiles[0];
    if (active) {
      const changed =
        active.id !== currentActiveProfileId || active.api_base_url !== currentApiBaseUrl;
      currentActiveProfileId = active.id;
      currentApiBaseUrl = active.api_base_url;
      if (changed) {
        // 切换云端环境时立即清空内存态凭据，由目标环境的钥匙串命名空间重新载入
        memoryAccessToken = null;
        memoryEdgeToken = null;
      }
    }
    return state;
  }

  return {
    runtimeType: "desktop",
    supportsLocalEdge: true,
    get apiBaseUrl() {
      return currentApiBaseUrl;
    },
    auth: {
      async getAccessToken() {
        if (!isTauriRuntime()) {
          return memoryAccessToken;
        }
        try {
          const token = await invoke<string | null>("edge_get_access_token");
          memoryAccessToken = token;
          return token;
        } catch {
          return memoryAccessToken;
        }
      },
      async setAccessToken(token: string | null) {
        memoryAccessToken = token;
        if (isTauriRuntime()) {
          try {
            await invoke("edge_save_credentials", {
              payload: { access_token: token, clear_access_token: token === null },
            });
          } catch {
            // 系统钥匙串受限时降级保持进程内存态，避免阻塞登录或退出流程
          }
        }
      },
      async getEdgeAgentToken() {
        if (!isTauriRuntime()) {
          return memoryEdgeToken;
        }
        try {
          const token = await invoke<string | null>("edge_get_edge_agent_token");
          memoryEdgeToken = token;
          return token;
        } catch {
          return memoryEdgeToken;
        }
      },
      async setEdgeAgentToken(token: string | null) {
        memoryEdgeToken = token;
        if (isTauriRuntime()) {
          try {
            await invoke("edge_save_credentials", {
              payload: { edge_agent_token: token, clear_edge_agent_token: token === null },
            });
          } catch {
            // 系统钥匙串受限时保持内存态
          }
        }
      },
    },
    system: {
      async notify({ title, body }) {
        if (typeof Notification !== "undefined" && Notification.permission === "granted") {
          new Notification(title, { body });
        }
      },
      async openExternalUrl(url: string) {
        if (isTauriRuntime()) {
          await invoke("edge_open_external_url", { url });
        } else {
          window.open(url, "_blank", "noopener,noreferrer");
        }
      },
    },
    cloudConnection: {
      async getEndpoints(): Promise<CloudEndpointsState> {
        if (!isTauriRuntime()) {
          return {
            active_profile_id: currentActiveProfileId,
            profiles: [
              {
                id: "local-docker",
                name: "本地 Docker 云端",
                api_base_url: currentApiBaseUrl,
                tunnel_ws_url: "ws://127.0.0.1:18081",
                is_builtin: true,
              },
            ],
          };
        }
        const state = await invoke<CloudEndpointsState>("cloud_get_endpoints");
        return syncActiveCloudState(state);
      },
      async upsertEndpoint(payload: UpsertCloudEndpointInput): Promise<CloudEndpointsState> {
        const state = await invoke<CloudEndpointsState>("cloud_upsert_endpoint", {
          payload: {
            id: payload.id ?? null,
            name: payload.name,
            api_base_url: payload.api_base_url,
            tunnel_ws_url: payload.tunnel_ws_url?.trim() ? payload.tunnel_ws_url.trim() : null,
            activate: Boolean(payload.activate),
          },
        });
        return syncActiveCloudState(state);
      },
      async selectEndpoint(profileId: string): Promise<CloudEndpointsState> {
        const state = await invoke<CloudEndpointsState>("cloud_select_endpoint", {
          profileId,
        });
        return syncActiveCloudState(state);
      },
      async deleteEndpoint(profileId: string): Promise<CloudEndpointsState> {
        const state = await invoke<CloudEndpointsState>("cloud_delete_endpoint", {
          profileId,
        });
        return syncActiveCloudState(state);
      },
      async probeEndpoint(
        apiBaseUrl: string,
        tunnelWsUrl?: string,
      ): Promise<CloudEndpointProbeResult> {
        return invoke<CloudEndpointProbeResult>("cloud_probe_endpoint", {
          payload: {
            api_base_url: apiBaseUrl,
            tunnel_ws_url: tunnelWsUrl?.trim() ? tunnelWsUrl.trim() : null,
          },
        });
      },
    },
    localEdge: {
      discoverCodingClis(): Promise<CodingCliCandidate[]> {
        return invoke<CodingCliCandidate[]>("edge_discover_coding_clis");
      },
      registerCodingClis(tenantId: string, kinds: CodingCliKind[]): Promise<void> {
        return invoke<void>("edge_register_coding_clis", { tenantId, kinds, expectedProfileId: currentActiveProfileId });
      },
      async getRuntimeStatus(): Promise<TunnelRuntimeMetrics> {
        return invoke<TunnelRuntimeMetrics>("edge_get_runtime_status");
      },
      async listLocalDevices(): Promise<LocalDeviceSummary[]> {
        return invoke<LocalDeviceSummary[]>("edge_list_local_devices");
      },
      async updateDevicePolicy(opts: {
        edgeRef: string;
        allowSchedule: boolean;
        visibilityScope: "owner_only" | "project" | "tenant";
        privacyPolicy: DevicePrivacyHygienePolicy;
      }): Promise<void> {
        await invoke("edge_update_device_policy", {
          payload: {
            edge_ref: opts.edgeRef,
            allow_schedule: opts.allowSchedule,
            visibility_scope: opts.visibilityScope,
            privacy_policy: opts.privacyPolicy,
          },
        });
      },
      async ownerForceRevoke(edgeRef: string, reason: string): Promise<EdgeRevokeResult> {
        return invoke<EdgeRevokeResult>("edge_owner_force_revoke", {
          payload: { edge_ref: edgeRef, reason },
        });
      },
      async pickAndAuthorizeCodeDirectory(
        isolationMode: "git_worktree" | "snapshot" | "read_only",
      ): Promise<AuthorizedCodeWorkspace | null> {
        return invoke<AuthorizedCodeWorkspace | null>("edge_pick_and_authorize_code_dir", {
          isolationMode,
        });
      },
      async listAuthorizedWorkspaces(): Promise<AuthorizedCodeWorkspace[]> {
        return invoke<AuthorizedCodeWorkspace[]>("edge_list_authorized_workspaces");
      },
      async runEnvironmentDoctor(): Promise<DependencyHealthItem[]> {
        return invoke<DependencyHealthItem[]>("edge_run_env_doctor");
      },
      async setPreventHostSleep(enabled: boolean): Promise<boolean> {
        return invoke<boolean>("edge_set_sleep_inhibitor", { enabled });
      },
    },
  };
}
