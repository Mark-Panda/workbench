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

export interface StoragePathsInfo {
  root_dir: string;
  data_dir: string;
  artifacts_dir: string;
  scripts_builtin_dir: string;
  scripts_custom_dir: string;
  skills_dir: string;
  exports_dir: string;
  tmp_dir: string;
  workspace_dir: string;
}

export interface LocalRuntimeStatus {
  mode: string;
  prevent_sleep: boolean;
  os_type: string;
  hostname: string;
  local_device_count: number;
}

export interface DependencyHealthItem {
  id: string;
  name: string;
  status: string;
  version: string | null;
  detail: string;
}

export interface HostPackageCheckItem {
  id: string;
  name: string;
  target_platform: string;
  required_for_connected: boolean;
  status: "ready" | "missing" | "needs_authorization" | string;
  installed_path: string | null;
  version: string | null;
  auto_installable: boolean;
  detail: string;
}

export interface DeviceDebugCheckStep {
  check_name: string;
  ok: boolean;
  detail: string;
}

export interface DeviceAutoDebugReport {
  edge_ref: string;
  display_name: string;
  platform: string;
  comm_ok: boolean;
  action_taken: string;
  next_hint: string | null;
  checks: DeviceDebugCheckStep[];
}

export interface HostProvisionReport {
  connected_platforms: string[];
  packages: HostPackageCheckItem[];
  installed_actions: string[];
  device_reports: DeviceAutoDebugReport[];
  all_connected_ready: boolean;
  summary: string;
}

export type CodingCliKind = "claude_code" | "codex" | "gemini_cli" | "open_code";

export interface CodingCliCandidate {
  kind: CodingCliKind;
  acp_entrypoint_detected: boolean;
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

export interface PrunedUiNode {
  ref_id: string;
  role: string;
  text: string;
  content_desc: string;
  resource_id: string;
  clickable: boolean;
  bounds: [number, number, number, number];
  center_x: number;
  center_y: number;
}

export interface LocalDeviceObservation {
  edge_ref: string;
  ok: boolean;
  width: number;
  height: number;
  mime_type: string;
  image_b64: string;
  dhash_hex: string;
  ui_tree: PrunedUiNode[];
  error: string | null;
}

export interface LocalDeviceActionResult {
  edge_ref: string;
  ok: boolean;
  summary: string;
  privacy_blurred: boolean;
}

export type ViewportControlAction =
  | {
      action: "manual_pointer";
      kind: string;
      from_x: number;
      from_y: number;
      to_x?: number;
      to_y?: number;
      duration_ms?: number;
    }
  | {
      action: "manual_input_text";
      text: string;
      submit?: boolean;
      clear_first?: boolean;
    }
  | {
      action: "manual_key";
      key: string;
    }
  | {
      action: "navigate_url";
      url: string;
      reuse_single_tab?: boolean;
    }
  | {
      action: "launch_app";
      bundle_name: string;
      ability_name?: string;
    };

// ============================================================================
// 模型配置
// ============================================================================

export type LlmProviderType =
  | "openai_compatible"
  | "deepseek"
  | "anthropic"
  | "gemini"
  | "ollama"
  | "openrouter"
  | "typesafe_jev";

export type ModelCapability =
  | "chat"
  | "vision"
  | "realtime"
  | "code"
  | "embedding"
  | "decision";

export interface LlmModelItem {
  id: string;
  name: string;
  provider: LlmProviderType | string;
  base_url: string;
  model_name: string;
  api_key_present: boolean;
  supports_vision: boolean;
  capabilities: ModelCapability[];
  embedding_dimensions: number | null;
  embedding_space_key: string | null;
  is_default: boolean;
  enabled: boolean;
  created_at: string;
  updated_at: string;
}

export interface UpsertLlmModelPayload {
  name: string;
  provider: LlmProviderType | string;
  base_url: string;
  model_name: string;
  api_key?: string;
  supports_vision: boolean;
  capabilities?: ModelCapability[];
  embedding_dimensions?: number | null;
  embedding_space_key?: string | null;
  is_default: boolean;
  enabled: boolean;
}

export interface DiscoverRemoteModelsPayload {
  provider: LlmProviderType | string;
  base_url: string;
  api_key?: string;
  saved_model_id?: string | null;
}

export interface DiscoveredModelItem {
  upstream_model_id: string;
  display_name: string;
  owned_by: string | null;
  supported_endpoint_types: string[];
  capabilities: ModelCapability[];
  capability_reason: string;
  embedding_dimensions: number | null;
  embedding_space_key: string | null;
  already_added: boolean;
}

export interface DiscoverRemoteModelsResult {
  provider: string;
  base_url: string;
  fetched_count: number;
  latency_ms: number;
  items: DiscoveredModelItem[];
}

export interface BenchmarkCaseResult {
  case_id: string;
  passed: boolean;
  latency_ms: number;
  total_tokens: number | null;
  reason_code: string | null;
}

export interface ModelBenchmarkResult {
  id: string;
  model_id: string;
  suite_version: string;
  passed_cases: number;
  total_cases: number;
  avg_latency_ms: number;
  cases: BenchmarkCaseResult[];
  created_at: string;
}

export interface ModelProbeResult {
  ok: boolean;
  latency_ms: number;
  response_model: string | null;
  detail: string;
}

// ============================================================================
// SKILL 管理
// ============================================================================

export interface SkillItem {
  id: string;
  name: string;
  category: string;
  description: string;
  content_md: string;
  required_mcps: string[];
  bundle_dir: string | null;
  bundled_files: string[];
  enabled: boolean;
  created_at: string;
  updated_at: string;
}

export interface UpsertSkillPayload {
  name: string;
  category: string;
  description: string;
  content_md: string;
  required_mcps: string[];
  enabled: boolean;
}

export interface ImportSkillArchiveResult {
  archive_name: string;
  imported: SkillItem[];
  updated: SkillItem[];
  skipped: string[];
}

// ============================================================================
// MCP 管理
// ============================================================================

export type ToolSafetyPolicy = "read_only" | "confirm" | "blocked";

export interface McpToolSchema {
  name: string;
  description: string;
  input_schema: Record<string, unknown>;
}

export interface McpServerItem {
  id: string;
  name: string;
  transport: string;
  endpoint_url: string;
  credential_present: boolean;
  tool_policies: Record<string, string>;
  discovered_tools: McpToolSchema[];
  enabled: boolean;
  created_at: string;
  updated_at: string;
}

export interface UpsertMcpServerPayload {
  name: string;
  transport: string;
  endpoint_url: string;
  credential?: string;
  tool_policies: Record<string, string>;
  enabled: boolean;
}

export interface McpProbeResult {
  ok: boolean;
  server_name: string | null;
  server_version: string | null;
  protocol_version: string | null;
  latency_ms: number;
  tools: McpToolSchema[];
  message: string;
}

// ============================================================================
// Agent 管理（含 1-to-1 飞书机器人绑定）
// ============================================================================

export type AgentCategory = "prd" | "data_prep" | "test" | "device" | "dev" | "ops" | "general";

export interface AgentItem {
  id: string;
  name: string;
  category: AgentCategory | string;
  description: string;
  system_prompt: string;
  model_id: string | null;
  model_label: string;
  temperature: number;
  max_steps: number;
  bound_skill_ids: string[];
  bound_mcp_ids: string[];
  feishu_bot_id: string | null;
  feishu_bot_name: string | null;
  enabled: boolean;
  is_builtin: boolean;
  created_at: string;
  updated_at: string;
}

export interface UpsertAgentPayload {
  name: string;
  category: AgentCategory | string;
  description: string;
  system_prompt: string;
  model_id: string | null;
  temperature: number;
  max_steps: number;
  bound_skill_ids: string[];
  bound_mcp_ids: string[];
  feishu_bot_id: string | null;
  enabled: boolean;
}

// ============================================================================
// 飞书机器人管理（严格 1-to-1 Agent 绑定 + 长连接状态）
// ============================================================================

export interface FeishuBotConnStatus {
  bot_id: string;
  state: "stopped" | "connecting" | "connected" | "error" | string;
  endpoint_host: string | null;
  last_connected_at: string | null;
  last_event_at: string | null;
  events_received: number;
  last_error: string | null;
}

export interface FeishuBotItem {
  id: string;
  name: string;
  description: string;
  app_id: string;
  app_secret_present: boolean;
  api_base: string;
  bot_name: string | null;
  bot_open_id: string | null;
  notify_receive_id?: string | null;
  notify_receive_id_type?: string;
  enabled: boolean;
  bound_agent_id: string | null;
  bound_agent_name: string | null;
  bound_agent_category: string | null;
  connection: FeishuBotConnStatus;
  created_at: string;
  updated_at: string;
}

export interface UpsertFeishuBotPayload {
  name: string;
  description: string;
  app_id: string;
  app_secret?: string;
  api_base: string;
  notify_receive_id?: string | null;
  notify_receive_id_type?: string;
  enabled: boolean;
}

export interface FeishuBotProbeResult {
  ok: boolean;
  auth_ok: boolean;
  ws_endpoint_ok: boolean;
  bot_name: string | null;
  bot_open_id: string | null;
  ping_interval_secs: number | null;
  detail: string;
}

// ============================================================================
// 需求拆分为测试用例
// ============================================================================

export interface TestStepSpec {
  action: string;
  expected: string;
}

export interface MindmapLeafCase {
  acceptance_id: string;
  title: string;
  platform: string;
  priority: string;
  test_case_id: string | null;
  base_record_id?: string | null;
}

export interface MindmapScenario {
  title: string;
  cases: MindmapLeafCase[];
}

export interface MindmapModule {
  title: string;
  scenarios: MindmapScenario[];
}

export interface PrdCoveragePoint {
  acceptance_id: string;
  source_section: number;
  source_line?: number | null;
  source_excerpt: string;
  source_acceptance_ids: string[];
}

export interface PrdSourceCoverage {
  section_count: number;
  sections_without_testable_requirements: number;
  points: PrdCoveragePoint[];
}

export interface PrdMindmapTree {
  root: string;
  modules: MindmapModule[];
  source_coverage?: PrdSourceCoverage | null;
}

export interface TestCaseItem {
  id: string;
  requirement_id: string | null;
  acceptance_id: string;
  module_path: string;
  title: string;
  platform: string;
  priority: string;
  preconditions: string;
  target_url: string;
  steps: TestStepSpec[];
  assertion_spec: string;
  review_status: string;
  revision: number;
  archived: boolean;
  base_app_token: string | null;
  base_table_id: string | null;
  base_record_id: string | null;
  feishu_record_url: string | null;
  sync_state: string | null;
  created_at: string;
  updated_at: string;
}

export interface TestCaseRevisionItem {
  id: string;
  test_case_id: string;
  revision: number;
  title: string;
  acceptance_id: string;
  module_path: string;
  platform: string;
  priority: string;
  preconditions: string;
  target_url: string;
  steps: TestStepSpec[];
  assertion_spec: string;
  source: string;
  change_reason: string | null;
  created_at: string;
}

export interface PreflightIssue {
  code: string;
  message: string;
}

export interface CasePreflightResult {
  executable: boolean;
  normalized_assertion: string | null;
  errors: PreflightIssue[];
  warnings: PreflightIssue[];
}

export interface RequirementItem {
  id: string;
  title: string;
  source_type: string;
  source_uri: string | null;
  source_revision: string;
  split_agent_id: string | null;
  split_agent_name: string | null;
  split_mcp_audits?: AgentToolCallAudit[];
  mindmap_feishu_url: string | null;
  content_md: string;
  mindmap: PrdMindmapTree | null;
  status: string;
  cases: TestCaseItem[];
  created_at: string;
  updated_at: string;
}

export interface RequirementBaselineItem {
  id: string;
  requirement_id: string;
  baseline_no: string;
  source_revision: string;
  status: string;
  base_app_token: string;
  base_table_id: string;
  withdraw_reason: string | null;
  approved_at: string;
  updated_at: string;
}

export interface SyncOperationItem {
  operation_key: string;
  requirement_id: string | null;
  test_case_id: string | null;
  connector_id: string;
  direction: string;
  state: string;
  attempts: number;
  base_app_token: string;
  base_table_id: string;
  detail: string;
  created_at: string;
  updated_at: string;
}

export interface RequirementImportJob {
  id: string;
  source_ref: string;
  source_type: string;
  revision: string;
  platforms: string[];
  default_target_url?: string;
  feishu_bot_id?: string | null;
  agent_id?: string | null;
  state: string;
  stage: string;
  progress_message: string;
  progress_current: number;
  progress_total: number;
  progress_percent: number;
  error_message: string | null;
  requirement_id: string | null;
  created_at: string;
  updated_at: string;
}

export interface SplitRequirementPayload {
  title: string;
  content_md: string;
  source_type?: string;
  source_uri?: string | null;
  default_platform: string;
  platforms?: string[];
  default_target_url: string;
  agent_id?: string | null;
}

export interface SplitFeishuDocPayload {
  doc_url_or_token: string;
  default_platform: string;
  platforms?: string[];
  default_target_url: string;
  feishu_bot_id?: string | null;
  agent_id?: string | null;
  publish_feishu_mindmap?: boolean;
}

export interface ResplitRequirementPayload {
  requirement_id: string;
  agent_id?: string | null;
  platforms?: string[];
  publish_feishu_mindmap?: boolean;
  feishu_bot_id?: string | null;
}

export interface QueueImportJobPayload {
  doc_url_or_token: string;
  revision?: string;
  default_platform?: string;
  platforms?: string[];
  default_target_url?: string;
  feishu_bot_id?: string | null;
  agent_id?: string | null;
  publish_feishu_mindmap?: boolean;
}

export interface ApproveBaselinePayload {
  requirement_id: string;
  baseline_no: string;
  case_ids?: string[];
  base_app_token?: string;
  base_table_id?: string;
  feishu_bot_id?: string | null;
}

export interface ApproveBaselineResult {
  baseline: RequirementBaselineItem;
  synced_count: number;
  failed_count: number;
  sync_operations: SyncOperationItem[];
}

export interface UpsertTestCasePayload {
  requirement_id?: string | null;
  acceptance_id: string;
  module_path: string;
  title: string;
  platform: string;
  priority: string;
  preconditions: string;
  target_url: string;
  steps: TestStepSpec[];
  assertion_spec: string;
  review_status: string;
  expected_revision?: number | null;
  change_reason?: string | null;
}

// ============================================================================
// 对话式修改用例（Proposal-Based Case-Edit Agent）
// ============================================================================

export interface CaseContentSnapshot {
  title: string;
  acceptance_id: string;
  module_path: string;
  platform: string;
  priority: string;
  preconditions: string;
  target_url: string;
  steps: TestStepSpec[];
  assertion_spec: string;
  archived: boolean;
}

export interface ProposalItem {
  item_id: string;
  action: "create" | "update" | "archive" | string;
  case_id: string | null;
  case_title: string | null;
  base_revision: number | null;
  current_revision: number | null;
  stale: boolean;
  changed_fields: string[];
  before: CaseContentSnapshot | null;
  after: CaseContentSnapshot | null;
  change_reason: string | null;
  applied: boolean;
}

export interface CaseChangeProposal {
  id: string;
  session_id: string;
  requirement_id: string;
  summary: string;
  status: "pending" | "applied" | "partially_applied" | "rejected" | "superseded" | string;
  items: ProposalItem[];
  created_at: string;
  updated_at: string;
}

export interface CaseEditMessage {
  id: string;
  role: "user" | "assistant" | string;
  content: string;
  created_at: string;
}

export interface CaseEditSession {
  id: string;
  requirement_id: string;
  agent_id: string | null;
  scope_case_ids: string[];
  messages: CaseEditMessage[];
  proposal: CaseChangeProposal | null;
  created_at: string;
  updated_at: string;
}

export interface CreateCaseEditSessionPayload {
  requirement_id: string;
  case_ids?: string[];
  agent_id?: string | null;
}

export interface SendCaseEditMessagePayload {
  session_id: string;
  content: string;
}

export interface ApplyCaseProposalPayload {
  proposal_id: string;
  item_ids?: string[];
  allow_partial?: boolean;
}

export interface ProposalConflictItem {
  item_id: string;
  case_id: string | null;
  reason: string;
}

export interface ProposalApplyResult {
  applied_item_ids: string[];
  conflicts: ProposalConflictItem[];
  proposal: CaseChangeProposal;
}

// ============================================================================
// 本地加密测试账号库
// ============================================================================

export interface TestCredentialItem {
  id: string;
  label: string;
  target_scope: string;
  username: string;
  masked_password: string;
  notes: string;
  created_at: string;
  updated_at: string;
}

export interface CreateTestCredentialPayload {
  label: string;
  target_scope?: string;
  username: string;
  password: string;
  notes?: string;
}

// ============================================================================
// 阶段二：跨系统测试数据构造与飞书账本
// ============================================================================

export interface AgentToolCallAudit {
  tool_name: string;
  server_name: string | null;
  ok: boolean;
  duration_ms: number;
  summary: string;
}

export interface TestAccountBinding {
  role_key: string;
  role_label: string;
  environment: string;
  credential_id: string | null;
  username_display: string;
  class_or_scope: string;
  source: string;
  status: string;
  notes: string;
}

export interface TestDataItem {
  id: string;
  plan_id: string;
  seq_order: number;
  title: string;
  system_name: string;
  execution_mode: "web_ui" | "device_ui" | "hybrid" | "mcp_tool" | "manual_confirm" | string;
  target_url: string;
  target_app_bundle: string;
  required_account_role: string;
  credential_id: string | null;
  linked_case_ids: string[];
  spec_md: string;
  expected_artifact: string;
  status: "pending" | "running" | "ready" | "failed" | "skipped" | string;
  actual_result_md: string;
  tool_calls: AgentToolCallAudit[];
  evidence: string[];
  updated_at: string;
}

export interface TestDataPlan {
  id: string;
  requirement_id: string | null;
  name: string;
  environment: string;
  account_source_doc_url: string;
  agent_id: string | null;
  status: "draft" | "running" | "ready" | "partial" | "failed" | string;
  account_bindings: TestAccountBinding[];
  summary: string;
  feishu_doc_token: string | null;
  feishu_doc_url: string | null;
  feishu_synced_at: string | null;
  total_items: number;
  ready_items: number;
  failed_items: number;
  pending_items: number;
  created_at: string;
  updated_at: string;
}

export interface TestDataPlanDetail {
  plan: TestDataPlan;
  items: TestDataItem[];
  active_agent_name: string | null;
  mounted_skills_count: number;
  mounted_mcp_tools_count: number;
}

export interface ImportFeishuAccountsPayload {
  doc_url_or_token: string;
  environment?: string;
  default_password: string;
  target_scope_prefix?: string;
  feishu_bot_id?: string | null;
}

export interface ImportedAccountItem {
  credential_id: string;
  label: string;
  role_label: string;
  username: string;
  target_scope: string;
  username_placeholder: string;
  password_placeholder: string;
  created_new: boolean;
}

export interface ImportFeishuAccountsResult {
  doc_title: string;
  environment: string;
  parsed_count: number;
  created_count: number;
  reused_count: number;
  accounts: ImportedAccountItem[];
}

export interface GenerateTestDataPlanPayload {
  requirement_id: string;
  name?: string | null;
  environment?: string;
  account_source_doc_url?: string | null;
  default_password?: string | null;
  test_case_ids?: string[];
  agent_id?: string | null;
  extra_instructions?: string | null;
}

export interface UpsertTestDataItemPayload {
  id?: string | null;
  seq_order: number;
  title: string;
  system_name?: string;
  execution_mode?: string;
  target_url?: string;
  target_app_bundle?: string;
  required_account_role?: string;
  credential_id?: string | null;
  linked_case_ids?: string[];
  spec_md?: string;
  expected_artifact?: string;
  status?: string;
  actual_result_md?: string;
}

export interface ExecuteTestDataPlanPayload {
  plan_id: string;
  item_ids?: string[];
  web_target_url?: string | null;
  web_headless?: boolean;
  device_ref?: string | null;
  target_app_bundle?: string | null;
  agent_id?: string | null;
  auto_sync_feishu?: boolean;
  feishu_bot_id?: string | null;
}

export interface PublishDataPlanFeishuPayload {
  plan_id: string;
  feishu_bot_id?: string | null;
  existing_doc_token?: string | null;
  title?: string | null;
}

export interface PublishDataPlanFeishuResult {
  plan_id: string;
  feishu_doc_token: string | null;
  feishu_doc_url: string | null;
  local_export_path: string;
  synced_to_feishu: boolean;
  message: string;
}

// ============================================================================
// 测试用例自动化测试
// ============================================================================

export type DeviceAgentMode = "turn_based" | "realtime_stream";

export interface TestRunStep {
  id: string;
  run_id: string;
  step_index: number;
  test_case_id: string | null;
  title: string;
  action_summary: string;
  outcome: string;
  detail: string;
  screenshot_data_url: string | null;
  duration_ms: number;
  ui_nodes_count: number;
  dhash_hex: string | null;
  changed_bits: number;
  created_at: string;
}

export interface TestRunSummary {
  id: string;
  batch_id: string | null;
  name: string;
  requirement_id: string | null;
  test_case_id: string | null;
  agent_id: string | null;
  runner_type: "web_playwright" | "device_agent" | string;
  mode: DeviceAgentMode | "web_playwright" | string;
  platform: string;
  model_name: string | null;
  device_ref: string | null;
  device_name: string | null;
  goal: string;
  status: "running" | "passed" | "failed" | "cancelled" | "circuit_broken" | string;
  verdict: string;
  total_cases: number;
  passed_cases: number;
  failed_cases: number;
  stream_frames_observed: number;
  stream_frames_skipped_static: number;
  started_at: string;
  finished_at: string | null;
}

export interface TestRunDetail {
  run: TestRunSummary;
  steps: TestRunStep[];
}

export interface ExecuteWebTestPayload {
  name?: string;
  requirement_id?: string | null;
  test_case_ids?: string[];
  target_url?: string;
  assertion?: string;
  agent_id?: string | null;
  data_plan_id?: string | null;
}

export interface ExecuteDeviceTestPayload {
  name?: string;
  device_ref: string;
  test_case_id?: string | null;
  goal: string;
  target_url?: string;
  target_app_bundle?: string | null;
  agent_id?: string | null;
  data_plan_id?: string | null;
  mode?: DeviceAgentMode;
  max_steps?: number;
  stream_fps?: number;
  dhash_threshold?: number;
  hybrid_ui_tree?: boolean | null;
}

export interface ExecuteBatchTestPayload {
  name?: string;
  requirement_id?: string | null;
  test_case_ids?: string[];
  platforms?: string[];
  device_refs?: string[];
  mode?: DeviceAgentMode;
  agent_id?: string | null;
  data_plan_id?: string | null;
  goal?: string;
  target_url?: string;
  target_app_bundle?: string | null;
  stop_on_failure?: boolean;
  max_steps?: number;
  stream_fps?: number;
  dhash_threshold?: number;
  hybrid_ui_tree?: boolean | null;
}

export interface BatchRunErrorItem {
  target: string;
  test_case_id: string | null;
  reason: string;
}

export interface BatchExecuteResult {
  runs: TestRunDetail[];
  errors: BatchRunErrorItem[];
}

export interface TestBatchSummary {
  id: string;
  name: string;
  requirement_id: string | null;
  mode: DeviceAgentMode | string;
  platforms: string[];
  device_refs: string[];
  target_app_bundle: string | null;
  stop_on_failure: boolean;
  status: "running" | "passed" | "partial" | "failed" | "cancelled" | string;
  total_items: number;
  completed_items: number;
  passed_items: number;
  failed_items: number;
  skipped_items: number;
  current_item_label: string;
  run_ids: string[];
  failed_case_ids: string[];
  errors: BatchRunErrorItem[];
  started_at: string;
  finished_at: string | null;
}

export interface DiagnosisBranch {
  specialist: string;
  focus: string;
  findings: string;
}

export interface DeviceFailureDiagnosis {
  run_id: string;
  generated_at: string;
  model_name: string | null;
  branches: DiagnosisBranch[];
}

export interface ExportRunReportResult {
  run_id: string;
  format: string;
  file_path: string;
  bytes_written: number;
}

export interface WasmAssertionPayload {
  module_b64: string;
  document: unknown;
}

export interface WasmAssertionResult {
  outcome: "passed" | "failed" | "timed_out" | "invalid_module" | "execution_error";
  duration_ms: number;
}

// ============================================================================
// 全局 Agent 对话（含飞书同步）
// ============================================================================

export interface ToolExecutionRecord {
  tool_name: string;
  arguments: Record<string, unknown>;
  ok: boolean;
  summary: string;
  navigate_target?: string | null;
  image_data_url?: string | null;
}

export interface ChatMessageItem {
  id: string;
  agent_id: string;
  role: "user" | "assistant" | string;
  content: string;
  source: "desktop" | "feishu" | string;
  feishu_chat_id: string | null;
  feishu_sender_name: string | null;
  tool_calls: ToolExecutionRecord[];
  created_at: string;
}

export interface SendChatMessageResponse {
  user_message: ChatMessageItem;
  assistant_message: ChatMessageItem;
}

export type EngineEvent =
  | { type: "chat_updated"; agent_id: string }
  | { type: "feishu_bot_status"; status: FeishuBotConnStatus }
  | { type: "data_changed"; domain: string }
  | {
      type: "test_data_plan_progress";
      requirement_id: string;
      stage: string;
      percent: number;
      message: string;
      detail?: string | null;
    };

export type NavSection =
  | "chat"
  | "devices"
  | "requirements"
  | "test-runs"
  | "agents"
  | "skills"
  | "mcp-servers"
  | "feishu-bots"
  | "models";
