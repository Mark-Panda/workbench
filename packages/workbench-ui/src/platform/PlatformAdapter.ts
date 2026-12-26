/**
 * 同构平台适配层接口契约（04 专册 §2.2）。
 * 共享业务组件严禁直接调用浏览器持久存储或 Tauri IPC，统一通过 usePlatformAdapter() 访问。
 */

export type DeviceReadiness = "ready" | "needs_authorization" | "unavailable";

export interface DevicePrivacyHygienePolicy {
  allowed_bundle_ids: string[];
  blur_on_escape: boolean;
  clear_clipboard_on_release: boolean;
  force_stop_app_on_release: boolean;
  clear_app_data_on_release: boolean;
}

export interface LocalDeviceSummary {
  edge_ref: string;
  attach_session_id: string;
  platform: string;
  display_name: string;
  masked_identity: string;
  readiness: DeviceReadiness;
  readiness_reason: string;
  capabilities: string[];
  allow_schedule: boolean;
  visibility_scope: string;
  privacy_policy: DevicePrivacyHygienePolicy;
  transport_mode: string;
  active_run_id: string | null;
}

export interface TunnelRuntimeMetrics {
  state: string;
  rtt_ms: number | null;
  gateway_endpoint: string | null;
  pending_spool: number;
  prevent_sleep: boolean;
  edge_agent_paired: boolean;
  os_type: string;
  hostname: string;
}

export interface DependencyHealthItem {
  id: string;
  name: string;
  status: string;
  version: string | null;
  detail: string;
}

export interface AuthorizedCodeWorkspace {
  workspace_path: string;
  isolation_mode: string;
  git_branch: string | null;
  aiignore_count: number;
}

export interface EdgeRevokeResult {
  edge_ref: string;
  revoked_run_id: string | null;
  hygiene_applied: boolean;
  reason: string;
}

export interface LocalEdgeBridge {
  getRuntimeStatus(): Promise<TunnelRuntimeMetrics>;
  listLocalDevices(): Promise<LocalDeviceSummary[]>;
  updateDevicePolicy(opts: {
    edgeRef: string;
    allowSchedule: boolean;
    visibilityScope: "owner_only" | "project" | "tenant";
    privacyPolicy: DevicePrivacyHygienePolicy;
  }): Promise<void>;
  ownerForceRevoke(edgeRef: string, reason: string): Promise<EdgeRevokeResult>;
  pickAndAuthorizeCodeDirectory(
    isolationMode: "git_worktree" | "snapshot" | "read_only",
  ): Promise<AuthorizedCodeWorkspace | null>;
  listAuthorizedWorkspaces(): Promise<AuthorizedCodeWorkspace[]>;
  runEnvironmentDoctor(): Promise<DependencyHealthItem[]>;
  setPreventHostSleep(enabled: boolean): Promise<boolean>;
}

export interface PlatformAdapter {
  readonly runtimeType: "web" | "desktop";
  readonly supportsLocalEdge: boolean;
  readonly apiBaseUrl: string;
  auth: {
    getAccessToken(): Promise<string | null>;
    setAccessToken(token: string | null): Promise<void>;
    getEdgeAgentToken?(): Promise<string | null>;
    setEdgeAgentToken?(token: string | null): Promise<void>;
  };
  system: {
    notify(opts: { title: string; body: string; urgent?: boolean }): Promise<void>;
    openExternalUrl?(url: string): Promise<void>;
  };
  localEdge?: LocalEdgeBridge;
}
