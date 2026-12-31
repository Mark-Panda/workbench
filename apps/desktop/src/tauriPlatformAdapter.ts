import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type {
  AgentItem,
  ApproveBaselineResult,
  AuthorizedCodeWorkspace,
  BatchExecuteResult,
  CaseChangeProposal,
  CaseEditSession,
  CasePreflightResult,
  ChatMessageItem,
  CodingCliCandidate,
  DependencyHealthItem,
  DeviceFailureDiagnosis,
  DiscoverRemoteModelsResult,
  EdgeRevokeResult,
  EngineEvent,
  ExportRunReportResult,
  FeishuBotItem,
  FeishuBotProbeResult,
  HostProvisionReport,
  ImportFeishuAccountsResult,
  ImportSkillArchiveResult,
  LlmModelItem,
  LocalDeviceActionResult,
  LocalDeviceObservation,
  LocalDeviceSummary,
  LocalRuntimeStatus,
  McpProbeResult,
  McpServerItem,
  ModelBenchmarkResult,
  ModelProbeResult,
  PlatformAdapter,
  ProposalApplyResult,
  PublishDataPlanFeishuResult,
  RequirementBaselineItem,
  RequirementImportJob,
  RequirementItem,
  SendChatMessageResponse,
  SkillItem,
  StoragePathsInfo,
  SyncOperationItem,
  TestBatchSummary,
  TestCaseItem,
  TestCaseRevisionItem,
  TestCredentialItem,
  TestDataItem,
  TestDataPlan,
  TestDataPlanDetail,
  TestRunDetail,
  TestRunSummary,
  WasmAssertionResult,
} from "@ai-workbench/workbench-ui";

function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/**
 * Tauri v2 纯本地桌面端平台适配器（唯一允许调用 @tauri-apps/api 的薄适配层）。
 * 零云端服务、零登录鉴权、直接调用本机 Rust SQLite 引擎与硬件运行时。
 */
export function createTauriPlatformAdapter(): PlatformAdapter {
  return {
    runtimeType: "desktop",

    storage: {
      getPaths: () => invoke<StoragePathsInfo>("storage_get_paths"),
      exportFile: (filename, content) =>
        invoke<string>("storage_export_file", { filename, content }),
      saveCustomScript: (relativePath, content) =>
        invoke<string>("storage_save_custom_script", { relativePath, content }),
    },

    devices: {
      getRuntimeStatus: () => invoke<LocalRuntimeStatus>("edge_get_runtime_status"),
      listLocalDevices: () => invoke<LocalDeviceSummary[]>("edge_list_local_devices"),
      captureDevice: (opts) =>
        invoke<LocalDeviceObservation>("edge_capture_device", {
          payload: {
            edge_ref: opts.edgeRef,
            platform: opts.platform ?? null,
            include_ui_tree: opts.includeUiTree ?? true,
            max_width: opts.maxWidth ?? 960,
          },
        }),
      controlDevice: (opts) =>
        invoke<LocalDeviceActionResult>("edge_control_device", {
          payload: {
            edge_ref: opts.edgeRef,
            platform: opts.platform ?? null,
            command: opts.command,
          },
        }),
      listDeviceApps: (edgeRef, platform) =>
        invoke<string[]>("edge_list_device_apps", {
          edgeRef,
          platform: platform ?? null,
        }),
      updateDevicePolicy: async (opts) => {
        await invoke("edge_update_device_policy", {
          payload: {
            edge_ref: opts.edgeRef,
            allow_schedule: opts.allowSchedule,
            visibility_scope: opts.visibilityScope,
            privacy_policy: opts.privacyPolicy,
          },
        });
      },
      ownerForceRevoke: (edgeRef, reason) =>
        invoke<EdgeRevokeResult>("edge_owner_force_revoke", {
          payload: { edge_ref: edgeRef, reason },
        }),
      listAuthorizedWorkspaces: () =>
        invoke<AuthorizedCodeWorkspace[]>("edge_list_authorized_workspaces"),
      pickAndAuthorizeCodeDirectory: (isolationMode) =>
        invoke<AuthorizedCodeWorkspace | null>("edge_pick_and_authorize_code_dir", {
          isolationMode,
        }),
      runEnvironmentDoctor: () => invoke<DependencyHealthItem[]>("edge_run_env_doctor"),
      inspectHostReadiness: () => invoke<HostProvisionReport>("edge_inspect_host_readiness"),
      autoProvisionAndDebug: (opts) =>
        invoke<HostProvisionReport>("edge_auto_provision_and_debug", {
          installMissing: opts.installMissing,
          requestedPlatforms: opts.requestedPlatforms ?? [],
        }),
      discoverCodingClis: () => invoke<CodingCliCandidate[]>("edge_discover_coding_clis"),
      setPreventHostSleep: (enabled) => invoke<boolean>("edge_set_sleep_inhibitor", { enabled }),
    },

    models: {
      list: () => invoke<LlmModelItem[]>("models_list"),
      create: (payload) => invoke<LlmModelItem>("models_create", { payload }),
      update: (id, payload) => invoke<LlmModelItem>("models_update", { id, payload }),
      setDefault: (id) => invoke<LlmModelItem>("models_set_default", { id }),
      delete: (id) => invoke<void>("models_delete", { id }),
      probe: (id) => invoke<ModelProbeResult>("models_probe", { id }),
      discoverRemote: (payload) =>
        invoke<DiscoverRemoteModelsResult>("models_discover_remote", { payload }),
      runBenchmark: (id) => invoke<ModelBenchmarkResult>("models_run_benchmark", { id }),
      latestBenchmark: (id) =>
        invoke<ModelBenchmarkResult | null>("models_latest_benchmark", { id }),
    },

    skills: {
      list: () => invoke<SkillItem[]>("skills_list"),
      create: (payload) => invoke<SkillItem>("skills_create", { payload }),
      update: (id, payload) => invoke<SkillItem>("skills_update", { id, payload }),
      delete: (id) => invoke<void>("skills_delete", { id }),
      pickAndImportArchive: (opts) =>
        invoke<ImportSkillArchiveResult | null>("skills_pick_and_import_archive", {
          defaultCategory: opts?.defaultCategory ?? null,
          overwriteExisting: opts?.overwriteExisting ?? true,
        }),
      importArchiveBase64: (opts) =>
        invoke<ImportSkillArchiveResult>("skills_import_archive_base64", {
          filename: opts.filename,
          dataB64: opts.dataB64,
          defaultCategory: opts.defaultCategory ?? null,
          overwriteExisting: opts.overwriteExisting ?? true,
        }),
    },

    mcps: {
      list: () => invoke<McpServerItem[]>("mcp_list"),
      create: (payload) => invoke<McpServerItem>("mcp_create", { payload }),
      update: (id, payload) => invoke<McpServerItem>("mcp_update", { id, payload }),
      delete: (id) => invoke<void>("mcp_delete", { id }),
      probe: (payload) => invoke<McpProbeResult>("mcp_probe", { payload }),
    },

    agents: {
      list: () => invoke<AgentItem[]>("agents_list"),
      create: (payload) => invoke<AgentItem>("agents_create", { payload }),
      update: (id, payload) => invoke<AgentItem>("agents_update", { id, payload }),
      clone: (id) => invoke<AgentItem>("agents_clone", { id }),
      setEnabled: (id, enabled) => invoke<AgentItem>("agents_set_enabled", { id, enabled }),
      delete: (id) => invoke<void>("agents_delete", { id }),
      bindFeishuBot: (agentId, feishuBotId) =>
        invoke<AgentItem>("agents_bind_feishu_bot", {
          agentId,
          feishuBotId,
        }),
    },

    feishuBots: {
      list: () => invoke<FeishuBotItem[]>("feishu_bots_list"),
      create: (payload) => invoke<FeishuBotItem>("feishu_bots_create", { payload }),
      update: (id, payload) => invoke<FeishuBotItem>("feishu_bots_update", { id, payload }),
      delete: (id) => invoke<void>("feishu_bots_delete", { id }),
      probe: (id) => invoke<FeishuBotProbeResult>("feishu_bots_probe", { id }),
      bindAgent: (botId, agentId) =>
        invoke<FeishuBotItem>("feishu_bots_bind_agent", {
          botId,
          agentId,
        }),
      connect: (id) => invoke<void>("feishu_bots_connect", { id }),
      disconnect: (id) => invoke<void>("feishu_bots_disconnect", { id }),
      sendTestNotification: (id) =>
        invoke<string>("feishu_bots_send_test_notification", { id }),
    },

    requirements: {
      list: () => invoke<RequirementItem[]>("requirements_list"),
      split: (payload) => invoke<RequirementItem>("requirements_split", { payload }),
      splitFeishuDoc: (payload) =>
        invoke<RequirementItem>("requirements_split_feishu_doc", { payload }),
      resplit: (payload) => invoke<RequirementItem>("requirements_resplit", { payload }),
      queueResplitJob: (payload) =>
        invoke<RequirementImportJob>("requirements_queue_resplit_job", { payload }),
      publishFeishuMindmap: (requirementId, feishuBotId) =>
        invoke<RequirementItem>("requirements_publish_feishu_mindmap", {
          requirementId,
          feishuBotId: feishuBotId ?? null,
        }),
      queueImportJob: (payload) =>
        invoke<RequirementImportJob>("requirements_queue_import_job", { payload }),
      listImportJobs: () => invoke<RequirementImportJob[]>("requirements_list_import_jobs"),
      deleteImportJob: (jobId) =>
        invoke<void>("requirements_delete_import_job", { jobId }),
      clearFailedImportJobs: () =>
        invoke<number>("requirements_clear_failed_import_jobs"),
      retryImportJob: (jobId, payload) =>
        invoke<RequirementImportJob>("requirements_retry_import_job", { jobId, payload }),
      approveBaseline: (payload) =>
        invoke<ApproveBaselineResult>("requirements_approve_baseline", { payload }),
      listBaselines: (requirementId) =>
        invoke<RequirementBaselineItem[]>("requirements_list_baselines", {
          requirementId: requirementId ?? null,
        }),
      withdrawBaseline: (id, reason) =>
        invoke<RequirementBaselineItem>("requirements_withdraw_baseline", { id, reason }),
      listSyncOperations: (requirementId) =>
        invoke<SyncOperationItem[]>("requirements_list_sync_operations", {
          requirementId: requirementId ?? null,
        }),
      retrySyncOperation: (operationKey, feishuBotId) =>
        invoke<SyncOperationItem>("requirements_retry_sync_operation", {
          operationKey,
          feishuBotId: feishuBotId ?? null,
        }),
      delete: (id) => invoke<void>("requirements_delete", { id }),
      listTestCases: (requirementId) =>
        invoke<TestCaseItem[]>("test_cases_list", {
          requirementId: requirementId ?? null,
        }),
      createTestCase: (payload) => invoke<TestCaseItem>("test_cases_create", { payload }),
      updateTestCase: (id, payload) => invoke<TestCaseItem>("test_cases_update", { id, payload }),
      archiveTestCase: (opts) =>
        invoke<TestCaseItem>("test_cases_archive", {
          id: opts.id,
          archived: opts.archived,
          expectedRevision: opts.expectedRevision ?? null,
          reason: opts.reason ?? null,
        }),
      listTestCaseRevisions: (id) => invoke<TestCaseRevisionItem[]>("test_cases_revisions", { id }),
      preflightTestCase: (id) => invoke<CasePreflightResult>("test_cases_preflight", { id }),
      deleteTestCase: (id) => invoke<void>("test_cases_delete", { id }),
    },

    caseEdit: {
      createSession: (payload) =>
        invoke<CaseEditSession>("case_edit_create_session", { payload }),
      listSessions: (requirementId) =>
        invoke<CaseEditSession[]>("case_edit_list_sessions", { requirementId }),
      getSession: (sessionId) =>
        invoke<CaseEditSession>("case_edit_get_session", { sessionId }),
      sendMessage: (payload) => invoke<CaseEditSession>("case_edit_send_message", { payload }),
      applyProposal: (payload) =>
        invoke<ProposalApplyResult>("case_edit_apply_proposal", { payload }),
      rejectProposal: (proposalId) =>
        invoke<CaseChangeProposal>("case_edit_reject_proposal", { proposalId }),
    },

    testCredentials: {
      list: () => invoke<TestCredentialItem[]>("test_credentials_list"),
      create: (payload) => invoke<TestCredentialItem>("test_credentials_create", { payload }),
      delete: (id) => invoke<void>("test_credentials_delete", { id }),
    },

    testData: {
      listPlans: (requirementId) =>
        invoke<TestDataPlan[]>("test_data_list_plans", {
          requirementId: requirementId ?? null,
        }),
      getPlan: (planId) => invoke<TestDataPlanDetail>("test_data_get_plan", { planId }),
      deletePlan: (planId) => invoke<void>("test_data_delete_plan", { planId }),
      importFeishuAccounts: (payload) =>
        invoke<ImportFeishuAccountsResult>("test_data_import_feishu_accounts", { payload }),
      generatePlan: (payload) =>
        invoke<TestDataPlanDetail>("test_data_generate_plan", { payload }),
      upsertItem: (planId, payload) =>
        invoke<TestDataItem>("test_data_upsert_item", { planId, payload }),
      updateAccounts: (planId, bindings) =>
        invoke<TestDataPlanDetail>("test_data_update_accounts", { planId, bindings }),
      deleteItem: (planId, itemId) =>
        invoke<void>("test_data_delete_item", { planId, itemId }),
      executePlan: (payload) =>
        invoke<TestDataPlanDetail>("test_data_execute_plan", { payload }),
      startExecutePlan: (payload) =>
        invoke<TestDataPlanDetail>("test_data_start_execute_plan", { payload }),
      cancelPlan: (planId) => invoke<boolean>("test_data_cancel_plan", { planId }),
      publishFeishu: (payload) =>
        invoke<PublishDataPlanFeishuResult>("test_data_publish_feishu", { payload }),
    },

    testRuns: {
      list: (limit) => invoke<TestRunSummary[]>("test_runs_list", { limit: limit ?? 50 }),
      detail: (runId) => invoke<TestRunDetail>("test_runs_detail", { runId }),
      executeWeb: (payload) => invoke<TestRunDetail>("test_runs_execute_web", { payload }),
      executeDevice: (payload) => invoke<TestRunDetail>("test_runs_execute_device", { payload }),
      executeBatch: (payload) =>
        invoke<BatchExecuteResult>("test_runs_execute_batch", { payload }),
      startBatch: (payload) => invoke<TestBatchSummary>("test_runs_start_batch", { payload }),
      listBatches: (limit) =>
        invoke<TestBatchSummary[]>("test_runs_list_batches", { limit: limit ?? 30 }),
      getBatch: (batchId) => invoke<TestBatchSummary>("test_runs_get_batch", { batchId }),
      cancelBatch: (batchId) => invoke<boolean>("test_runs_cancel_batch", { batchId }),
      cancel: (runId) => invoke<boolean>("test_runs_cancel", { runId }),
      diagnoseFailure: (runId) =>
        invoke<DeviceFailureDiagnosis>("test_runs_diagnose_failure", { runId }),
      exportReport: (runId, format) =>
        invoke<ExportRunReportResult>("test_runs_export_report", { runId, format }),
      runWasmAssertion: (payload) =>
        invoke<WasmAssertionResult>("test_runs_wasm_assertion", { payload }),
      delete: (runId) => invoke<void>("test_runs_delete", { runId }),
    },

    chat: {
      listMessages: (agentId) => invoke<ChatMessageItem[]>("chat_list_messages", { agentId }),
      sendMessage: (agentId, content) =>
        invoke<SendChatMessageResponse>("chat_send_message", { agentId, content }),
      clearMessages: (agentId) => invoke<void>("chat_clear_messages", { agentId }),
    },

    events: {
      async subscribe(handler) {
        if (!isTauriRuntime()) {
          return () => {};
        }
        const unlisten = await listen<EngineEvent>("workbench:engine-event", (event) => {
          handler(event.payload);
        });
        return unlisten;
      },
    },

    system: {
      async openExternalUrl(url: string) {
        if (isTauriRuntime()) {
          await invoke("system_open_external_url", { url });
        } else {
          window.open(url, "_blank", "noopener,noreferrer");
        }
      },
      async openLocalPath(path?: string) {
        if (isTauriRuntime()) {
          await invoke("system_open_local_path", { path: path ?? "" });
        }
      },
    },
  };
}
