import type { PlatformAdapter } from "../platform/PlatformAdapter";
import type {
  AcceptedRun,
  AccountMe,
  AgentItem,
  AgentCheckpointPreview,
  AgentRunTraceDetail,
  AgentTraceEvaluation,
  DeviceFailureDiagnosis,
  AuditLogListResponse,
  BatchRunDispatchResult,
  BindAttemptCreated,
  BindAttemptStatus,
  BotPreferences,
  CandidateDetail,
  CreateDeviceTestCasePayload,
  CreateMemoryPayload,
  CreateMemoryResult,
  CreateTestCredentialPayload,
  DebugRunAgentResponse,
  DeviceAgentMode,
  DeviceAgentRun,
  DeviceDiscoveryItem,
  DeviceLeaseSummary,
  DeviceListResponse,
  DevicePrivacyPolicy,
  DeviceScanResult,
  DeviceTestCaseItem,
  DiscoverProviderModelsResult,
  EdgeAgentSummary,
  ExtractFromRunResult,
  FeishuBotDebugProbeResult,
  FeishuConnectionSummary,
  FeishuLongConnStatus,
  HubModelCatalog,
  InvitationSummaryItem,
  IssueEdgeTokenResult,
  LeaseWithTicket,
  ListAgentRunsResponse,
  ListMemoriesResponse,
  LiveMatrix,
  LlmCheckResult,
  ModelBenchmarkResult,
  LlmModelSummary,
  LlmProviderSummary,
  LlmRouteEntry,
  LlmRoutingConfig,
  LoginResult,
  LongTermMemoryItem,
  McpProbeResult,
  McpServerItem,
  MemoryModule,
  MemoryScope,
  MemoryStatus,
  MemoryType,
  ModelCapability,
  MyPermissions,
  MyRunItem,
  PermissionOverrideItem,
  PersonalBotBinding,
  PersonalBotOverview,
  PrdDocumentSummary,
  ProjectAssignmentSpec,
  ProjectMemberItem,
  ProjectOverview,
  ProjectRoleName,
  ProjectSummary,
  RegisteredDevice,
  RequirementBaselineSummary,
  RequirementImportJob,
  ReviewedCaseListItem,
  RunListResponse,
  RunReport,
  SearchMemoriesResponse,
  SkillItem,
  StartAgentRunPayload,
  StartBatchDeviceAgentRunPayload,
  CaseChangeProposal,
  CaseEditSession,
  CaseEditSessionSummary,
  CasePreflightResult,
  ProposalApplyResult,
  SyncConflictDetail,
  SyncOperation,
  TenantRoleName,
  TestCaseEditResult,
  TestCaseRevision,
  TestCredentialItem,
  TestPoolDevice,
  UnifiedInbox,
  UpdateMemoryPayload,
  UpsertAgentPayload,
  UpsertMcpServerPayload,
  UpsertSkillPayload,
  ViewportTicket,
} from "./types";

export class ApiClientError extends Error {
  readonly status: number;
  readonly code: string;
  readonly requestId: string;

  constructor(status: number, code: string, message: string, requestId: string) {
    super(message);
    this.name = "ApiClientError";
    this.status = status;
    this.code = code;
    this.requestId = requestId;
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function parseRequirementImportJob(data: unknown, status: number): RequirementImportJob {
  const invalid = () =>
    new ApiClientError(status, "INVALID_RESPONSE", "无法读取服务端返回的导入任务", "");
  if (!isRecord(data)) throw invalid();
  const { id, source_ref, revision, state, stage, error_message, prd_document_id, created_at, updated_at } = data;
  if (
    typeof id !== "string" || typeof source_ref !== "string" || typeof revision !== "string" ||
    (state !== "queued" && state !== "running" && state !== "succeeded" && state !== "failed" && state !== "needs_reconciliation") ||
    (stage !== "queued" && stage !== "reading" && stage !== "drafting" && stage !== "publishing" && stage !== "saving" && stage !== "done") ||
    (error_message !== null && typeof error_message !== "string") ||
    (prd_document_id !== null && typeof prd_document_id !== "string") ||
    typeof created_at !== "string" || typeof updated_at !== "string"
  ) throw invalid();
  return { id, source_ref, revision, state, stage, error_message, prd_document_id, created_at, updated_at };
}

function unwrapEnvelope<T>(raw: unknown, status: number): T {
  if (!isRecord(raw) || typeof raw.code !== "string") {
    throw new ApiClientError(status, "INVALID_RESPONSE", "服务端返回了无法解析的响应格式", "");
  }
  const requestId = typeof raw.request_id === "string" ? raw.request_id : "";
  if (raw.code !== "OK") {
    const message = typeof raw.message === "string" ? raw.message : "请求失败";
    throw new ApiClientError(status, raw.code, message, requestId);
  }
  return raw.data as T;
}

export function generateIdempotencyKey(prefix: string): string {
  const rand =
    typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
      ? crypto.randomUUID()
      : `${Date.now()}-${Math.random().toString(16).slice(2)}`;
  return `${prefix}-${rand}`;
}

export class WorkbenchApiClient {
  private readonly adapter: PlatformAdapter;
  private refreshInFlight: Promise<LoginResult | null> | null = null;
  private onSessionExpired: (() => void) | null = null;

  constructor(adapter: PlatformAdapter) {
    this.adapter = adapter;
  }

  setOnSessionExpired(handler: (() => void) | null): void {
    this.onSessionExpired = handler;
  }

  private async request<T>(
    path: string,
    opts: {
      method?: string;
      headers?: Record<string, string>;
      body?: unknown;
      signal?: AbortSignal;
      authenticated?: boolean;
      retriedAfterRefresh?: boolean;
    } = {},
  ): Promise<{ data: T; etag: string | null; status: number }> {
    const headers: Record<string, string> = {
      ...(opts.headers ?? {}),
    };
    if (opts.body !== undefined) {
      headers["Content-Type"] = "application/json";
    }
    const useAuth = opts.authenticated !== false;
    if (useAuth) {
      const token = await this.adapter.auth.getAccessToken();
      if (token) {
        headers.Authorization = `Bearer ${token}`;
      }
    }

    const resp = await fetch(`${this.adapter.apiBaseUrl}${path}`, {
      method: opts.method ?? "GET",
      headers,
      body: opts.body !== undefined ? JSON.stringify(opts.body) : undefined,
      credentials: "include",
      signal: opts.signal,
    });

    const etag = resp.headers.get("etag");
    let parsed: unknown = null;
    try {
      parsed = await resp.json();
    } catch {
      if (!resp.ok) {
        throw new ApiClientError(resp.status, "HTTP_ERROR", `HTTP ${resp.status}`, "");
      }
      throw new ApiClientError(resp.status, "INVALID_JSON", "响应不是合法 JSON", "");
    }

    if (!resp.ok) {
      const code = isRecord(parsed) && typeof parsed.code === "string" ? parsed.code : "HTTP_ERROR";
      const reqId = isRecord(parsed) && typeof parsed.request_id === "string" ? parsed.request_id : "";

      // 访问令牌（15 分钟短效 JWT）过期时，单飞静默刷新后自动无感重试原请求，绝不把工作台登录态过期误报为外部 MCP/模型令牌错误
      if (
        useAuth &&
        !opts.retriedAfterRefresh &&
        path !== "/api/v1/auth/refresh" &&
        resp.status === 401 &&
        (code === "AUTH_TOKEN_EXPIRED" || code === "AUTH_REQUIRED")
      ) {
        const refreshed = await this.tryRefresh();
        if (refreshed) {
          return this.request<T>(path, { ...opts, retriedAfterRefresh: true });
        }
        this.onSessionExpired?.();
        throw new ApiClientError(
          401,
          "AUTH_TOKEN_EXPIRED",
          "AI Workbench 登录会话已过期或已失效，请重新登录后再操作（此为工作台自身登录态，并非外部 MCP 令牌过期）",
          reqId,
        );
      }

      if (isRecord(parsed) && typeof parsed.code === "string") {
        const msg = typeof parsed.message === "string" ? parsed.message : `HTTP ${resp.status}`;
        throw new ApiClientError(resp.status, parsed.code, msg, reqId);
      }
      throw new ApiClientError(resp.status, "HTTP_ERROR", `HTTP ${resp.status}`, "");
    }

    return { data: unwrapEnvelope<T>(parsed, resp.status), etag, status: resp.status };
  }

  async register(email: string, displayName: string, password: string): Promise<void> {
    await this.request<{ accepted: boolean }>("/api/v1/auth/register", {
      method: "POST",
      authenticated: false,
      body: { email, display_name: displayName, password },
    });
  }

  async verifyEmail(challengeId: string, proof: string): Promise<void> {
    await this.request<{ accepted: boolean }>("/api/v1/auth/verify-email", {
      method: "POST",
      authenticated: false,
      body: { challenge_id: challengeId, proof },
    });
  }

  async login(email: string, password: string): Promise<LoginResult> {
    const { data } = await this.request<LoginResult>("/api/v1/auth/login", {
      method: "POST",
      authenticated: false,
      body: { email, password, client_kind: this.adapter.runtimeType },
    });
    await this.adapter.auth.setAccessToken(data.access_token);
    return data;
  }

  async tryRefresh(): Promise<LoginResult | null> {
    if (this.refreshInFlight) {
      return this.refreshInFlight;
    }
    // 单飞刷新：严禁并发重放同一轮换刷新 Cookie 导致后端撤销整个会话族
    this.refreshInFlight = (async () => {
      try {
        const { data } = await this.request<LoginResult>("/api/v1/auth/refresh", {
          method: "POST",
          authenticated: false,
        });
        await this.adapter.auth.setAccessToken(data.access_token);
        return data;
      } catch {
        await this.adapter.auth.setAccessToken(null);
        return null;
      } finally {
        this.refreshInFlight = null;
      }
    })();
    return this.refreshInFlight;
  }

  async logout(): Promise<void> {
    try {
      await this.request<{ accepted: boolean }>("/api/v1/auth/logout", { method: "POST" });
    } finally {
      await this.adapter.auth.setAccessToken(null);
    }
  }

  async getMe(signal?: AbortSignal): Promise<AccountMe> {
    const { data } = await this.request<AccountMe>("/api/v1/account/me", { signal });
    return data;
  }

  async acceptInvitation(invitationCode: string): Promise<{ tenant_id: string }> {
    const { data } = await this.request<{ tenant_id: string }>("/api/v1/account/invitations/accept", {
      method: "POST",
      body: { invitation_code: invitationCode },
    });
    return data;
  }

  async listProjects(tenantId: string, signal?: AbortSignal): Promise<ProjectSummary[]> {
    const { data } = await this.request<ProjectSummary[]>("/api/v1/tenants/current/projects", {
      headers: { "X-Tenant-Id": tenantId },
      signal,
    });
    return data;
  }

  async getMyPermissions(projectId: string, signal?: AbortSignal): Promise<MyPermissions> {
    const { data } = await this.request<MyPermissions>(`/api/v1/projects/${encodeURIComponent(projectId)}/my-permissions`, {
      signal,
    });
    return data;
  }

  // --- Requirements & Feishu Base (P0-03) ---
  async listPrdDocuments(projectId: string, signal?: AbortSignal): Promise<PrdDocumentSummary[]> {
    const { data } = await this.request<PrdDocumentSummary[]>("/api/v1/prd", {
      headers: { "X-Project-Id": projectId },
      signal,
    });
    return data;
  }

  async queueFeishuImport(
    projectId: string,
    docToken: string,
    revision: string,
    agentId?: string | null,
    signal?: AbortSignal,
  ): Promise<RequirementImportJob> {
    const { data, status } = await this.request<unknown>("/api/v1/prd/import-jobs", {
      method: "POST",
      headers: { "X-Project-Id": projectId },
      signal,
      body: {
        doc_token: docToken,
        revision,
        ...(agentId ? { agent_id: agentId } : {}),
      },
    });
    return parseRequirementImportJob(data, status);
  }

  async listFeishuImports(projectId: string, signal?: AbortSignal): Promise<RequirementImportJob[]> {
    const { data, status } = await this.request<unknown>("/api/v1/prd/import-jobs", {
      headers: { "X-Project-Id": projectId },
      signal,
    });
    if (!Array.isArray(data)) {
      throw new ApiClientError(status, "INVALID_RESPONSE", "无法读取服务端返回的导入任务", "");
    }
    return data.map((item: unknown) => parseRequirementImportJob(item, status));
  }

  async resplitFeishuPrd(
    projectId: string,
    prdId: string,
    agentId?: string | null,
  ): Promise<PrdDocumentSummary> {
    const { data } = await this.request<PrdDocumentSummary>(
      `/api/v1/prd/${encodeURIComponent(prdId)}/resplit`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId },
        body: agentId ? { agent_id: agentId } : {},
      },
    );
    return data;
  }

  async updateTestCase(
    projectId: string,
    caseId: string,
    payload: {
      expected_revision: number;
      title?: string;
      acceptance_id?: string;
      module_path?: string;
      platform?: string;
      preconditions?: string;
      steps_spec?: unknown;
      change_reason?: string;
    },
    signal?: AbortSignal,
  ): Promise<TestCaseEditResult> {
    const { data } = await this.request<TestCaseEditResult>(
      `/api/v1/test-cases/${encodeURIComponent(caseId)}`,
      {
        method: "PATCH",
        headers: {
          "X-Project-Id": projectId,
          "If-Match": `"rev-${payload.expected_revision}"`,
        },
        body: payload,
        signal,
      },
    );
    return data;
  }

  async archiveTestCase(
    projectId: string,
    caseId: string,
    expectedRevision: number,
    reason?: string,
  ): Promise<TestCaseEditResult> {
    const { data } = await this.request<TestCaseEditResult>(
      `/api/v1/test-cases/${encodeURIComponent(caseId)}/archive`,
      {
        method: "POST",
        headers: {
          "X-Project-Id": projectId,
          "If-Match": `"rev-${expectedRevision}"`,
        },
        body: {
          expected_revision: expectedRevision,
          ...(reason ? { reason } : {}),
        },
      },
    );
    return data;
  }

  async listTestCaseRevisions(
    projectId: string,
    caseId: string,
    signal?: AbortSignal,
  ): Promise<TestCaseRevision[]> {
    const { data } = await this.request<TestCaseRevision[]>(
      `/api/v1/test-cases/${encodeURIComponent(caseId)}/revisions`,
      {
        headers: { "X-Project-Id": projectId },
        signal,
      },
    );
    return data;
  }

  async preflightTestCase(projectId: string, caseId: string): Promise<CasePreflightResult> {
    const { data } = await this.request<CasePreflightResult>(
      `/api/v1/test-cases/${encodeURIComponent(caseId)}/preflight`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId },
      },
    );
    return data;
  }

  async resolveSyncConflict(
    projectId: string,
    operationKey: string,
    resolution: "use_local" | "use_remote" | "use_merged",
    merged?: { merged_title: string; merged_steps_spec: unknown },
  ): Promise<TestCaseEditResult> {
    const { data } = await this.request<TestCaseEditResult>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/sync-operations/${encodeURIComponent(operationKey)}/resolve`,
      {
        method: "POST",
        body: { resolution, ...(merged ?? {}) },
      },
    );
    return data;
  }

  async getSyncConflict(projectId: string, operationKey: string): Promise<SyncConflictDetail> {
    const { data } = await this.request<SyncConflictDetail>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/sync-operations/${encodeURIComponent(operationKey)}/conflict`,
    );
    return data;
  }

  async createCaseEditSession(
    projectId: string,
    prdId: string,
    payload: { case_ids?: string[]; agent_id?: string | null; title?: string },
  ): Promise<CaseEditSession> {
    const { data } = await this.request<CaseEditSession>(
      `/api/v1/prd/${encodeURIComponent(prdId)}/case-edit-sessions`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId },
        body: payload,
      },
    );
    return data;
  }

  async listCaseEditSessions(
    projectId: string,
    prdId: string,
    signal?: AbortSignal,
  ): Promise<CaseEditSessionSummary[]> {
    const { data } = await this.request<CaseEditSessionSummary[]>(
      `/api/v1/prd/${encodeURIComponent(prdId)}/case-edit-sessions`,
      {
        headers: { "X-Project-Id": projectId },
        signal,
      },
    );
    return data;
  }

  async getCaseEditSession(
    projectId: string,
    sessionId: string,
    signal?: AbortSignal,
  ): Promise<CaseEditSession> {
    const { data } = await this.request<CaseEditSession>(
      `/api/v1/case-edit-sessions/${encodeURIComponent(sessionId)}`,
      {
        headers: { "X-Project-Id": projectId },
        signal,
      },
    );
    return data;
  }

  async sendCaseEditMessage(
    projectId: string,
    sessionId: string,
    content: string,
  ): Promise<CaseEditSession> {
    const { data } = await this.request<CaseEditSession>(
      `/api/v1/case-edit-sessions/${encodeURIComponent(sessionId)}/messages`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId },
        body: { content },
      },
    );
    return data;
  }

  async applyCaseChangeProposal(
    projectId: string,
    proposalId: string,
    payload: { item_ids?: string[]; allow_partial?: boolean },
  ): Promise<ProposalApplyResult> {
    const { data } = await this.request<ProposalApplyResult>(
      `/api/v1/case-change-proposals/${encodeURIComponent(proposalId)}/apply`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId },
        body: payload,
      },
    );
    return data;
  }

  async rejectCaseChangeProposal(
    projectId: string,
    proposalId: string,
  ): Promise<{ proposal: CaseChangeProposal }> {
    const { data } = await this.request<{ proposal: CaseChangeProposal }>(
      `/api/v1/case-change-proposals/${encodeURIComponent(proposalId)}/reject`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId },
      },
    );
    return data;
  }

  async listBaselines(projectId: string, signal?: AbortSignal): Promise<RequirementBaselineSummary[]> {
    const { data } = await this.request<RequirementBaselineSummary[]>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/requirement-baselines`,
      { signal },
    );
    return data;
  }

  async approveBaseline(
    projectId: string,
    payload: {
      prd_document_id: string;
      baseline_no: string;
      case_ids: string[];
      base_app_token: string;
      base_table_id: string;
    },
  ): Promise<unknown> {
    const { data } = await this.request<unknown>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/requirement-baselines`,
      {
        method: "POST",
        body: payload,
      },
    );
    return data;
  }

  async withdrawBaseline(projectId: string, baselineId: string, reason: string): Promise<void> {
    await this.request<{ withdrawn: boolean }>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/requirement-baselines/${encodeURIComponent(baselineId)}/withdraw`,
      {
        method: "POST",
        body: { reason },
      },
    );
  }

  async listSyncOperations(projectId: string, signal?: AbortSignal): Promise<SyncOperation[]> {
    const { data } = await this.request<SyncOperation[]>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/sync-operations`,
      { signal },
    );
    return data;
  }

  async retrySyncOperation(projectId: string, operationKey: string): Promise<unknown> {
    const { data } = await this.request<unknown>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/sync-operations/${encodeURIComponent(operationKey)}/retry`,
      { method: "POST" },
    );
    return data;
  }

  // --- Test Runs, Live Matrix, Control & Authorized Evidence (P0-02 & P0-04) ---
  async listReviewedCases(projectId: string, signal?: AbortSignal): Promise<ReviewedCaseListItem[]> {
    const { data } = await this.request<ReviewedCaseListItem[]>("/api/v1/test/cases", {
      headers: { "X-Project-Id": projectId },
      signal,
    });
    return data;
  }

  async listTestRuns(
    projectId: string,
    cursor?: string | null,
    limit = 25,
    signal?: AbortSignal,
  ): Promise<RunListResponse> {
    const params = new URLSearchParams({ limit: String(limit) });
    if (cursor) {
      params.set("cursor", cursor);
    }
    const { data } = await this.request<RunListResponse>(`/api/v1/test/runs?${params.toString()}`, {
      headers: { "X-Project-Id": projectId },
      signal,
    });
    return data;
  }

  async createTestRun(
    projectId: string,
    payload: {
      name: string;
      case_ids: string[];
      environment_version: string;
      max_duration_seconds: number;
    },
    idempotencyKey: string,
  ): Promise<{ data: AcceptedRun; etag: string | null }> {
    return this.request<AcceptedRun>("/api/v1/test/runs", {
      method: "POST",
      headers: {
        "X-Project-Id": projectId,
        "Idempotency-Key": idempotencyKey,
      },
      body: payload,
    });
  }

  async getLiveMatrix(
    projectId: string,
    runId: string,
    signal?: AbortSignal,
  ): Promise<{ data: LiveMatrix; etag: string | null }> {
    return this.request<LiveMatrix>(`/api/v1/test/runs/${encodeURIComponent(runId)}/live-matrix`, {
      headers: { "X-Project-Id": projectId },
      signal,
    });
  }

  async controlTestRun(
    projectId: string,
    runId: string,
    action: "pause" | "resume" | "cancel",
    etag: string,
    idempotencyKey: string,
  ): Promise<{ data: AcceptedRun; etag: string | null }> {
    return this.request<AcceptedRun>(`/api/v1/test/runs/${encodeURIComponent(runId)}/${action}`, {
      method: "POST",
      headers: {
        "X-Project-Id": projectId,
        "If-Match": etag,
        "Idempotency-Key": idempotencyKey,
      },
    });
  }

  async getTestRunReport(projectId: string, runId: string, signal?: AbortSignal): Promise<RunReport> {
    const { data } = await this.request<RunReport>(
      `/api/v1/test/runs/${encodeURIComponent(runId)}/report`,
      {
        headers: { "X-Project-Id": projectId },
        signal,
      },
    );
    return data;
  }

  /**
   * 通过资源 ID 与 Authorization 请求头受控下载证据字节，严禁使用直连 S3 URL 或在 URL 中传令牌。
   */
  async fetchAuthorizedArtifactBlobUrl(
    projectId: string,
    artifactId: string,
    signal?: AbortSignal,
  ): Promise<string> {
    const token = await this.adapter.auth.getAccessToken();
    const headers: Record<string, string> = { "X-Project-Id": projectId };
    if (token) {
      headers.Authorization = `Bearer ${token}`;
    }
    const resp = await fetch(
      `${this.adapter.apiBaseUrl}/api/v1/artifacts/${encodeURIComponent(artifactId)}/content`,
      {
        method: "GET",
        headers,
        credentials: "include",
        signal,
      },
    );
    if (!resp.ok) {
      throw new ApiClientError(resp.status, "EVIDENCE_ACCESS_DENIED", `无法读取证据 (${resp.status})`, "");
    }
    const blob = await resp.blob();
    return URL.createObjectURL(blob);
  }

  // --- Delivery & Release Gates (P0-05) ---
  async listReleaseCandidates(projectId: string, signal?: AbortSignal): Promise<CandidateDetail[]> {
    const { data } = await this.request<CandidateDetail[]>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/release-candidates`,
      { signal },
    );
    return data;
  }

  async evaluateCandidateGate(projectId: string, candidateId: string): Promise<unknown> {
    const { data } = await this.request<unknown>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/release-candidates/${encodeURIComponent(candidateId)}/evaluate`,
      { method: "POST" },
    );
    return data;
  }

  // --- Edge Agents Pairing (Desktop / Rack) ---
  async listEdgeAgents(tenantId: string, signal?: AbortSignal): Promise<EdgeAgentSummary[]> {
    const { data } = await this.request<EdgeAgentSummary[]>("/api/v1/edge/agents", {
      headers: { "X-Tenant-Id": tenantId },
      signal,
    });
    return data;
  }

  async issueEdgeToken(
    tenantId: string,
    payload: {
      hostname: string;
      os_type: string;
      agent_mode?: "desktop_gui" | "rack_daemon";
      visibility_scope?: "owner_only" | "project" | "tenant";
      project_id?: string | null;
    },
  ): Promise<IssueEdgeTokenResult> {
    const { data } = await this.request<IssueEdgeTokenResult>("/api/v1/edge/tokens", {
      method: "POST",
      headers: { "X-Tenant-Id": tenantId },
      body: payload,
    });
    return data;
  }

  async revokeEdgeAgent(tenantId: string, agentId: string): Promise<void> {
    await this.request<{ revoked: boolean }>(
      `/api/v1/edge/agents/${encodeURIComponent(agentId)}`,
      {
        method: "DELETE",
        headers: { "X-Tenant-Id": tenantId },
      },
    );
  }

  // --- Personal Feishu Bot (10 专册) ---
  async verifyStepUp(
    tenantId: string,
    password: string,
    purpose: "personal_feishu_bind" | "credential_admin" = "personal_feishu_bind",
  ): Promise<{ verified: boolean; expires_at: string }> {
    const { data } = await this.request<{ verified: boolean; expires_at: string }>(
      "/api/v1/account/step-up",
      {
        method: "POST",
        headers: { "X-Tenant-Id": tenantId },
        body: { password, purpose },
      },
    );
    return data;
  }

  async registerSharedFeishuConnection(
    tenantId: string,
    payload: {
      app_name: string;
      feishu_tenant_key: string;
      app_id: string;
      app_secret: string;
      verification_token: string;
      encrypt_key?: string;
    },
  ): Promise<FeishuConnectionSummary> {
    const { data } = await this.request<FeishuConnectionSummary>(
      "/api/v1/tenants/current/feishu-bot-connections",
      {
        method: "POST",
        headers: { "X-Tenant-Id": tenantId },
        body: payload,
      },
    );
    return data;
  }

  async getMyFeishuBot(tenantId: string, signal?: AbortSignal): Promise<PersonalBotOverview> {
    const { data } = await this.request<PersonalBotOverview>("/api/v1/account/feishu-bot", {
      headers: { "X-Tenant-Id": tenantId },
      signal,
    });
    return data;
  }

  async createFeishuBindAttempt(
    tenantId: string,
    payload: {
      mode: "dedicated" | "tenant_shared";
      connection_id?: string;
      app_name?: string;
      feishu_tenant_key?: string;
      app_id?: string;
      app_secret?: string;
      verification_token?: string;
      encrypt_key?: string;
    },
  ): Promise<BindAttemptCreated> {
    const { data } = await this.request<BindAttemptCreated>(
      "/api/v1/account/feishu-bot/attempts",
      {
        method: "POST",
        headers: { "X-Tenant-Id": tenantId },
        body: payload,
      },
    );
    return data;
  }

  async getFeishuBindAttempt(
    tenantId: string,
    attemptId: string,
  ): Promise<BindAttemptStatus> {
    const { data } = await this.request<BindAttemptStatus>(
      `/api/v1/account/feishu-bot/attempts/${encodeURIComponent(attemptId)}`,
      { headers: { "X-Tenant-Id": tenantId } },
    );
    return data;
  }

  async confirmFeishuBindAttempt(
    tenantId: string,
    attemptId: string,
  ): Promise<PersonalBotBinding> {
    const { data } = await this.request<PersonalBotBinding>(
      `/api/v1/account/feishu-bot/attempts/${encodeURIComponent(attemptId)}/confirm`,
      {
        method: "POST",
        headers: { "X-Tenant-Id": tenantId },
      },
    );
    return data;
  }

  async updateFeishuBotPreferences(
    tenantId: string,
    etag: string,
    prefs: BotPreferences,
  ): Promise<PersonalBotBinding> {
    const { data } = await this.request<PersonalBotBinding>("/api/v1/account/feishu-bot", {
      method: "PATCH",
      headers: { "X-Tenant-Id": tenantId, "If-Match": etag },
      body: prefs,
    });
    return data;
  }

  async unbindFeishuBot(tenantId: string, etag: string): Promise<void> {
    await this.request<{ unbound: boolean }>("/api/v1/account/feishu-bot", {
      method: "DELETE",
      headers: { "X-Tenant-Id": tenantId, "If-Match": etag },
    });
  }

  async sendFeishuBotTest(
    tenantId: string,
  ): Promise<{ delivery_id: string; state: string; detail: string }> {
    const { data } = await this.request<{ delivery_id: string; state: string; detail: string }>(
      "/api/v1/account/feishu-bot/test",
      {
        method: "POST",
        headers: { "X-Tenant-Id": tenantId },
      },
    );
    return data;
  }

  async listMyRuns(tenantId: string, signal?: AbortSignal): Promise<MyRunItem[]> {
    const { data } = await this.request<MyRunItem[]>("/api/v1/runs/me", {
      headers: { "X-Tenant-Id": tenantId },
      signal,
    });
    return data;
  }

  // --- Enterprise Cloud Model Management (09 专册) ---
  async listLlmProviders(
    tenantId: string,
    signal?: AbortSignal,
  ): Promise<LlmProviderSummary[]> {
    const { data } = await this.request<LlmProviderSummary[]>("/api/v1/governance/llm-providers", {
      headers: { "X-Tenant-Id": tenantId },
      signal,
    });
    return data;
  }

  async createLlmProvider(
    tenantId: string,
    payload: {
      name: string;
      provider_type: string;
      access_mode: "public" | "cloud_vpc";
      base_url: string;
      credential?: string;
    },
  ): Promise<LlmProviderSummary> {
    const { data } = await this.request<LlmProviderSummary>("/api/v1/governance/llm-providers", {
      method: "POST",
      headers: { "X-Tenant-Id": tenantId },
      body: payload,
    });
    return data;
  }

  async patchLlmProvider(
    tenantId: string,
    providerId: string,
    etag: string,
    payload: { name?: string; base_url?: string; enabled?: boolean },
  ): Promise<LlmProviderSummary> {
    const { data } = await this.request<LlmProviderSummary>(
      `/api/v1/governance/llm-providers/${encodeURIComponent(providerId)}`,
      {
        method: "PATCH",
        headers: { "X-Tenant-Id": tenantId, "If-Match": etag },
        body: payload,
      },
    );
    return data;
  }

  async checkLlmProvider(tenantId: string, providerId: string): Promise<LlmCheckResult> {
    const { data } = await this.request<LlmCheckResult>(
      `/api/v1/governance/llm-providers/${encodeURIComponent(providerId)}/check`,
      {
        method: "POST",
        headers: { "X-Tenant-Id": tenantId },
      },
    );
    return data;
  }

  async rotateLlmProviderCredential(
    tenantId: string,
    providerId: string,
    etag: string,
    credential: string,
  ): Promise<LlmProviderSummary> {
    const { data } = await this.request<LlmProviderSummary>(
      `/api/v1/governance/llm-providers/${encodeURIComponent(providerId)}/rotate-credential`,
      {
        method: "POST",
        headers: { "X-Tenant-Id": tenantId, "If-Match": etag },
        body: { credential },
      },
    );
    return data;
  }

  async revokeLlmProviderCredential(
    tenantId: string,
    providerId: string,
    etag: string,
  ): Promise<LlmProviderSummary> {
    const { data } = await this.request<LlmProviderSummary>(
      `/api/v1/governance/llm-providers/${encodeURIComponent(providerId)}/revoke-credential`,
      {
        method: "POST",
        headers: { "X-Tenant-Id": tenantId, "If-Match": etag },
      },
    );
    return data;
  }

  async listLlmModels(tenantId: string, signal?: AbortSignal): Promise<LlmModelSummary[]> {
    const { data } = await this.request<LlmModelSummary[]>("/api/v1/governance/llm-models", {
      headers: { "X-Tenant-Id": tenantId },
      signal,
    });
    return data;
  }

  async createLlmModel(
    tenantId: string,
    payload: {
      provider_id: string;
      upstream_model_id: string;
      display_name: string;
      capabilities: ModelCapability[];
      scope: "tenant" | "projects";
      project_ids?: string[];
      embedding_dimensions?: number | null;
      embedding_space_id?: string | null;
    },
  ): Promise<LlmModelSummary> {
    const { data } = await this.request<LlmModelSummary>("/api/v1/governance/llm-models", {
      method: "POST",
      headers: { "X-Tenant-Id": tenantId },
      body: payload,
    });
    return data;
  }

  async patchLlmModel(
    tenantId: string,
    modelId: string,
    etag: string,
    payload: {
      display_name?: string;
      capabilities?: ModelCapability[];
      scope?: "tenant" | "projects";
      project_ids?: string[];
      enabled?: boolean;
    },
  ): Promise<LlmModelSummary> {
    const { data } = await this.request<LlmModelSummary>(
      `/api/v1/governance/llm-models/${encodeURIComponent(modelId)}`,
      {
        method: "PATCH",
        headers: { "X-Tenant-Id": tenantId, "If-Match": etag },
        body: payload,
      },
    );
    return data;
  }

  async checkLlmModel(tenantId: string, modelId: string): Promise<LlmCheckResult> {
    const { data } = await this.request<LlmCheckResult>(
      `/api/v1/governance/llm-models/${encodeURIComponent(modelId)}/check`,
      {
        method: "POST",
        headers: { "X-Tenant-Id": tenantId },
      },
    );
    return data;
  }

  async modelBenchmark(
    tenantId: string,
    projectId: string,
    modelId: string,
    method: "GET" | "POST",
    signal?: AbortSignal,
  ): Promise<ModelBenchmarkResult | null> {
    const { data } = await this.request<ModelBenchmarkResult | null>(
      `/api/v1/governance/llm-models/${encodeURIComponent(modelId)}/benchmark`,
      { method, headers: { "X-Tenant-Id": tenantId, "X-Project-Id": projectId }, signal },
    );
    return data;
  }

  async getLlmRouting(tenantId: string, signal?: AbortSignal): Promise<LlmRoutingConfig> {
    const { data } = await this.request<LlmRoutingConfig>("/api/v1/governance/llm-routing", {
      headers: { "X-Tenant-Id": tenantId },
      signal,
    });
    return data;
  }

  async putLlmRouting(
    tenantId: string,
    etag: string,
    routes: LlmRouteEntry[],
  ): Promise<LlmRoutingConfig> {
    const { data } = await this.request<LlmRoutingConfig>("/api/v1/governance/llm-routing", {
      method: "PUT",
      headers: { "X-Tenant-Id": tenantId, "If-Match": etag },
      body: { routes },
    });
    return data;
  }

  async listHubModels(
    projectId: string,
    profile?: string,
    signal?: AbortSignal,
  ): Promise<HubModelCatalog> {
    const query = profile ? `?profile=${encodeURIComponent(profile)}` : "";
    const { data } = await this.request<HubModelCatalog>(`/api/v1/hub/models${query}`, {
      headers: { "X-Project-Id": projectId },
      signal,
    });
    return data;
  }

  // --- Device Resource Center (08 专册) ---
  async listDeviceDiscoveries(
    tenantId: string,
    signal?: AbortSignal,
  ): Promise<DeviceDiscoveryItem[]> {
    const { data } = await this.request<DeviceDiscoveryItem[]>(
      "/api/v1/edge/device-discoveries",
      {
        headers: { "X-Tenant-Id": tenantId },
        signal,
      },
    );
    return data;
  }

  async dismissDeviceDiscovery(tenantId: string, discoveryId: string): Promise<void> {
    await this.request<{ ok: boolean }>(
      `/api/v1/edge/device-discoveries/${encodeURIComponent(discoveryId)}/dismiss`,
      {
        method: "POST",
        headers: { "X-Tenant-Id": tenantId },
      },
    );
  }

  async listRegisteredDevices(
    projectId: string,
    signal?: AbortSignal,
  ): Promise<DeviceListResponse> {
    const { data } = await this.request<DeviceListResponse>("/api/v1/edge/devices", {
      headers: { "X-Project-Id": projectId },
      signal,
    });
    return data;
  }

  async scanActiveDevices(
    tenantId: string,
    projectId: string,
    edgeAgentId?: string | null,
  ): Promise<DeviceScanResult> {
    const { data } = await this.request<DeviceScanResult>("/api/v1/edge/devices/scan", {
      method: "POST",
      headers: {
        "X-Tenant-Id": tenantId,
        "X-Project-Id": projectId,
      },
      body: edgeAgentId ? { edge_agent_id: edgeAgentId } : {},
    });
    return data;
  }

  async registerDevice(
    projectId: string,
    payload: {
      discovery_id?: string;
      edge_agent_id?: string;
      platform?: string;
      connection_ref?: string;
      name?: string;
      tags?: string[];
      visibility_scope?: "owner_only" | "project" | "tenant";
      privacy_policy?: DevicePrivacyPolicy;
    },
  ): Promise<RegisteredDevice> {
    const { data } = await this.request<RegisteredDevice>("/api/v1/edge/devices", {
      method: "POST",
      headers: { "X-Project-Id": projectId },
      body: payload,
    });
    return data;
  }

  async patchDevice(
    projectId: string,
    deviceId: string,
    etag: string,
    payload: {
      name?: string;
      tags?: string[];
      visibility_scope?: "owner_only" | "project" | "tenant";
      allow_schedule?: boolean;
      enabled?: boolean;
      privacy_policy?: DevicePrivacyPolicy;
    },
  ): Promise<RegisteredDevice> {
    const { data } = await this.request<RegisteredDevice>(
      `/api/v1/edge/devices/${encodeURIComponent(deviceId)}`,
      {
        method: "PATCH",
        headers: { "X-Project-Id": projectId, "If-Match": etag },
        body: payload,
      },
    );
    return data;
  }

  async transferDevice(
    projectId: string,
    deviceId: string,
    etag: string,
    discoveryId: string,
  ): Promise<RegisteredDevice> {
    const { data } = await this.request<RegisteredDevice>(
      `/api/v1/edge/devices/${encodeURIComponent(deviceId)}/transfer`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId, "If-Match": etag },
        body: { discovery_id: discoveryId },
      },
    );
    return data;
  }

  async deregisterDevice(projectId: string, deviceId: string): Promise<void> {
    await this.request<{ ok: boolean }>(
      `/api/v1/edge/devices/${encodeURIComponent(deviceId)}`,
      {
        method: "DELETE",
        headers: { "X-Project-Id": projectId },
      },
    );
  }

  // --- Device Control Leases & Realtime Viewport Tickets (03 §3.5 / 04 §1.1) ---
  async listTestPoolDevices(
    projectId: string,
    signal?: AbortSignal,
  ): Promise<TestPoolDevice[]> {
    const { data } = await this.request<TestPoolDevice[]>("/api/v1/test/devices", {
      headers: { "X-Project-Id": projectId },
      signal,
    });
    return data;
  }

  async acquireDeviceLease(
    projectId: string,
    deviceId: string,
    durationMinutes = 30,
  ): Promise<LeaseWithTicket> {
    const { data } = await this.request<LeaseWithTicket>(
      `/api/v1/test/devices/${encodeURIComponent(deviceId)}/lease`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId },
        body: { duration_minutes: durationMinutes },
      },
    );
    return data;
  }

  async renewDeviceLease(
    projectId: string,
    deviceId: string,
    etag: string,
    extendMinutes = 30,
  ): Promise<DeviceLeaseSummary> {
    const { data } = await this.request<DeviceLeaseSummary>(
      `/api/v1/test/devices/${encodeURIComponent(deviceId)}/lease/renew`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId, "If-Match": etag },
        body: { extend_minutes: extendMinutes },
      },
    );
    return data;
  }

  async releaseDeviceLease(
    projectId: string,
    deviceId: string,
    forceClearQuarantine = false,
  ): Promise<DeviceLeaseSummary> {
    const query = forceClearQuarantine ? "?force_clear_quarantine=true" : "";
    const { data } = await this.request<DeviceLeaseSummary>(
      `/api/v1/test/devices/${encodeURIComponent(deviceId)}/lease${query}`,
      {
        method: "DELETE",
        headers: { "X-Project-Id": projectId },
      },
    );
    return data;
  }

  async issueViewportTicket(
    projectId: string,
    deviceId: string,
    requestedMode: "view_only" | "control",
  ): Promise<ViewportTicket> {
    const { data } = await this.request<ViewportTicket>(
      `/api/v1/test/devices/${encodeURIComponent(deviceId)}/viewport-ticket`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId },
        body: { requested_mode: requestedMode },
      },
    );
    return data;
  }

  // --- AI Hub: Agents / SKILLs / MCP Servers ---
  async listAgents(projectId: string, signal?: AbortSignal): Promise<AgentItem[]> {
    const { data } = await this.request<AgentItem[]>("/api/v1/hub/agents", {
      headers: { "X-Project-Id": projectId },
      signal,
    });
    return data;
  }

  async createAgent(projectId: string, payload: UpsertAgentPayload): Promise<AgentItem> {
    const { data } = await this.request<AgentItem>("/api/v1/hub/agents", {
      method: "POST",
      headers: { "X-Project-Id": projectId },
      body: payload,
    });
    return data;
  }

  async updateAgent(
    projectId: string,
    agentId: string,
    payload: UpsertAgentPayload,
  ): Promise<AgentItem> {
    const { data } = await this.request<AgentItem>(
      `/api/v1/hub/agents/${encodeURIComponent(agentId)}`,
      {
        method: "PUT",
        headers: { "X-Project-Id": projectId },
        body: payload,
      },
    );
    return data;
  }

  async cloneAgent(projectId: string, agentId: string): Promise<AgentItem> {
    const { data } = await this.request<AgentItem>(
      `/api/v1/hub/agents/${encodeURIComponent(agentId)}/clone`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId },
      },
    );
    return data;
  }

  async deleteAgent(projectId: string, agentId: string): Promise<void> {
    await this.request<{ deleted: boolean }>(
      `/api/v1/hub/agents/${encodeURIComponent(agentId)}`,
      {
        method: "DELETE",
        headers: { "X-Project-Id": projectId },
      },
    );
  }

  async debugRunAgent(
    projectId: string,
    agentId: string,
    payload: {
      message: string;
      draft_system_prompt?: string;
      draft_bound_skill_ids?: string[];
      draft_bound_mcp_ids?: string[];
    },
  ): Promise<DebugRunAgentResponse> {
    const { data } = await this.request<DebugRunAgentResponse>(
      `/api/v1/hub/agents/${encodeURIComponent(agentId)}/debug-run`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId },
        body: payload,
      },
    );
    return data;
  }

  async listSkills(projectId: string, signal?: AbortSignal): Promise<SkillItem[]> {
    const { data } = await this.request<SkillItem[]>("/api/v1/hub/skills", {
      headers: { "X-Project-Id": projectId },
      signal,
    });
    return data;
  }

  async createSkill(projectId: string, payload: UpsertSkillPayload): Promise<SkillItem> {
    const { data } = await this.request<SkillItem>("/api/v1/hub/skills", {
      method: "POST",
      headers: { "X-Project-Id": projectId },
      body: payload,
    });
    return data;
  }

  async updateSkill(
    projectId: string,
    skillId: string,
    payload: UpsertSkillPayload,
  ): Promise<SkillItem> {
    const { data } = await this.request<SkillItem>(
      `/api/v1/hub/skills/${encodeURIComponent(skillId)}`,
      {
        method: "PUT",
        headers: { "X-Project-Id": projectId },
        body: payload,
      },
    );
    return data;
  }

  async deleteSkill(projectId: string, skillId: string): Promise<void> {
    await this.request<{ deleted: boolean }>(
      `/api/v1/hub/skills/${encodeURIComponent(skillId)}`,
      {
        method: "DELETE",
        headers: { "X-Project-Id": projectId },
      },
    );
  }

  async listMcpServers(projectId: string, signal?: AbortSignal): Promise<McpServerItem[]> {
    const { data } = await this.request<McpServerItem[]>("/api/v1/hub/mcp-servers", {
      headers: { "X-Project-Id": projectId },
      signal,
    });
    return data;
  }

  async createMcpServer(
    projectId: string,
    payload: UpsertMcpServerPayload,
  ): Promise<McpServerItem> {
    const { data } = await this.request<McpServerItem>("/api/v1/hub/mcp-servers", {
      method: "POST",
      headers: { "X-Project-Id": projectId },
      body: payload,
    });
    return data;
  }

  async updateMcpServer(
    projectId: string,
    mcpId: string,
    payload: UpsertMcpServerPayload,
  ): Promise<McpServerItem> {
    const { data } = await this.request<McpServerItem>(
      `/api/v1/hub/mcp-servers/${encodeURIComponent(mcpId)}`,
      {
        method: "PUT",
        headers: { "X-Project-Id": projectId },
        body: payload,
      },
    );
    return data;
  }

  async deleteMcpServer(projectId: string, mcpId: string): Promise<void> {
    await this.request<{ deleted: boolean }>(
      `/api/v1/hub/mcp-servers/${encodeURIComponent(mcpId)}`,
      {
        method: "DELETE",
        headers: { "X-Project-Id": projectId },
      },
    );
  }

  async probeMcpServer(projectId: string, mcpId: string): Promise<McpProbeResult> {
    const { data } = await this.request<McpProbeResult>(
      `/api/v1/hub/mcp-servers/${encodeURIComponent(mcpId)}/probe`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId },
      },
    );
    return data;
  }

  async discoverMcpTools(
    projectId: string,
    payload: {
      server_id?: string | null;
      transport: string;
      endpoint_url: string;
      credential?: string;
    },
  ): Promise<McpProbeResult> {
    const { data } = await this.request<McpProbeResult>("/api/v1/hub/mcp-servers/discover-tools", {
      method: "POST",
      headers: { "X-Project-Id": projectId },
      body: {
        server_id: payload.server_id ?? undefined,
        transport: payload.transport,
        endpoint_url: payload.endpoint_url,
        credential: payload.credential?.trim() ? payload.credential.trim() : undefined,
      },
    });
    return data;
  }

  // --- Workspace Overview & Unified Inbox ---
  async getProjectOverview(
    projectId: string,
    signal?: AbortSignal,
  ): Promise<ProjectOverview> {
    const { data } = await this.request<ProjectOverview>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/overview`,
      { signal },
    );
    return data;
  }

  async getUnifiedInbox(
    tenantId: string,
    projectId?: string | null,
    signal?: AbortSignal,
  ): Promise<UnifiedInbox> {
    const headers: Record<string, string> = { "X-Tenant-Id": tenantId };
    if (projectId) {
      headers["X-Project-Id"] = projectId;
    }
    const { data } = await this.request<UnifiedInbox>("/api/v1/inbox", {
      headers,
      signal,
    });
    return data;
  }

  async resolveRunIntervention(
    projectId: string,
    runId: string,
    interventionId: string,
    etag: string,
    choiceId: string,
  ): Promise<unknown> {
    const { data } = await this.request<unknown>(
      `/api/v1/runs/${encodeURIComponent(runId)}/interventions/${encodeURIComponent(interventionId)}/resolve`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId, "If-Match": etag },
        body: { choice_id: choiceId },
      },
    );
    return data;
  }

  // --- Governance: Members, Overrides, Invitations & Audit Logs (12 专册) ---
  async listProjectMembers(
    projectId: string,
    signal?: AbortSignal,
  ): Promise<{ data: ProjectMemberItem[]; etag: string | null }> {
    return this.request<ProjectMemberItem[]>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/members`,
      { signal },
    );
  }

  async upsertProjectMember(
    projectId: string,
    userId: string,
    projectRole: ProjectRoleName,
    etag: string | null,
  ): Promise<{ data: { authz_revision: number }; etag: string | null }> {
    const headers: Record<string, string> = etag
      ? { "If-Match": etag }
      : { "If-None-Match": "*" };
    return this.request<{ authz_revision: number }>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/members/${encodeURIComponent(userId)}`,
      {
        method: "PUT",
        headers,
        body: { project_role: projectRole },
      },
    );
  }

  async removeProjectMember(
    projectId: string,
    userId: string,
    etag: string,
  ): Promise<{ data: { authz_revision: number }; etag: string | null }> {
    return this.request<{ authz_revision: number }>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/members/${encodeURIComponent(userId)}`,
      {
        method: "DELETE",
        headers: { "If-Match": etag },
      },
    );
  }

  async getMemberPermissions(
    projectId: string,
    userId: string,
    signal?: AbortSignal,
  ): Promise<{ data: PermissionOverrideItem[]; etag: string | null }> {
    return this.request<PermissionOverrideItem[]>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/members/${encodeURIComponent(userId)}/permissions`,
      { signal },
    );
  }

  async replaceMemberPermissions(
    projectId: string,
    userId: string,
    etag: string,
    overrides: PermissionOverrideItem[],
    reason: string,
  ): Promise<{ data: { authz_revision: number }; etag: string | null }> {
    return this.request<{ authz_revision: number }>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/members/${encodeURIComponent(userId)}/permissions`,
      {
        method: "PUT",
        headers: { "If-Match": etag },
        body: { overrides, reason },
      },
    );
  }

  async listInvitations(
    tenantId: string,
    signal?: AbortSignal,
  ): Promise<InvitationSummaryItem[]> {
    const { data } = await this.request<InvitationSummaryItem[]>(
      "/api/v1/tenants/current/invitations",
      {
        headers: { "X-Tenant-Id": tenantId },
        signal,
      },
    );
    return data;
  }

  async createInvitation(
    tenantId: string,
    payload: {
      email: string;
      tenant_role: TenantRoleName;
      project_assignments: ProjectAssignmentSpec[];
    },
  ): Promise<InvitationSummaryItem> {
    const { data } = await this.request<InvitationSummaryItem>(
      "/api/v1/tenants/current/invitations",
      {
        method: "POST",
        headers: { "X-Tenant-Id": tenantId },
        body: payload,
      },
    );
    return data;
  }

  async listAuditLogs(
    tenantId: string,
    limit = 50,
    verifyHashChain = false,
    signal?: AbortSignal,
  ): Promise<AuditLogListResponse> {
    const params = new URLSearchParams({
      limit: String(limit),
      verify_hash_chain: verifyHashChain ? "true" : "false",
    });
    const { data } = await this.request<AuditLogListResponse>(
      `/api/v1/governance/audit-logs?${params.toString()}`,
      {
        headers: { "X-Tenant-Id": tenantId },
        signal,
      },
    );
    return data;
  }

  // --- Cloud Device Agent Runs & Test Cases (Image turn_based + Skydive realtime_stream) ---
  async listDeviceTestCases(
    projectId: string,
    signal?: AbortSignal,
  ): Promise<DeviceTestCaseItem[]> {
    const { data } = await this.request<DeviceTestCaseItem[]>("/api/v1/device-agent/cases", {
      headers: { "X-Project-Id": projectId },
      signal,
    });
    return data;
  }

  async createDeviceTestCase(
    projectId: string,
    payload: CreateDeviceTestCasePayload,
  ): Promise<DeviceTestCaseItem> {
    const { data } = await this.request<DeviceTestCaseItem>("/api/v1/device-agent/cases", {
      method: "POST",
      headers: { "X-Project-Id": projectId },
      body: payload,
    });
    return data;
  }

  async startDeviceAgentRun(
    projectId: string,
    payload: {
      device_id: string;
      goal?: string;
      agent_id?: string | null;
      test_case_id?: string | null;
      mode: DeviceAgentMode;
      max_steps?: number;
      stream_fps?: number;
      dhash_threshold?: number;
      hybrid_ui_tree?: boolean | null;
    },
  ): Promise<DeviceAgentRun> {
    const { data } = await this.request<DeviceAgentRun>("/api/v1/device-agent/runs", {
      method: "POST",
      headers: { "X-Project-Id": projectId },
      body: payload,
    });
    return data;
  }

  async listDeviceAgentRuns(
    projectId: string,
    signal?: AbortSignal,
  ): Promise<DeviceAgentRun[]> {
    const { data } = await this.request<DeviceAgentRun[]>("/api/v1/device-agent/runs", {
      headers: { "X-Project-Id": projectId },
      signal,
    });
    return data;
  }

  async getDeviceAgentRun(
    projectId: string,
    runId: string,
    signal?: AbortSignal,
  ): Promise<DeviceAgentRun> {
    const { data } = await this.request<DeviceAgentRun>(
      `/api/v1/device-agent/runs/${encodeURIComponent(runId)}`,
      {
        headers: { "X-Project-Id": projectId },
        signal,
      },
    );
    return data;
  }

  async cancelDeviceAgentRun(projectId: string, runId: string): Promise<void> {
    await this.request<{ cancel_requested: boolean }>(
      `/api/v1/device-agent/runs/${encodeURIComponent(runId)}/cancel`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId },
      },
    );
  }

  async fetchDeviceAgentArtifactBlobUrl(
    projectId: string,
    runId: string,
    artifactId: string,
  ): Promise<string> {
    const token = await this.adapter.auth.getAccessToken();
    const headers: Record<string, string> = { "X-Project-Id": projectId };
    if (token) {
      headers.Authorization = `Bearer ${token}`;
    }
    const base = this.adapter.apiBaseUrl.replace(/\/+$/, "");
    const resp = await fetch(
      `${base}/api/v1/device-agent/runs/${encodeURIComponent(runId)}/artifacts/${encodeURIComponent(artifactId)}`,
      { headers, credentials: "include" },
    );
    if (!resp.ok) {
      throw new ApiClientError(resp.status, "ARTIFACT_UNAVAILABLE", "读取步骤截图失败", "");
    }
    const blob = await resp.blob();
    return URL.createObjectURL(blob);
  }

  async downloadDeviceAgentEvidenceExport(
    projectId: string,
    runId: string,
    format: "json" | "md",
  ): Promise<{ blob: Blob; fileName: string }> {
    const token = await this.adapter.auth.getAccessToken();
    const headers: Record<string, string> = { "X-Project-Id": projectId };
    if (token) {
      headers.Authorization = `Bearer ${token}`;
    }
    const base = this.adapter.apiBaseUrl.replace(/\/+$/, "");
    const resp = await fetch(
      `${base}/api/v1/device-agent/runs/${encodeURIComponent(runId)}/evidence-export?format=${encodeURIComponent(format)}`,
      { headers, credentials: "include" },
    );
    if (!resp.ok) {
      throw new ApiClientError(resp.status, "EVIDENCE_EXPORT_FAILED", "导出测试证明档案失败", "");
    }
    const blob = await resp.blob();
    const fileName =
      format === "md" ? `test-report-${runId}.md` : `evidence-dossier-${runId}.json`;
    return { blob, fileName };
  }

  async downloadDeviceAgentArtifactBlob(
    projectId: string,
    runId: string,
    artifactId: string,
  ): Promise<Blob> {
    const token = await this.adapter.auth.getAccessToken();
    const headers: Record<string, string> = { "X-Project-Id": projectId };
    if (token) {
      headers.Authorization = `Bearer ${token}`;
    }
    const base = this.adapter.apiBaseUrl.replace(/\/+$/, "");
    const resp = await fetch(
      `${base}/api/v1/device-agent/runs/${encodeURIComponent(runId)}/artifacts/${encodeURIComponent(artifactId)}`,
      { headers, credentials: "include" },
    );
    if (!resp.ok) {
      throw new ApiClientError(resp.status, "ARTIFACT_UNAVAILABLE", "下载归档证明文件失败", "");
    }
    return resp.blob();
  }

  // --- Encrypted Project Test Credentials & Multi-Device Batch Runs ---
  async listTestCredentials(
    projectId: string,
    signal?: AbortSignal,
  ): Promise<TestCredentialItem[]> {
    const { data } = await this.request<TestCredentialItem[]>("/api/v1/device-agent/credentials", {
      headers: { "X-Project-Id": projectId },
      signal,
    });
    return data;
  }

  async createTestCredential(
    projectId: string,
    payload: CreateTestCredentialPayload,
  ): Promise<TestCredentialItem> {
    const { data } = await this.request<TestCredentialItem>("/api/v1/device-agent/credentials", {
      method: "POST",
      headers: { "X-Project-Id": projectId },
      body: payload,
    });
    return data;
  }

  async deleteTestCredential(projectId: string, credId: string): Promise<void> {
    await this.request<{ deleted: boolean }>(
      `/api/v1/device-agent/credentials/${encodeURIComponent(credId)}`,
      {
        method: "DELETE",
        headers: { "X-Project-Id": projectId },
      },
    );
  }

  async startBatchDeviceAgentRuns(
    projectId: string,
    payload: StartBatchDeviceAgentRunPayload,
  ): Promise<BatchRunDispatchResult> {
    const { data } = await this.request<BatchRunDispatchResult>("/api/v1/device-agent/runs/batch", {
      method: "POST",
      headers: { "X-Project-Id": projectId },
      body: payload,
    });
    return data;
  }

  // --- Model Supplier Auto-Discovery ---
  async discoverLlmProviderModels(
    tenantId: string,
    providerId: string,
  ): Promise<DiscoverProviderModelsResult> {
    const { data } = await this.request<DiscoverProviderModelsResult>(
      `/api/v1/governance/llm-providers/${encodeURIComponent(providerId)}/discover-models`,
      {
        method: "POST",
        headers: { "X-Tenant-Id": tenantId },
      },
    );
    return data;
  }

  // --- Personal Feishu Bot Long-Connection & Live Debug ---
  async getFeishuBotLongConnection(
    tenantId: string,
    signal?: AbortSignal,
  ): Promise<FeishuLongConnStatus> {
    const { data } = await this.request<FeishuLongConnStatus>(
      "/api/v1/account/feishu-bot/long-connection",
      {
        headers: { "X-Tenant-Id": tenantId },
        signal,
      },
    );
    return data;
  }

  async bootstrapFeishuEnvConnection(tenantId: string): Promise<FeishuConnectionSummary> {
    const { data } = await this.request<FeishuConnectionSummary>(
      "/api/v1/account/feishu-bot/bootstrap-env",
      {
        method: "POST",
        headers: { "X-Tenant-Id": tenantId },
      },
    );
    return data;
  }

  async debugProbeFeishuBot(tenantId: string): Promise<FeishuBotDebugProbeResult> {
    const { data } = await this.request<FeishuBotDebugProbeResult>(
      "/api/v1/account/feishu-bot/debug-probe",
      {
        method: "POST",
        headers: { "X-Tenant-Id": tenantId },
      },
    );
    return data;
  }

  // --- Long-Term Memories (pgvector halfvec + BM25 RRF) ---
  async listMemories(
    tenantId: string,
    projectId: string | null,
    params: {
      scope?: MemoryScope | "all";
      memory_type?: MemoryType | "all";
      module?: MemoryModule | "all";
      status?: MemoryStatus | "all";
      q?: string;
      page?: number;
      page_size?: number;
    } = {},
    signal?: AbortSignal,
  ): Promise<ListMemoriesResponse> {
    const qs = new URLSearchParams();
    if (params.scope) qs.set("scope", params.scope);
    if (params.memory_type) qs.set("memory_type", params.memory_type);
    if (params.module) qs.set("module", params.module);
    if (params.status) qs.set("status", params.status);
    if (params.q && params.q.trim()) qs.set("q", params.q.trim());
    if (params.page) qs.set("page", String(params.page));
    if (params.page_size) qs.set("page_size", String(params.page_size));
    const headers: Record<string, string> = { "X-Tenant-Id": tenantId };
    if (projectId) headers["X-Project-Id"] = projectId;
    const { data } = await this.request<ListMemoriesResponse>(
      `/api/v1/hub/memories?${qs.toString()}`,
      { headers, signal },
    );
    return data;
  }

  async createMemory(
    tenantId: string,
    projectId: string | null,
    payload: CreateMemoryPayload,
  ): Promise<CreateMemoryResult> {
    const headers: Record<string, string> = { "X-Tenant-Id": tenantId };
    if (projectId) headers["X-Project-Id"] = projectId;
    const { data } = await this.request<CreateMemoryResult>("/api/v1/hub/memories", {
      method: "POST",
      headers,
      body: payload,
    });
    return data;
  }

  async searchMemories(
    tenantId: string,
    projectId: string | null,
    params: {
      q: string;
      scope?: MemoryScope | "all";
      module?: MemoryModule | "all";
      memory_type?: MemoryType | "all";
      limit?: number;
      record_access?: boolean;
    },
  ): Promise<SearchMemoriesResponse> {
    const qs = new URLSearchParams({ q: params.q });
    if (params.scope) qs.set("scope", params.scope);
    if (params.module) qs.set("module", params.module);
    if (params.memory_type) qs.set("memory_type", params.memory_type);
    if (params.limit) qs.set("limit", String(params.limit));
    if (params.record_access) qs.set("record_access", "true");
    const headers: Record<string, string> = { "X-Tenant-Id": tenantId };
    if (projectId) headers["X-Project-Id"] = projectId;
    const { data } = await this.request<SearchMemoriesResponse>(
      `/api/v1/hub/memories/search?${qs.toString()}`,
      { headers },
    );
    return data;
  }

  async updateMemory(
    tenantId: string,
    projectId: string | null,
    memId: string,
    payload: UpdateMemoryPayload,
  ): Promise<LongTermMemoryItem> {
    const headers: Record<string, string> = { "X-Tenant-Id": tenantId };
    if (projectId) headers["X-Project-Id"] = projectId;
    const { data } = await this.request<LongTermMemoryItem>(
      `/api/v1/hub/memories/${encodeURIComponent(memId)}`,
      {
        method: "PATCH",
        headers,
        body: payload,
      },
    );
    return data;
  }

  async deleteMemory(
    tenantId: string,
    projectId: string | null,
    memId: string,
  ): Promise<void> {
    const headers: Record<string, string> = { "X-Tenant-Id": tenantId };
    if (projectId) headers["X-Project-Id"] = projectId;
    await this.request<{ deleted: boolean }>(
      `/api/v1/hub/memories/${encodeURIComponent(memId)}`,
      {
        method: "DELETE",
        headers,
      },
    );
  }

  async promoteMemoryToProject(
    projectId: string,
    memId: string,
  ): Promise<CreateMemoryResult> {
    const { data } = await this.request<CreateMemoryResult>(
      `/api/v1/hub/memories/${encodeURIComponent(memId)}/promote`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId },
      },
    );
    return data;
  }

  async extractMemoriesFromRun(
    projectId: string,
    runId: string,
    scope: MemoryScope = "user",
  ): Promise<ExtractFromRunResult> {
    const { data } = await this.request<ExtractFromRunResult>(
      "/api/v1/hub/memories/extract-from-run",
      {
        method: "POST",
        headers: { "X-Project-Id": projectId },
        body: { run_id: runId, scope },
      },
    );
    return data;
  }

  // =========================================================================
  // AgentOps Trace Center & Real MCP Tool Execution / Approvals
  // =========================================================================

  async startAgentRun(
    projectId: string,
    agentId: string,
    payload: StartAgentRunPayload,
  ): Promise<AgentRunTraceDetail> {
    const { data } = await this.request<AgentRunTraceDetail>(
      `/api/v1/hub/agents/${encodeURIComponent(agentId)}/runs`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId },
        body: payload,
      },
    );
    return data;
  }

  async listAgentRuns(
    projectId: string,
    params: { status?: string; agentId?: string; q?: string; limit?: number } = {},
    signal?: AbortSignal,
  ): Promise<ListAgentRunsResponse> {
    const qs = new URLSearchParams();
    if (params.status && params.status !== "all") qs.set("status", params.status);
    if (params.agentId) qs.set("agent_id", params.agentId);
    if (params.q?.trim()) qs.set("q", params.q.trim());
    if (params.limit) qs.set("limit", String(params.limit));
    const suffix = qs.toString() ? `?${qs.toString()}` : "";
    const { data } = await this.request<ListAgentRunsResponse>(
      `/api/v1/ops/traces/runs${suffix}`,
      {
        headers: { "X-Project-Id": projectId },
        signal,
      },
    );
    return data;
  }

  async getAgentRunTrace(
    projectId: string,
    runId: string,
    signal?: AbortSignal,
  ): Promise<AgentRunTraceDetail> {
    const { data } = await this.request<AgentRunTraceDetail>(
      `/api/v1/ops/traces/runs/${encodeURIComponent(runId)}`,
      {
        headers: { "X-Project-Id": projectId },
        signal,
      },
    );
    return data;
  }

  async decideAgentToolApproval(
    projectId: string,
    runId: string,
    approvalId: string,
    decision: "approve" | "reject",
    note = "",
  ): Promise<AgentRunTraceDetail> {
    const { data } = await this.request<AgentRunTraceDetail>(
      `/api/v1/ops/traces/runs/${encodeURIComponent(runId)}/approvals/${encodeURIComponent(approvalId)}/decide`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId },
        body: { decision, note },
      },
    );
    return data;
  }

  async previewAgentCheckpoint(
    projectId: string,
    runId: string,
    step: number,
    signal?: AbortSignal,
  ): Promise<AgentCheckpointPreview> {
    const { data } = await this.request<AgentCheckpointPreview>(
      `/api/v1/ops/traces/runs/${encodeURIComponent(runId)}/checkpoints/${step}/preview`,
      { method: "POST", headers: { "X-Project-Id": projectId }, signal },
    );
    return data;
  }

  async diagnoseDeviceFailure(
    projectId: string,
    runId: string,
    signal?: AbortSignal,
  ): Promise<DeviceFailureDiagnosis> {
    const { data } = await this.request<DeviceFailureDiagnosis>(
      `/api/v1/device-agent/runs/${encodeURIComponent(runId)}/diagnosis`,
      { method: "POST", headers: { "X-Project-Id": projectId }, signal },
    );
    return data;
  }

  async runWasmAssertion(
    projectId: string,
    module: string,
    document: unknown,
    signal?: AbortSignal,
  ): Promise<import("./types").WasmAssertionResult> {
    const { data } = await this.request<import("./types").WasmAssertionResult>(
      "/api/v1/device-agent/wasm-assertions",
      { method: "POST", headers: { "X-Project-Id": projectId }, body: { module_b64: module, document }, signal },
    );
    return data;
  }

  async evaluateAgentTrace(
    projectId: string,
    runId: string,
    criteria: { expected_response: string; expected_tools?: string[]; threshold: number },
    signal?: AbortSignal,
  ): Promise<AgentTraceEvaluation> {
    const { data } = await this.request<AgentTraceEvaluation>(
      `/api/v1/ops/traces/runs/${encodeURIComponent(runId)}/evaluations`,
      { method: "POST", headers: { "X-Project-Id": projectId }, body: criteria, signal },
    );
    return data;
  }

  async resumeAgentRunWithGuidance(
    projectId: string,
    runId: string,
    guidanceHint: string,
  ): Promise<AgentRunTraceDetail> {
    const { data } = await this.request<AgentRunTraceDetail>(
      `/api/v1/ops/traces/runs/${encodeURIComponent(runId)}/resume`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId },
        body: { guidance_hint: guidanceHint },
      },
    );
    return data;
  }

  async updateAgentRunVisibility(
    projectId: string,
    runId: string,
    visibilityScope: "private" | "project",
  ): Promise<AgentRunTraceDetail> {
    const { data } = await this.request<AgentRunTraceDetail>(
      `/api/v1/ops/traces/runs/${encodeURIComponent(runId)}/share`,
      {
        method: "POST",
        headers: { "X-Project-Id": projectId },
        body: { visibility_scope: visibilityScope },
      },
    );
    return data;
  }
}
