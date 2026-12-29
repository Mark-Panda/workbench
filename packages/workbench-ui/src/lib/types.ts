export interface ApiErrorEnvelope {
  code: string;
  message: string;
  request_id: string;
}

export interface UserSummary {
  id: string;
  email: string;
  display_name: string;
  email_verified: boolean;
  status: string;
}

export interface UserTenantSummary {
  tenant_id: string;
  name: string;
  slug: string;
  tenant_role: string;
  authz_revision: number;
}

export interface AccountMe {
  user: UserSummary;
  tenants: UserTenantSummary[];
}

export interface LoginResult {
  access_token: string;
  expires_in: number;
  user: UserSummary;
  tenants: UserTenantSummary[];
}

export interface ProjectSummary {
  id: string;
  key_code: string;
  name: string;
  description: string | null;
  project_role: string;
  created_at: string;
}

export interface MyPermissions {
  tenant_id: string;
  project_id: string;
  project_role: string;
  authz_revision: number;
  permissions: string[];
}

export type RunStatus =
  | "queued"
  | "running"
  | "pausing"
  | "paused_manual"
  | "paused_waiting_device"
  | "paused_waiting_model"
  | "waiting_user"
  | "waiting_reconcile"
  | "stopping"
  | "completed"
  | "failed"
  | "cancelled"
  | "timed_out";

export type VisibilityScope = "private" | "project";

export interface RunCounts {
  total: number;
  passed: number;
  failed: number;
  completed: number;
  unknown: number;
}

export interface RunSummary {
  test_run_id: string;
  name: string;
  status: RunStatus;
  visibility_scope: VisibilityScope;
  deadline_at: string | null;
  projection_version: number;
  observed_at: string;
  reason_code?: string;
  cleanup_pending: boolean;
  counts: RunCounts;
  allowed_actions: string[];
}

export interface RunListResponse {
  items: RunSummary[];
  next_cursor: string | null;
}

export interface ActiveStep {
  execution_id: string;
  case_id: string;
  current_step: number;
  total_steps: number;
}

export interface LiveMatrix {
  run: RunSummary;
  stream_cursor: string;
  active_steps: ActiveStep[];
}

export interface EvidenceItem {
  artifact_id: string;
  content_type: string;
}

export interface FrozenItemReport {
  execution_id: string;
  case_id: string;
  case_record_id: string;
  case_revision: number;
  title: string;
  state: string;
  first_outcome: string | null;
  latest_outcome: string | null;
  attempt_count: number;
  acceptance_id?: string | null;
  frozen_steps?: unknown;
  verdict_reason?: string | null;
  failure_category?: string | null;
  execution_path?: string | null;
  environment_fingerprint?: Record<string, unknown> | null;
  artifact_id?: string | null;
  executed_at?: string | null;
}

export interface RunReport {
  run: RunSummary;
  evidence: EvidenceItem[];
  items?: FrozenItemReport[];
}

export interface ReviewedCaseListItem {
  id: string;
  title: string;
  revision: number;
  base_record_id: string | null;
  acceptance_id: string | null;
}

export interface AcceptedRun {
  test_run_id: string;
  status: RunStatus;
}

export interface PrdMindmapLeafCase {
  acceptance_id: string;
  title: string;
  platform?: string;
  priority?: string;
  test_case_id?: string | null;
  base_record_id?: string | null;
}

export interface PrdMindmapScenario {
  title: string;
  cases: PrdMindmapLeafCase[];
}

export interface PrdMindmapModule {
  title: string;
  scenarios: PrdMindmapScenario[];
}

export interface PrdMindmapTree {
  root: string;
  modules: PrdMindmapModule[];
}

export interface DraftCaseSummary {
  test_case_id: string;
  acceptance_id: string | null;
  title: string;
  module_path?: string | null;
  platform?: string;
  preconditions?: string | null;
  steps_spec?: unknown;
  review_status: string;
  revision: number;
  base_record_id: string | null;
  base_app_token?: string | null;
  base_table_id?: string | null;
  feishu_record_url?: string | null;
  sync_state?: string | null;
  last_synced_revision?: number | null;
  has_unsynced_changes?: boolean;
  archived?: boolean;
}

export interface TestCaseRevision {
  revision: number;
  title: string;
  acceptance_id: string | null;
  module_path: string | null;
  platform: string;
  preconditions: string | null;
  steps_spec: unknown;
  source: string;
  change_reason: string | null;
  created_by: string | null;
  created_at: string;
}

export interface TestCaseSyncOutcome {
  test_case_id: string;
  operation_key: string;
  state: string;
  base_record_id: string | null;
}

export interface TestCaseEditResult {
  case: DraftCaseSummary;
  sync: TestCaseSyncOutcome | null;
}

export interface CaseContentSnapshot {
  title: string;
  acceptance_id: string | null;
  module_path: string | null;
  platform: string;
  preconditions: string | null;
  steps_spec: unknown;
}

export interface ProposalItem {
  item_id: string;
  action: "update" | "create" | "archive" | string;
  case_id: string | null;
  base_revision: number | null;
  before: CaseContentSnapshot | null;
  after: CaseContentSnapshot | null;
  changed_fields: string[];
  change_reason: string | null;
  current_revision: number | null;
  stale: boolean;
  case_title: string | null;
}

export interface CaseChangeProposal {
  id: string;
  session_id: string;
  status: string;
  summary: string;
  items: ProposalItem[];
  created_at: string;
  updated_at: string;
  applied_at: string | null;
}

export interface CaseEditMessage {
  id: string;
  role: "user" | "assistant" | string;
  content: string;
  proposal_id: string | null;
  created_at: string;
}

export interface CaseEditSession {
  id: string;
  prd_document_id: string;
  title: string;
  status: string;
  scope_case_ids: string[];
  agent_id: string | null;
  agent_name: string | null;
  messages: CaseEditMessage[];
  proposal: CaseChangeProposal | null;
  created_at: string;
  updated_at: string;
}

export interface CaseEditSessionSummary {
  id: string;
  prd_document_id: string;
  title: string;
  status: string;
  agent_id: string | null;
  agent_name: string | null;
  scope_case_ids: string[];
  latest_proposal_status: string | null;
  created_at: string;
  updated_at: string;
}

export interface ProposalConflict {
  item_id: string;
  case_id: string | null;
  reason: string;
  base_revision: number | null;
  current_revision: number | null;
}

export interface ProposalApplyResult {
  proposal: CaseChangeProposal;
  applied_item_ids: string[];
  conflicts: ProposalConflict[];
  sync_results: TestCaseSyncOutcome[];
}

export interface SyncConflictSide {
  title: string;
  steps_spec: unknown;
  revision: number | null;
}

export interface SyncConflictDetail {
  operation_key: string;
  case_id: string;
  base: SyncConflictSide | null;
  local: SyncConflictSide;
  remote: SyncConflictSide;
}

export interface CasePreflightIssue {
  code: string;
  message: string;
}

export interface CasePreflightResult {
  executable: boolean;
  normalized_assertion: string | null;
  errors: CasePreflightIssue[];
  warnings: CasePreflightIssue[];
}

export interface RequirementImportJob {
  id: string;
  source_ref: string;
  revision: string;
  state: "queued" | "running" | "succeeded" | "failed" | "needs_reconciliation";
  stage: "queued" | "reading" | "drafting" | "publishing" | "saving" | "done";
  error_message: string | null;
  prd_document_id: string | null;
  created_at: string;
  updated_at: string;
}

export interface PrdDocumentSummary {
  prd_document_id: string;
  title: string;
  visibility_scope: string;
  status: string;
  source_revision: string;
  source_uri?: string | null;
  feishu_doc_url?: string | null;
  split_agent_id?: string | null;
  split_agent_name?: string | null;
  mindmap_json?: PrdMindmapTree | null;
  mindmap_feishu_url?: string | null;
  mindmap_whiteboard_token?: string | null;
  raw_content?: string;
  updated_at: string;
  cases: DraftCaseSummary[];
}

export interface RequirementBaselineSummary {
  id: string;
  baseline_no: string;
  source_revision: string;
  status: string;
  prd_document_id: string | null;
  approved_at: string;
  withdrawn_reason: string | null;
}

export interface SyncOperation {
  connector_id: string;
  direction: string;
  operation_key: string;
  state: string;
  reference: Record<string, unknown>;
  attempts: number;
  updated_at: string;
}

export interface CandidateDetail {
  candidate_id: string;
  registration_key: string;
  baseline_id: string;
  baseline_status: string;
  repo_id: string;
  pipeline_id: string;
  commit_sha: string;
  artifact_digest: string;
  environment_version: string;
  policy_version: string;
  required_case_ids: string[];
  evaluation_seq: number;
  gate_mode: string;
  gate_status: string;
  blocking_reasons: string[];
  required_passed_count: number;
  required_total_count: number;
  deployment_status: string;
  deployed_at: string | null;
  created_at: string;
}

export type CodingCliKind = "claude_code" | "codex" | "gemini_cli" | "open_code";

export interface CodingCliCandidate {
  kind: CodingCliKind;
  acp_entrypoint_detected: boolean;
}

export interface WasmAssertionResult {
  outcome: "passed" | "failed" | "timed_out" | "invalid_module" | "execution_error";
  duration_ms: number;
}

export interface EdgeAgentSummary {
  id: string;
  project_id: string | null;
  owner_user_id: string | null;
  visibility_scope: string;
  agent_mode: string;
  hostname: string;
  os_type: string;
  app_version: string;
  status: string;
  last_seen_at: string | null;
  created_at: string;
  coding_cli_inventory?: CodingCliCandidate[];
}

export interface IssueEdgeTokenResult {
  agent_id: string;
  token: string;
  deep_link: string;
  visibility_scope: string;
}

export interface BotPreferences {
  blocked: boolean;
  failed: boolean;
  completed: boolean;
  milestones: boolean;
  test_reports?: boolean;
  approvals?: boolean;
}

export interface FeishuConnectionSummary {
  id: string;
  mode: string;
  app_name: string;
  feishu_tenant_key: string;
  app_id: string;
  status: string;
  webhook_path: string;
}

export interface BindAttemptCreated {
  attempt_id: string;
  connection_id: string;
  mode: string;
  state: string;
  challenge: string;
  expires_at: string;
  webhook_path: string;
}

export interface BindAttemptStatus {
  id: string;
  connection_id: string;
  mode: string;
  state: string;
  feishu_open_id_masked: string | null;
  feishu_tenant_key: string | null;
  expires_at: string;
  verified_at: string | null;
  confirmed_at: string | null;
}

export interface PersonalBotBinding {
  binding_id: string;
  mode: string;
  connection_id: string;
  app_name: string;
  app_id: string;
  feishu_open_id_masked: string;
  status: string;
  binding_version: number;
  config_version: number;
  etag: string;
  preferences: BotPreferences;
  activated_at: string | null;
}

export interface OutboxDeliverySummary {
  id: string;
  notice_kind: string;
  state: string;
  attempts: number;
  last_error_code: string | null;
  created_at: string;
}

export interface PersonalBotOverview {
  active_binding: PersonalBotBinding | null;
  latest_attempt: BindAttemptStatus | null;
  shared_connections: FeishuConnectionSummary[];
  recent_deliveries: OutboxDeliverySummary[];
}

export interface MyRunItem {
  test_run_id: string;
  project_id: string;
  name: string;
  visibility_scope: string;
  status: RunStatus;
  summary_metrics: Record<string, unknown>;
  created_at: string;
}

export type ModelCapability = "chat" | "vision" | "realtime" | "code" | "embedding";
export type WorkloadProfile = "chat" | "vision" | "realtime" | "code" | "summary" | "embedding";

export interface LlmProviderSummary {
  id: string;
  name: string;
  provider_type: string;
  access_mode: "public" | "cloud_vpc";
  base_url: string;
  key_present: boolean;
  revoked_at: string | null;
  config_version: number;
  etag: string;
  last_check: {
    check_id?: string;
    status?: string;
    reason_code?: string | null;
    latency_ms?: number;
    checked_at?: string;
  };
  enabled: boolean;
  enabled_model_count: number;
  updated_at: string;
}

export interface LlmModelSummary {
  id: string;
  provider_id: string;
  provider_name: string;
  upstream_model_id: string;
  display_name: string;
  capabilities: ModelCapability[];
  scope: "tenant" | "projects";
  project_ids: string[];
  embedding_dimensions: number | null;
  embedding_space_id: string | null;
  config_version: number;
  verified_version: number | null;
  is_verified_current: boolean;
  etag: string;
  last_check: {
    check_id?: string;
    status?: string;
    reason_code?: string | null;
    latency_ms?: number;
    checked_at?: string;
  };
  enabled: boolean;
  route_references: string[];
  agent_reference_count: number;
  updated_at: string;
}

export interface LlmCheckResult {
  id: string;
  target_kind: "provider" | "model";
  target_id: string;
  target_config_version: number;
  status: "running" | "succeeded" | "failed";
  reason_code: string | null;
  latency_ms: number | null;
  checked_at: string | null;
}

export interface ModelBenchmarkResult {
  id: string;
  suite_version: string;
  config_version: number;
  passed_cases: number;
  cases: Array<{
    case_id: string;
    passed: boolean;
    latency_ms: number;
    total_tokens: number | null;
    reason_code: string | null;
  }>;
}

export interface LlmRouteEntry {
  profile: WorkloadProfile;
  primary_model_id: string | null;
  fallback_model_id: string | null;
}

export interface LlmRoutingConfig {
  version: number;
  etag: string;
  routes: LlmRouteEntry[];
  updated_at: string | null;
}

export interface HubModelOption {
  id: string;
  display_name: string;
  capabilities: ModelCapability[];
}

export interface HubModelCatalog {
  models: HubModelOption[];
  default_route: LlmRouteEntry | null;
}

// --- Device Resource Center (08 专册) ---
export interface DevicePrivacyPolicy {
  allowed_bundle_ids: string[];
  blur_on_escape: boolean;
  clear_clipboard_on_release: boolean;
  force_stop_app_on_release: boolean;
  clear_app_data_on_release: boolean;
}

export interface DeviceDiscoveryItem {
  discovery_id: string;
  edge_agent_id: string;
  agent_hostname: string;
  platform: string;
  display_name: string;
  suggested_name?: string;
  masked_identity: string;
  attach_session_id: string;
  readiness: string;
  present: boolean;
  capabilities: string[];
  seen_at: string;
  transfer_candidate_device_id: string | null;
  transfer_source_agent_id: string | null;
}

export interface DeviceScanResult {
  scanned_agents: number;
  online_agents: number;
  total_devices_observed: number;
  online_registered_devices: number;
  pending_discoveries: number;
  message: string;
}

export interface RegisteredDevice {
  id: string;
  project_id: string | null;
  edge_agent_id: string;
  agent_hostname: string;
  agent_status?: string;
  agent_mode?: string;
  agent_last_seen_at?: string | null;
  effective_online?: boolean;
  owner_display_name?: string | null;
  standard_name?: string;
  binding_generation: number;
  masked_identity: string;
  name: string;
  platform: string;
  os_version: string | null;
  tags: string[];
  visibility_scope: "owner_only" | "project" | "tenant" | string;
  privacy_policy: Partial<DevicePrivacyPolicy>;
  allow_schedule: boolean;
  registry_state: string;
  status: string;
  owner_user_id: string | null;
  config_version: number;
  etag: string;
  last_seen_at: string | null;
}

export interface DeviceListSummary {
  total: number;
  ready_schedulable: number;
  offline: number;
  disabled: number;
}

export interface DeviceListResponse {
  items: RegisteredDevice[];
  summary: DeviceListSummary;
}

export interface DeviceLeaseSummary {
  lease_id: string;
  device_id: string;
  edge_agent_id: string;
  binding_generation: number;
  lease_epoch: number;
  holder_user_id: string;
  holder_display_name: string;
  state: "active" | "releasing" | "quarantined" | "released" | "expired" | string;
  acquired_at: string;
  expires_at: string;
  released_at: string | null;
  hygiene_confirmed_at: string | null;
  hygiene_detail: string | null;
  etag: string;
  is_held_by_me: boolean;
}

export interface ViewportTicket {
  ticket: string;
  tunnel_ws_url: string;
  device_id: string;
  binding_generation: number;
  can_control: boolean;
  lease_id: string | null;
  lease_epoch: number | null;
  expires_at: string;
}

export interface LeaseWithTicket {
  lease: DeviceLeaseSummary;
  viewport: ViewportTicket;
}

export interface TestPoolDevice {
  id: string;
  name: string;
  platform: string;
  os_version: string | null;
  tags: string[];
  visibility_scope: string;
  allow_schedule: boolean;
  registry_state: string;
  status: string;
  binding_generation: number;
  edge_agent_id: string;
  agent_hostname: string;
  tunnel_online: boolean;
  can_view_stream: boolean;
  can_takeover: boolean;
  active_lease: DeviceLeaseSummary | null;
}

export type ViewportServerEvent =
  | {
      type: "stream_meta";
      width: number;
      height: number;
      transport: string;
      privacy_blurred: boolean;
      edge_online: boolean;
    }
  | {
      type: "webrtc_signal";
      from_edge_id: string;
      signal: Record<string, unknown>;
    }
  | {
      type: "control_state";
      mode: string;
      can_control: boolean;
      controller_user_id: string | null;
      lease_id: string | null;
      lease_epoch: number | null;
      viewers: Array<{ id: string; name: string }>;
    }
  | {
      type: "frame_update";
      width: number;
      height: number;
      privacy_blurred: boolean;
      mime_type: string;
      frame_b64: string;
      caption?: string | null;
    }
  | {
      type: "command_ack";
      call_uid: string;
      ok: boolean;
      summary: string;
      privacy_blurred?: boolean;
    }
  | {
      type: "telemetry_tick";
      cpu_pct: number;
      mem_mb: number;
      temp_c?: number | null;
      battery_pct?: number | null;
    }
  | {
      type: "control_rejected";
      code: string;
      message: string;
    }
  | {
      type: "session_closed";
      reason: string;
    };

// --- AI Hub: Agents / SKILLs / MCP Servers (02 & 03 专册) ---
export type AgentCategory = "test" | "ops" | "dev" | "prd" | "general";
export type ToolSafetyPolicy =
  | "read_only"
  | "mutating_single"
  | "critical_four_eyes"
  | "blocked";

export interface AgentItem {
  id: string;
  project_id: string | null;
  visibility_scope: string;
  name: string;
  category: AgentCategory | string;
  description: string;
  system_prompt: string;
  model_mode: "default" | "pinned" | string;
  primary_model_id: string | null;
  fallback_model_id: string | null;
  primary_model_label: string;
  temperature: number;
  bound_skill_ids: string[];
  bound_mcp_ids: string[];
  max_steps: number;
  timeout_seconds: number;
  is_builtin: boolean;
  version: number;
  enabled: boolean;
  created_by: string | null;
  updated_at: string;
}

export interface UpsertAgentPayload {
  name: string;
  category: string;
  description: string;
  system_prompt: string;
  visibility_scope: "private" | "project";
  model_mode: "default" | "pinned";
  primary_model_id?: string | null;
  fallback_model_id?: string | null;
  temperature: number;
  bound_skill_ids: string[];
  bound_mcp_ids: string[];
  max_steps: number;
  timeout_seconds: number;
  enabled: boolean;
}

export interface ToolPolicyPreview {
  mcp_name: string;
  tool_name: string;
  policy: ToolSafetyPolicy | string;
  dry_run_disposition: string;
}

export interface RecalledMemoryRef {
  id: string;
  scope: string;
  memory_type: string;
  title: string;
  final_score: number;
  is_pinned: boolean;
}

export interface DebugRunAgentResponse {
  response_text: string;
  model_used: string;
  live_model_invoked: boolean;
  matched_skills: string[];
  recalled_memories?: RecalledMemoryRef[];
  tool_policy_preview: ToolPolicyPreview[];
  dry_run_only: boolean;
  latency_ms: number;
}

export interface SkillItem {
  id: string;
  project_id: string | null;
  owner_user_id: string | null;
  visibility_scope: string;
  name: string;
  category: string;
  description: string;
  content_md: string;
  required_mcps: string[];
  version: number;
  enabled: boolean;
  updated_at: string;
}

export interface UpsertSkillPayload {
  name: string;
  category: string;
  description: string;
  content_md: string;
  visibility_scope: "private" | "project";
  required_mcps: string[];
  enabled: boolean;
}

export interface McpServerItem {
  id: string;
  project_id: string | null;
  owner_user_id: string | null;
  visibility_scope: string;
  name: string;
  transport: string;
  endpoint_url: string;
  credential_present: boolean;
  tool_policies: Record<string, string>;
  enabled: boolean;
  updated_at: string;
}

export interface UpsertMcpServerPayload {
  name: string;
  transport: string;
  endpoint_url: string;
  visibility_scope: "private" | "project";
  credential?: string;
  tool_policies: Record<string, string>;
  enabled: boolean;
}

export interface McpDiscoveredTool {
  name: string;
  description: string;
  suggested_policy?: ToolSafetyPolicy | string;
}

export interface McpProbeResult {
  ok: boolean;
  server_name: string | null;
  server_version: string | null;
  protocol_version: string | null;
  latency_ms: number;
  tools: McpDiscoveredTool[];
  message: string;
}

// --- Workspace Overview & Unified Inbox ---
export interface ProjectOverview {
  project_id: string;
  active_runs: number;
  completed_runs: number;
  open_interventions: number;
  draft_prds: number;
  approved_baselines: number;
  total_candidates: number;
  blocked_candidates: number;
  registered_devices: number;
  pending_discoveries: number;
  enabled_agents: number;
  enabled_skills: number;
  enabled_mcps: number;
}

export interface InboxInterventionChoice {
  id: string;
  label: string;
}

export interface InboxInterventionItem {
  id: string;
  project_id: string;
  test_run_id: string;
  run_name: string;
  reason_code: string;
  prompt_summary: string;
  allowed_choices: InboxInterventionChoice[];
  etag: string;
  created_at: string;
}

export interface InboxDraftPrdItem {
  prd_document_id: string;
  project_id: string;
  title: string;
  updated_at: string;
}

export interface InboxDeviceDiscoveryItem {
  discovery_id: string;
  edge_agent_id: string;
  display_name: string;
  platform: string;
  readiness: string;
  seen_at: string;
}

export interface UnifiedInbox {
  total_count: number;
  interventions: InboxInterventionItem[];
  draft_prds: InboxDraftPrdItem[];
  pending_devices: InboxDeviceDiscoveryItem[];
}

// --- Governance: Members, Overrides, Invitations & Audit Hash Chain (12 专册) ---
export type ProjectRoleName = "maintainer" | "developer" | "qa" | "sre" | "viewer";
export type TenantRoleName = "owner" | "admin" | "member" | "viewer";

export interface ProjectMemberItem {
  user_id: string;
  email: string;
  display_name: string;
  project_role: ProjectRoleName | string;
  created_at: string;
}

export interface PermissionOverrideItem {
  permission_key: string;
  effect: "allow" | "deny";
  expires_at: string | null;
}

export interface ProjectAssignmentSpec {
  project_id: string;
  project_role: ProjectRoleName;
}

export interface InvitationSummaryItem {
  id: string;
  email: string;
  tenant_role: TenantRoleName | string;
  project_assignments: ProjectAssignmentSpec[];
  expires_at: string;
  accepted_at: string | null;
  revoked_at: string | null;
}

export interface AuditLogItem {
  id: string;
  tenant_id: string;
  project_id: string | null;
  actor_id: string;
  actor_type: string;
  action: string;
  target_type: string;
  target_id: string;
  detail: Record<string, unknown>;
  prev_hash: string;
  entry_hash: string;
  created_at: string;
}

export interface AuditLogListResponse {
  items: AuditLogItem[];
  hash_chain_valid?: boolean;
}

export type DeviceAgentMode = "turn_based" | "realtime_stream";

export interface DeviceTestCaseItem {
  id: string;
  project_id: string;
  prd_id?: string | null;
  owner_user_id: string | null;
  visibility_scope: string;
  title: string;
  platform: string;
  revision: number;
  review_status: "draft" | "reviewed" | "archived";
  preconditions: string | null;
  steps_spec: unknown;
  tags: string[];
  updated_at: string;
}

export interface CreateDeviceTestCasePayload {
  title: string;
  platform: string;
  preconditions?: string | null;
  steps_spec: unknown;
  tags?: string[];
  visibility_scope?: "private" | "project";
}

export interface DeviceAgentStep {
  id: string;
  step_index: number;
  mode: DeviceAgentMode | string;
  thought: string;
  action_type: string;
  action_payload: Record<string, unknown>;
  input_payload?: Record<string, unknown>;
  output_payload?: Record<string, unknown>;
  receipt_ok: boolean;
  receipt_summary: string;
  dhash_hex: string | null;
  changed_bits: number;
  ui_nodes_count: number;
  before_artifact_id: string | null;
  after_artifact_id: string | null;
  duration_ms: number;
  created_at: string;
}

export interface DeviceAgentEvidenceProofFile {
  artifact_id: string;
  artifact_kind: string;
  file_name: string;
  content_type: string;
  size_bytes: number;
  sha256: string;
}

export interface DeviceAgentEvidenceSummary {
  purpose?: "trial" | "acceptance";
  case_snapshot?: {
    id: string;
    title: string;
    revision: number;
    review_status: string;
    preconditions?: string | null;
    steps_spec: unknown;
  } | null;
  assertions?: { id: string; step_index: number; expected: string; verification: string }[];
  credential_usage?: "historical_unverified";
  executor?: {
    user_id: string;
    display_name: string;
    email: string;
    project_role?: string;
  };
  target_device?: {
    device_id: string;
    device_name: string;
    platform: string;
    model: string;
    edge_agent_id: string;
    edge_hostname: string;
    lease_id?: string;
  };
  used_credentials?: Array<{
    credential_id: string;
    label: string;
    target_scope: string;
    username_masked: string;
    injection_protocol: string;
  }>;
  metrics?: {
    engine?: string;
    total_steps?: number;
    passed_steps?: number;
    failed_steps?: number;
    total_duration_ms?: number;
    compactions_triggered?: number;
  };
  proof_files?: DeviceAgentEvidenceProofFile[];
  feishu_delivery?: {
    state?: string;
    reason?: string;
    message_id?: string | null;
    error_code?: string | null;
    dispatched_at?: string;
  };
}

export interface DeviceAgentRun {
  id: string;
  project_id: string;
  device_id: string;
  edge_agent_id: string;
  owner_user_id: string;
  visibility_scope: string;
  agent_id?: string | null;
  agent_name?: string | null;
  prd_document_id?: string | null;
  test_case_id?: string | null;
  test_case_title?: string | null;
  mode: DeviceAgentMode | string;
  goal: string;
  max_steps: number;
  status: "running" | "completed" | "failed" | "cancelled" | "circuit_broken" | string;
  acceptance_outcome?: "pending" | "passed" | "failed" | "unverified";
  verdict: string | null;
  model_name: string | null;
  stream_frames_observed: number;
  stream_frames_skipped_static: number;
  started_at: string;
  finished_at: string | null;
  evidence_summary?: DeviceAgentEvidenceSummary | null;
  steps?: DeviceAgentStep[];
}

export interface TestCredentialItem {
  id: string;
  project_id: string;
  owner_user_id: string;
  visibility_scope: "private" | "project" | string;
  label: string;
  target_scope: string;
  username: string;
  masked_password: string;
  notes: string;
  updated_at: string;
}

export interface CreateTestCredentialPayload {
  label: string;
  target_scope?: string;
  username: string;
  password: string;
  notes?: string;
  visibility_scope?: "private" | "project";
}

export interface StartBatchDeviceAgentRunPayload {
  purpose?: "trial" | "acceptance";
  agent_id?: string | null;
  test_case_ids: string[];
  device_ids: string[];
  mode: DeviceAgentMode;
  max_steps?: number;
  stream_fps?: number;
  dhash_threshold?: number;
  hybrid_ui_tree?: boolean | null;
  credential_ids?: string[];
  prd_document_id?: string | null;
  goal?: string;
}

export interface BatchRunDispatchResult {
  started: DeviceAgentRun[];
  errors: Array<{
    device_id: string;
    test_case_id: string | null;
    reason: string;
  }>;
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

export interface DiscoverProviderModelsResult {
  provider_id: string;
  provider_name: string;
  fetched_count: number;
  latency_ms: number;
  items: DiscoveredModelItem[];
}

export interface FeishuLongConnStatus {
  enabled: boolean;
  connected: boolean;
  connection_id: string | null;
  app_id: string | null;
  bot_name: string | null;
  bot_open_id: string | null;
  endpoint_host: string | null;
  last_connected_at: string | null;
  last_event_at: string | null;
  events_received: number;
  last_error: string | null;
}

export interface FeishuBotDebugProbeResult {
  auth_ok: boolean;
  bot_name: string | null;
  bot_open_id: string | null;
  feishu_tenant_key: string | null;
  ws_endpoint_ok: boolean;
  ws_endpoint_detail: string;
  long_connection: FeishuLongConnStatus;
  active_binding_present: boolean;
  detail: string;
}

// ============================================================================
// Long-Term Memory (pgvector halfvec + CJK/BM25 RRF)
// ============================================================================

export type MemoryScope = "project" | "tenant" | "user";
export type MemoryType = "episodic" | "semantic" | "procedural";
export type MemoryModule = "test" | "requirements" | "ops" | "dev" | "general";
export type MemoryStatus = "active" | "archived" | "superseded";

export interface ActiveEmbeddingStatus {
  live_enabled: boolean;
  model_name: string;
  embedding_space_id: string;
  original_dimensions: number;
  stored_dimensions: number;
  provider_name: string | null;
}

export interface MemoryScopeCounts {
  project: number;
  tenant: number;
  user: number;
}

export interface MemoryPermissions {
  can_create_user: boolean;
  can_create_project: boolean;
  can_create_tenant: boolean;
  can_manage_project_all: boolean;
  can_manage_tenant_all: boolean;
}

export interface LongTermMemoryItem {
  id: string;
  tenant_id: string;
  scope: MemoryScope;
  scope_id: string;
  module: MemoryModule;
  memory_type: MemoryType;
  title: string;
  content: string;
  tags: string[];
  source_run_id: string | null;
  source_run_type: string | null;
  embedding_model: string;
  embedding_space_id: string;
  embedding_dimensions: number;
  embedding_provider: string;
  importance_score: number;
  is_pinned: boolean;
  status: MemoryStatus;
  superseded_by: string | null;
  access_count: number;
  last_accessed_at: string;
  created_by: string | null;
  created_by_name: string | null;
  created_at: string;
  updated_at: string;
  can_edit: boolean;
  can_delete: boolean;
  can_promote_to_project: boolean;
}

export interface CreateMemoryPayload {
  scope: MemoryScope;
  module: MemoryModule;
  memory_type: MemoryType;
  title: string;
  content: string;
  tags?: string[];
  importance_score?: number;
  is_pinned?: boolean;
  dedup_on_conflict?: boolean;
}

export interface UpdateMemoryPayload {
  title?: string;
  content?: string;
  module?: MemoryModule;
  memory_type?: MemoryType;
  tags?: string[];
  importance_score?: number;
  is_pinned?: boolean;
  status?: MemoryStatus;
}

export interface CreateMemoryResult {
  memory: LongTermMemoryItem;
  dedup_action: "created" | "superseded";
  superseded_memory_id: string | null;
  dedup_similarity: number | null;
  secret_redacted: boolean;
}

export interface ListMemoriesResponse {
  items: LongTermMemoryItem[];
  total: number;
  page: number;
  page_size: number;
  scope_counts: MemoryScopeCounts;
  embedding_status: ActiveEmbeddingStatus;
  permissions: MemoryPermissions;
}

export interface HybridScoreBreakdown {
  vector_similarity: number | null;
  lexical_score: number | null;
  rrf_score: number;
  time_decay: number;
  final_score: number;
  matched_via: string[];
}

export interface MemorySearchHit {
  memory: LongTermMemoryItem;
  scores: HybridScoreBreakdown;
}

export interface SearchMemoriesResponse {
  query: string;
  embedding_status: ActiveEmbeddingStatus;
  hits: MemorySearchHit[];
  injected_prompt_preview: string;
}

export interface ExtractFromRunResult {
  run_id: string;
  extracted_count: number;
  results: CreateMemoryResult[];
}

// ============================================================================
// AgentOps Trace Center & Real MCP Tool Calling / Approvals
// ============================================================================

export interface TokenUsageSummary {
  prompt_tokens: number;
  completion_tokens: number;
  total_tokens: number;
  cached_tokens: number;
  kv_cache_hit_rate: number;
  compressed_tokens_saved: number;
  estimated_cost_usd: number;
}

export interface AgentRunSummary {
  id: string;
  project_id: string | null;
  agent_id: string | null;
  agent_name: string;
  owner_user_id: string | null;
  visibility_scope: "private" | "project" | string;
  module: string;
  execution_mode: "live" | "dry_run" | string;
  status: "running" | "waiting_approval" | "loop_broken" | "completed" | "failed" | string;
  user_prompt: string;
  final_response: string | null;
  model_label: string;
  step_count: number;
  max_steps: number;
  tool_call_count: number;
  total_duration_ms: number;
  loop_breaker_triggered: boolean;
  token_usage: TokenUsageSummary;
  pending_approval_count: number;
  error_message: string | null;
  created_at: string;
  updated_at: string;
  completed_at: string | null;
}

export interface TraceCenterStats {
  total_runs: number;
  running_runs: number;
  waiting_approval_runs: number;
  loop_broken_runs: number;
  completed_runs: number;
  failed_runs: number;
  total_tool_calls: number;
  total_tokens: number;
  avg_kv_cache_hit_rate: number;
  total_compressed_tokens_saved: number;
}

export interface ListAgentRunsResponse {
  stats: TraceCenterStats;
  items: AgentRunSummary[];
}

export interface AgentTraceSpan {
  id: string;
  agent_run_id: string;
  parent_span_id: string | null;
  span_kind:
    | "agent_run"
    | "memory_recall"
    | "mcp_discovery"
    | "context_compression"
    | "llm_call"
    | "mcp_tool_call"
    | "approval_gate"
    | "loop_breaker"
    | "human_guidance"
    | string;
  name: string;
  status: string;
  started_at: string;
  ended_at: string;
  offset_ms: number;
  duration_ms: number;
  attributes: Record<string, unknown>;
}

export interface ApprovalSignatureItem {
  user_id: string;
  email: string;
  display_name: string;
  decision: "approve" | "reject" | string;
  note: string;
  decided_at: string;
}

export interface AgentToolApprovalItem {
  id: string;
  agent_run_id: string;
  call_uid: string;
  mcp_server_id: string;
  mcp_server_name: string;
  tool_name: string;
  arguments_json: Record<string, unknown>;
  arguments_hash: string;
  policy: "mutating_single" | "critical_four_eyes" | string;
  required_approvals: number;
  approvals: ApprovalSignatureItem[];
  status: "pending" | "approved" | "rejected" | "executed" | "expired" | string;
  execution_outcome?: "dispatching" | "succeeded" | "failed" | "not_run" | "outcome_unknown" | null;
  requested_by: string;
  reason: string;
  created_at: string;
  updated_at: string;
}

export interface AgentRunTraceDetail {
  run: AgentRunSummary;
  spans: AgentTraceSpan[];
  approvals: AgentToolApprovalItem[];
  checkpoints?: { step_index: number; node_name: string; summary: string }[];
  evaluations?: AgentTraceEvaluation[];
}

export interface AgentCheckpointPreview {
  from_step: number;
  recorded_events_count: number;
  state_digest: string;
}

export interface AgentTraceEvaluation {
  id: string;
  source_run_id: string;
  source_duration_ms: number;
  source_total_tokens: number;
  source_model: string;
  score: {
    response_score: number;
    tool_trajectory_score: number | null;
    threshold: number;
    passed: boolean;
  };
}

export interface StartAgentRunPayload {
  message: string;
  execution_mode?: "live" | "dry_run";
  visibility_scope?: "private" | "project";
  routing_strategy?: "single" | "fallback" | "routed_decision";
  max_steps?: number;
  draft_system_prompt?: string;
  draft_bound_skill_ids?: string[];
  draft_bound_mcp_ids?: string[];
}

export interface DeviceFailureDiagnosis {
  run_id: string;
  duration_ms: number;
  branches: { specialist: string; focus: string; findings: string }[];
}
