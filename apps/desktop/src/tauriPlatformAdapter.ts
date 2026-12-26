import { invoke } from "@tauri-apps/api/core";
import type {
  AuthorizedCodeWorkspace,
  DependencyHealthItem,
  DevicePrivacyHygienePolicy,
  EdgeRevokeResult,
  LocalDeviceSummary,
  PlatformAdapter,
  TunnelRuntimeMetrics,
} from "@ai-workbench/workbench-ui";

function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/**
 * Tauri v2 桌面端平台适配器（唯一允许调用 @tauri-apps/api 的薄适配层）。
 * 凭据写入系统钥匙串，严禁写入 localStorage / sessionStorage。
 */
export function createTauriPlatformAdapter(): PlatformAdapter {
  let memoryAccessToken: string | null = null;
  let memoryEdgeToken: string | null = null;
  const apiBaseUrl =
    (import.meta.env.VITE_API_ORIGIN as string | undefined) ?? "http://127.0.0.1:18080";

  return {
    runtimeType: "desktop",
    supportsLocalEdge: true,
    apiBaseUrl,
    auth: {
      async getAccessToken() {
        if (!isTauriRuntime()) {
          return memoryAccessToken;
        }
        const token = await invoke<string | null>("edge_get_access_token");
        memoryAccessToken = token;
        return token;
      },
      async setAccessToken(token: string | null) {
        memoryAccessToken = token;
        if (isTauriRuntime()) {
          await invoke("edge_save_credentials", {
            payload: { access_token: token, clear_access_token: token === null },
          });
        }
      },
      async getEdgeAgentToken() {
        if (!isTauriRuntime()) {
          return memoryEdgeToken;
        }
        const token = await invoke<string | null>("edge_get_edge_agent_token");
        memoryEdgeToken = token;
        return token;
      },
      async setEdgeAgentToken(token: string | null) {
        memoryEdgeToken = token;
        if (isTauriRuntime()) {
          await invoke("edge_save_credentials", {
            payload: { edge_agent_token: token, clear_edge_agent_token: token === null },
          });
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
    localEdge: {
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
