import type {
  AgentItem,
  ApplyCaseProposalPayload,
  ApproveBaselinePayload,
  ApproveBaselineResult,
  AuthorizedCodeWorkspace,
  BatchExecuteResult,
  CaseChangeProposal,
  CaseEditSession,
  CasePreflightResult,
  ChatMessageItem,
  CodingCliCandidate,
  CreateCaseEditSessionPayload,
  CreateTestCredentialPayload,
  DependencyHealthItem,
  DeviceFailureDiagnosis,
  DevicePrivacyHygienePolicy,
  DiscoverRemoteModelsPayload,
  DiscoverRemoteModelsResult,
  EdgeRevokeResult,
  EngineEvent,
  ExecuteBatchTestPayload,
  ExecuteDeviceTestPayload,
  ExecuteTestDataPlanPayload,
  ExecuteWebTestPayload,
  ExportRunReportResult,
  FeishuBotItem,
  FeishuBotProbeResult,
  GenerateTestDataPlanPayload,
  HostProvisionReport,
  ImportFeishuAccountsPayload,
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
  ProposalApplyResult,
  PublishDataPlanFeishuPayload,
  PublishDataPlanFeishuResult,
  QueueImportJobPayload,
  RequirementBaselineItem,
  RequirementImportJob,
  RequirementItem,
  ResplitRequirementPayload,
  SendCaseEditMessagePayload,
  SendChatMessageResponse,
  SkillItem,
  SplitFeishuDocPayload,
  SplitRequirementPayload,
  StoragePathsInfo,
  SyncOperationItem,
  TestAccountBinding,
  TestBatchSummary,
  TestCaseItem,
  TestCaseRevisionItem,
  TestCredentialItem,
  TestDataItem,
  TestDataPlan,
  TestDataPlanDetail,
  TestRunDetail,
  TestRunSummary,
  UpsertAgentPayload,
  UpsertFeishuBotPayload,
  UpsertLlmModelPayload,
  UpsertMcpServerPayload,
  UpsertSkillPayload,
  UpsertTestCasePayload,
  UpsertTestDataItemPayload,
  ViewportControlAction,
  WasmAssertionPayload,
  WasmAssertionResult,
} from "../lib/types";

/**
 * 纯本地桌面端平台适配器接口。
 * 共享业务组件严禁直接引入 @tauri-apps/api，所有本地引擎与硬件能力统一通过 usePlatformAdapter() 访问。
 */
export interface PlatformAdapter {
  readonly runtimeType: "desktop";

  storage: {
    getPaths(): Promise<StoragePathsInfo>;
    exportFile(filename: string, content: string): Promise<string>;
    saveCustomScript(relativePath: string, content: string): Promise<string>;
  };

  devices: {
    getRuntimeStatus(): Promise<LocalRuntimeStatus>;
    listLocalDevices(): Promise<LocalDeviceSummary[]>;
    captureDevice(opts: {
      edgeRef: string;
      platform?: string;
      includeUiTree?: boolean;
      maxWidth?: number;
    }): Promise<LocalDeviceObservation>;
    controlDevice(opts: {
      edgeRef: string;
      platform?: string;
      command: ViewportControlAction;
    }): Promise<LocalDeviceActionResult>;
    listDeviceApps(edgeRef: string, platform?: string): Promise<string[]>;
    updateDevicePolicy(opts: {
      edgeRef: string;
      allowSchedule: boolean;
      visibilityScope: "owner_only" | "local";
      privacyPolicy: DevicePrivacyHygienePolicy;
    }): Promise<void>;
    ownerForceRevoke(edgeRef: string, reason: string): Promise<EdgeRevokeResult>;
    listAuthorizedWorkspaces(): Promise<AuthorizedCodeWorkspace[]>;
    pickAndAuthorizeCodeDirectory(
      isolationMode: "git_worktree" | "snapshot" | "read_only",
    ): Promise<AuthorizedCodeWorkspace | null>;
    runEnvironmentDoctor(): Promise<DependencyHealthItem[]>;
    inspectHostReadiness(): Promise<HostProvisionReport>;
    autoProvisionAndDebug(opts: {
      installMissing: boolean;
      requestedPlatforms?: string[];
    }): Promise<HostProvisionReport>;
    discoverCodingClis(): Promise<CodingCliCandidate[]>;
    setPreventHostSleep(enabled: boolean): Promise<boolean>;
  };

  models: {
    list(): Promise<LlmModelItem[]>;
    create(payload: UpsertLlmModelPayload): Promise<LlmModelItem>;
    update(id: string, payload: UpsertLlmModelPayload): Promise<LlmModelItem>;
    setDefault(id: string): Promise<LlmModelItem>;
    delete(id: string): Promise<void>;
    probe(id: string): Promise<ModelProbeResult>;
    discoverRemote(payload: DiscoverRemoteModelsPayload): Promise<DiscoverRemoteModelsResult>;
    runBenchmark(id: string): Promise<ModelBenchmarkResult>;
    latestBenchmark(id: string): Promise<ModelBenchmarkResult | null>;
  };

  skills: {
    list(): Promise<SkillItem[]>;
    create(payload: UpsertSkillPayload): Promise<SkillItem>;
    update(id: string, payload: UpsertSkillPayload): Promise<SkillItem>;
    delete(id: string): Promise<void>;
    pickAndImportArchive(opts?: {
      defaultCategory?: string | null;
      overwriteExisting?: boolean;
    }): Promise<ImportSkillArchiveResult | null>;
    importArchiveBase64(opts: {
      filename: string;
      dataB64: string;
      defaultCategory?: string | null;
      overwriteExisting?: boolean;
    }): Promise<ImportSkillArchiveResult>;
  };

  mcps: {
    list(): Promise<McpServerItem[]>;
    create(payload: UpsertMcpServerPayload): Promise<McpServerItem>;
    update(id: string, payload: UpsertMcpServerPayload): Promise<McpServerItem>;
    delete(id: string): Promise<void>;
    probe(payload: {
      server_id?: string | null;
      endpoint_url: string;
      credential?: string | null;
    }): Promise<McpProbeResult>;
  };

  agents: {
    list(): Promise<AgentItem[]>;
    create(payload: UpsertAgentPayload): Promise<AgentItem>;
    update(id: string, payload: UpsertAgentPayload): Promise<AgentItem>;
    clone(id: string): Promise<AgentItem>;
    setEnabled(id: string, enabled: boolean): Promise<AgentItem>;
    delete(id: string): Promise<void>;
    bindFeishuBot(agentId: string, feishuBotId: string | null): Promise<AgentItem>;
  };

  feishuBots: {
    list(): Promise<FeishuBotItem[]>;
    create(payload: UpsertFeishuBotPayload): Promise<FeishuBotItem>;
    update(id: string, payload: UpsertFeishuBotPayload): Promise<FeishuBotItem>;
    delete(id: string): Promise<void>;
    probe(id: string): Promise<FeishuBotProbeResult>;
    bindAgent(botId: string, agentId: string | null): Promise<FeishuBotItem>;
    connect(id: string): Promise<void>;
    disconnect(id: string): Promise<void>;
    sendTestNotification(id: string): Promise<string>;
  };

  requirements: {
    list(): Promise<RequirementItem[]>;
    split(payload: SplitRequirementPayload): Promise<RequirementItem>;
    splitFeishuDoc(payload: SplitFeishuDocPayload): Promise<RequirementItem>;
    resplit(payload: ResplitRequirementPayload): Promise<RequirementItem>;
    queueResplitJob(payload: ResplitRequirementPayload): Promise<RequirementImportJob>;
    publishFeishuMindmap(
      requirementId: string,
      feishuBotId?: string | null,
    ): Promise<RequirementItem>;
    queueImportJob(payload: QueueImportJobPayload): Promise<RequirementImportJob>;
    listImportJobs(): Promise<RequirementImportJob[]>;
    deleteImportJob(jobId: string): Promise<void>;
    clearFailedImportJobs(): Promise<number>;
    retryImportJob(jobId: string, payload: QueueImportJobPayload): Promise<RequirementImportJob>;
    approveBaseline(payload: ApproveBaselinePayload): Promise<ApproveBaselineResult>;
    listBaselines(requirementId?: string | null): Promise<RequirementBaselineItem[]>;
    withdrawBaseline(id: string, reason: string): Promise<RequirementBaselineItem>;
    listSyncOperations(requirementId?: string | null): Promise<SyncOperationItem[]>;
    retrySyncOperation(
      operationKey: string,
      feishuBotId?: string | null,
    ): Promise<SyncOperationItem>;
    delete(id: string): Promise<void>;
    listTestCases(requirementId?: string | null): Promise<TestCaseItem[]>;
    createTestCase(payload: UpsertTestCasePayload): Promise<TestCaseItem>;
    updateTestCase(id: string, payload: UpsertTestCasePayload): Promise<TestCaseItem>;
    archiveTestCase(opts: {
      id: string;
      archived: boolean;
      expectedRevision?: number | null;
      reason?: string | null;
    }): Promise<TestCaseItem>;
    listTestCaseRevisions(id: string): Promise<TestCaseRevisionItem[]>;
    preflightTestCase(id: string): Promise<CasePreflightResult>;
    deleteTestCase(id: string): Promise<void>;
  };

  caseEdit: {
    createSession(payload: CreateCaseEditSessionPayload): Promise<CaseEditSession>;
    listSessions(requirementId: string): Promise<CaseEditSession[]>;
    getSession(sessionId: string): Promise<CaseEditSession>;
    sendMessage(payload: SendCaseEditMessagePayload): Promise<CaseEditSession>;
    applyProposal(payload: ApplyCaseProposalPayload): Promise<ProposalApplyResult>;
    rejectProposal(proposalId: string): Promise<CaseChangeProposal>;
  };

  testCredentials: {
    list(): Promise<TestCredentialItem[]>;
    create(payload: CreateTestCredentialPayload): Promise<TestCredentialItem>;
    delete(id: string): Promise<void>;
  };

  testData: {
    listPlans(requirementId?: string | null): Promise<TestDataPlan[]>;
    getPlan(planId: string): Promise<TestDataPlanDetail>;
    deletePlan(planId: string): Promise<void>;
    importFeishuAccounts(
      payload: ImportFeishuAccountsPayload,
    ): Promise<ImportFeishuAccountsResult>;
    generatePlan(payload: GenerateTestDataPlanPayload): Promise<TestDataPlanDetail>;
    upsertItem(planId: string, payload: UpsertTestDataItemPayload): Promise<TestDataItem>;
    updateAccounts(
      planId: string,
      bindings: TestAccountBinding[],
    ): Promise<TestDataPlanDetail>;
    deleteItem(planId: string, itemId: string): Promise<void>;
    executePlan(payload: ExecuteTestDataPlanPayload): Promise<TestDataPlanDetail>;
    startExecutePlan(payload: ExecuteTestDataPlanPayload): Promise<TestDataPlanDetail>;
    cancelPlan(planId: string): Promise<boolean>;
    publishFeishu(payload: PublishDataPlanFeishuPayload): Promise<PublishDataPlanFeishuResult>;
  };

  testRuns: {
    list(limit?: number): Promise<TestRunSummary[]>;
    detail(runId: string): Promise<TestRunDetail>;
    executeWeb(payload: ExecuteWebTestPayload): Promise<TestRunDetail>;
    executeDevice(payload: ExecuteDeviceTestPayload): Promise<TestRunDetail>;
    executeBatch(payload: ExecuteBatchTestPayload): Promise<BatchExecuteResult>;
    startBatch(payload: ExecuteBatchTestPayload): Promise<TestBatchSummary>;
    listBatches(limit?: number): Promise<TestBatchSummary[]>;
    getBatch(batchId: string): Promise<TestBatchSummary>;
    cancelBatch(batchId: string): Promise<boolean>;
    cancel(runId: string): Promise<boolean>;
    diagnoseFailure(runId: string): Promise<DeviceFailureDiagnosis>;
    exportReport(runId: string, format: "json" | "markdown"): Promise<ExportRunReportResult>;
    runWasmAssertion(payload: WasmAssertionPayload): Promise<WasmAssertionResult>;
    delete(runId: string): Promise<void>;
  };

  chat: {
    listMessages(agentId: string): Promise<ChatMessageItem[]>;
    sendMessage(agentId: string, content: string): Promise<SendChatMessageResponse>;
    clearMessages(agentId: string): Promise<void>;
  };

  events: {
    subscribe(handler: (evt: EngineEvent) => void): Promise<() => void>;
  };

  system: {
    openExternalUrl(url: string): Promise<void>;
    openLocalPath(path?: string): Promise<void>;
  };
}
