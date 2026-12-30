import { useCallback, useEffect, useMemo, useState, type FormEvent } from "react";
import {
  Bot,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Cpu,
  Database,
  ExternalLink,
  FileSpreadsheet,
  Globe,
  KeyRound,
  Loader2,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  Share2,
  ShieldCheck,
  Smartphone,
  Sparkles,
  Square,
  Trash2,
  Wrench,
  XCircle,
} from "lucide-react";
import { ConfirmDialog } from "../../components/ConfirmDialog";
import { useToast } from "../../components/ToastContext";
import { badgeClass, formatDateTime, formatError, platformLabels } from "../../lib/labels";
import type {
  AgentItem,
  FeishuBotItem,
  ImportFeishuAccountsResult,
  LocalDeviceSummary,
  PublishDataPlanFeishuResult,
  RequirementItem,
  TestAccountBinding,
  TestCredentialItem,
  TestDataItem,
  TestDataPlan,
  TestDataPlanDetail,
  UpsertTestDataItemPayload,
} from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";

interface TestDataPrepTabProps {
  requirement: RequirementItem;
  agents: AgentItem[];
  feishuBots: FeishuBotItem[];
  credentials: TestCredentialItem[];
  onRefreshCredentials: () => Promise<void>;
  onLaunchAutoTestWithPlan: (planId: string) => void;
}

const ITEM_STATUS_META: Record<
  string,
  { label: string; tone: "neutral" | "blue" | "emerald" | "amber" | "rose" }
> = {
  pending: { label: "待执行", tone: "neutral" },
  running: { label: "执行中", tone: "blue" },
  ready: { label: "已就绪", tone: "emerald" },
  failed: { label: "失败/待补", tone: "rose" },
  skipped: { label: "已跳过", tone: "amber" },
};

const EXEC_MODE_LABELS: Record<string, string> = {
  web_ui: "Web 浏览器 UI (Playwright)",
  device_ui: "真机 App UI (Skydive+Jev)",
  hybrid: "跨端 UI + MCP 混合",
  mcp_tool: "只读 MCP 核验",
  manual_confirm: "人工确认",
};

const PLAN_STAGE_META: Record<
  string,
  { label: string; tone: "neutral" | "blue" | "emerald" | "amber" | "rose" }
> = {
  loading_context: { label: "加载需求与凭据", tone: "blue" },
  importing_accounts: { label: "导入飞书测试账号", tone: "amber" },
  routing_mcp: { label: "Jev 动态筛选 MCP", tone: "blue" },
  probing_mcp: { label: "AI 规划与只读 MCP 探测", tone: "blue" },
  committing_plan: { label: "收敛结构化造数方案", tone: "blue" },
  saving: { label: "持久化造数计划", tone: "blue" },
  done: { label: "规划完成", tone: "emerald" },
  failed: { label: "规划失败", tone: "rose" },
};

interface PlanProgressLogEntry {
  time: string;
  stage: string;
  percent: number;
  message: string;
  detail?: string | null;
}

interface PlanProgressState {
  active: boolean;
  stage: string;
  percent: number;
  message: string;
  startedAt: number;
  logs: PlanProgressLogEntry[];
}

function formatTimeShort(ts: number): string {
  const d = new Date(ts);
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  const ss = String(d.getSeconds()).padStart(2, "0");
  return `${hh}:${mm}:${ss}`;
}

function emptyItemForm(nextOrder: number): UpsertTestDataItemPayload {
  return {
    id: null,
    seq_order: nextOrder,
    title: "",
    system_name: "备授课系统 (Web)",
    execution_mode: "web_ui",
    target_url: "",
    target_app_bundle: "",
    required_account_role: "",
    credential_id: null,
    linked_case_ids: [],
    spec_md: "",
    expected_artifact: "",
    status: "pending",
    actual_result_md: "",
  };
}

export function TestDataPrepTab({
  requirement,
  agents,
  feishuBots,
  credentials,
  onRefreshCredentials,
  onLaunchAutoTestWithPlan,
}: TestDataPrepTabProps) {
  const adapter = usePlatformAdapter();
  const { pushToast } = useToast();

  const dataPrepAgents = useMemo(
    () =>
      agents.filter(
        (a) => a.enabled && (a.category === "data_prep" || a.category === "general"),
      ),
    [agents],
  );
  const activeDataPrepAgent = useMemo(
    () => agents.find((a) => a.enabled && a.category === "data_prep") ?? dataPrepAgents[0] ?? null,
    [agents, dataPrepAgents],
  );

  const [plans, setPlans] = useState<TestDataPlan[]>([]);
  const [selectedPlanId, setSelectedPlanId] = useState<string | null>(null);
  const [detail, setDetail] = useState<TestDataPlanDetail | null>(null);
  const [devices, setDevices] = useState<LocalDeviceSummary[]>([]);
  const [offlineMobileDevices, setOfflineMobileDevices] = useState<LocalDeviceSummary[]>([]);
  const [refreshingDevices, setRefreshingDevices] = useState(false);
  const [loading, setLoading] = useState(true);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);

  // 飞书账号导入表单
  const [importOpen, setImportOpen] = useState(false);
  const [importDocUrl, setImportDocUrl] = useState("");
  const [importEnv, setImportEnv] = useState("test");
  const [importPassword, setImportPassword] = useState("");
  const [importScopePrefix, setImportScopePrefix] = useState(requirement.title.slice(0, 14));
  const [importBotId, setImportBotId] = useState("");
  const [lastImportResult, setLastImportResult] = useState<ImportFeishuAccountsResult | null>(null);

  // AI 生成造数计划表单与实时规划进度
  const [genOpen, setGenOpen] = useState(false);
  const [genPlanName, setGenPlanName] = useState("");
  const [genEnv, setGenEnv] = useState("test");
  const [genDocUrl, setGenDocUrl] = useState("");
  const [genPassword, setGenPassword] = useState("");
  const [genAgentId, setGenAgentId] = useState(activeDataPrepAgent?.id ?? "");
  const [genExtraInstructions, setGenExtraInstructions] = useState("");
  const [planProgress, setPlanProgress] = useState<PlanProgressState | null>(null);
  const [planClockMs, setPlanClockMs] = useState(() => Date.now());

  // 执行选项（支持跨端 UI 自动化造数：Web Playwright 备授课入口 + 移动端真机 Skydive+Jev）
  const [execWebTargetUrl, setExecWebTargetUrl] = useState("");
  const [execWebVisible, setExecWebVisible] = useState(true);
  const [execDeviceRef, setExecDeviceRef] = useState("");
  const [execAppBundle, setExecAppBundle] = useState("");
  const [execAutoSyncFeishu, setExecAutoSyncFeishu] = useState(true);
  const [execFeishuBotId, setExecFeishuBotId] = useState("");

  // 飞书账本同步最近结果
  const [lastPublishResult, setLastPublishResult] = useState<PublishDataPlanFeishuResult | null>(
    null,
  );

  // 单项编辑 / 新增表单与日志展开
  const [itemFormOpen, setItemFormOpen] = useState(false);
  const [itemForm, setItemForm] = useState<UpsertTestDataItemPayload>(() => emptyItemForm(1));
  const [expandedAuditIds, setExpandedAuditIds] = useState<Record<string, boolean>>({});
  const [confirmDelete, setConfirmDelete] = useState<
    { kind: "plan"; plan: TestDataPlan } | { kind: "item"; item: TestDataItem } | null
  >(null);

  const loadPlansAndDetail = useCallback(
    async (preferredPlanId?: string | null) => {
      try {
        const list = await adapter.testData.listPlans(requirement.id);
        setPlans(list);
        const targetId =
          preferredPlanId && list.some((p) => p.id === preferredPlanId)
            ? preferredPlanId
            : selectedPlanId && list.some((p) => p.id === selectedPlanId)
              ? selectedPlanId
              : list[0]?.id ?? null;
        setSelectedPlanId(targetId);
        if (targetId) {
          const d = await adapter.testData.getPlan(targetId);
          setDetail(d);
          // 自动从造数项回填默认的 Web 入口 URL 与移动端 App 包名（用户未手填时），避免漏填导致执行报错
          const firstUrl = d.items.find((it) => it.target_url.trim())?.target_url.trim() ?? "";
          if (firstUrl) {
            setExecWebTargetUrl((prev) => (prev.trim() ? prev : firstUrl));
          }
          const firstBundle =
            d.items.find((it) => it.target_app_bundle.trim())?.target_app_bundle.trim() ?? "";
          if (firstBundle) {
            setExecAppBundle((prev) => (prev.trim() ? prev : firstBundle));
          }
        } else {
          setDetail(null);
        }
      } catch (err) {
        setFeedback({ kind: "err", text: formatError(err, "加载测试数据准备计划失败") });
      } finally {
        setLoading(false);
      }
    },
    [adapter, requirement.id, selectedPlanId],
  );

  const refreshMobileDevices = useCallback(async () => {
    setRefreshingDevices(true);
    try {
      const list = await adapter.devices.listLocalDevices();
      const isMobile = (p: string) => p === "android" || p === "harmony" || p === "ios";
      const readyMobile = list.filter((d) => isMobile(d.platform) && d.readiness === "ready");
      const notReadyMobile = list.filter((d) => isMobile(d.platform) && d.readiness !== "ready");
      setDevices(readyMobile);
      setOfflineMobileDevices(notReadyMobile);
      setExecDeviceRef((prev) => {
        if (prev && readyMobile.some((d) => d.edge_ref === prev)) {
          return prev;
        }
        return readyMobile[0]?.edge_ref ?? "";
      });
    } catch {
      // 忽略扫描异常，保持现有状态
    } finally {
      setRefreshingDevices(false);
    }
  }, [adapter]);

  useEffect(() => {
    setLoading(true);
    setSelectedPlanId(null);
    setDetail(null);
    setLastPublishResult(null);
    setPlanProgress(null);
    void loadPlansAndDetail(null);
    void refreshMobileDevices();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [requirement.id]);

  useEffect(() => {
    if (!planProgress?.active) return;
    const timer = window.setInterval(() => setPlanClockMs(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [planProgress?.active]);

  useEffect(() => {
    let dispose: (() => void) | null = null;
    void adapter.events
      .subscribe((evt) => {
        if (evt.type === "data_changed" && evt.domain === "test_data") {
          void loadPlansAndDetail();
        } else if (
          evt.type === "test_data_plan_progress" &&
          evt.requirement_id === requirement.id
        ) {
          const now = Date.now();
          setPlanClockMs(now);
          setPlanProgress((prev) => {
            const startedAt = prev?.startedAt ?? now;
            const entry: PlanProgressLogEntry = {
              time: formatTimeShort(now),
              stage: evt.stage,
              percent: evt.percent,
              message: evt.message,
              detail: evt.detail ?? null,
            };
            const prevLogs = prev?.logs ?? [];
            const last = prevLogs[prevLogs.length - 1];
            const logs =
              last && last.message === entry.message && last.percent === entry.percent
                ? prevLogs
                : [...prevLogs.slice(-24), entry];
            return {
              active: evt.stage !== "done" && evt.stage !== "failed",
              stage: evt.stage,
              percent: evt.percent,
              message: evt.message,
              startedAt,
              logs,
            };
          });
        }
      })
      .then((fn) => {
        dispose = fn;
      });
    return () => {
      dispose?.();
    };
  }, [adapter, loadPlansAndDetail, requirement.id]);

  async function handleSelectPlan(planId: string) {
    setSelectedPlanId(planId);
    setBusyAction("load");
    try {
      const d = await adapter.testData.getPlan(planId);
      setDetail(d);
    } catch (err) {
      pushToast("error", formatError(err, "切换造数计划失败"));
    } finally {
      setBusyAction(null);
    }
  }

  async function handleImportFeishuAccounts(e: FormEvent) {
    e.preventDefault();
    setBusyAction("import_accounts");
    setFeedback(null);
    try {
      const res = await adapter.testData.importFeishuAccounts({
        doc_url_or_token: importDocUrl.trim(),
        environment: importEnv,
        default_password: importPassword,
        target_scope_prefix: importScopePrefix.trim(),
        feishu_bot_id: importBotId || null,
      });
      setLastImportResult(res);
      setImportPassword("");
      const msg = `已从「${res.doc_title}」（${res.environment}）导入 ${res.parsed_count} 个账号：新增加密入库 ${res.created_count} 个，复用 ${res.reused_count} 个。`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
      await onRefreshCredentials();
    } catch (err) {
      const msg = formatError(err, "导入飞书测试账号文档失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusyAction(null);
    }
  }

  async function handleGeneratePlan(e: FormEvent) {
    e.preventDefault();
    setBusyAction("generate");
    setFeedback(null);
    const startedAt = Date.now();
    setPlanClockMs(startedAt);
    setPlanProgress({
      active: true,
      stage: "loading_context",
      percent: 3,
      message: "正在初始化 AI 造数规划任务...",
      startedAt,
      logs: [
        {
          time: formatTimeShort(startedAt),
          stage: "loading_context",
          percent: 3,
          message: "正在初始化 AI 造数规划任务...",
        },
      ],
    });
    try {
      const created = await adapter.testData.generatePlan({
        requirement_id: requirement.id,
        name: genPlanName.trim() || null,
        environment: genEnv,
        account_source_doc_url: genDocUrl.trim() || null,
        default_password: genPassword.trim() || null,
        agent_id: genAgentId || null,
        extra_instructions: genExtraInstructions.trim() || null,
      });
      setGenPassword("");
      setGenOpen(false);
      setPlanProgress((prev) =>
        prev
          ? {
              ...prev,
              active: false,
              stage: "done",
              percent: 100,
              message: `规划完成：已生成 ${created.items.length} 项有序造数任务与 ${created.plan.account_bindings.length} 个账号槽位`,
            }
          : null,
      );
      setDetail(created);
      setSelectedPlanId(created.plan.id);
      await loadPlansAndDetail(created.plan.id);
      await onRefreshCredentials();
      const msg = `已生成跨系统造数计划「${created.plan.name}」，共 ${created.items.length} 项有序造数任务与 ${created.plan.account_bindings.length} 个账号角色槽位。`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
    } catch (err) {
      const msg = formatError(err, "AI 生成测试数据准备计划失败");
      setPlanProgress((prev) =>
        prev
          ? {
              ...prev,
              active: false,
              stage: "failed",
              message: msg,
              logs: [
                ...prev.logs.slice(-24),
                {
                  time: formatTimeShort(Date.now()),
                  stage: "failed",
                  percent: prev.percent,
                  message: msg,
                },
              ],
            }
          : null,
      );
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusyAction(null);
    }
  }

  const isPlanRunning = Boolean(
    detail &&
      (detail.plan.status === "running" || detail.items.some((it) => it.status === "running")),
  );

  // 运行中每 2.5 秒兜底刷新一次（配合 engine-event 实时推送，确保每步 Playwright/真机进度立即可见）
  useEffect(() => {
    if (!isPlanRunning || !selectedPlanId) return;
    const timer = window.setInterval(() => {
      void loadPlansAndDetail(selectedPlanId);
    }, 2500);
    return () => window.clearInterval(timer);
  }, [isPlanRunning, selectedPlanId, loadPlansAndDetail]);

  async function handleExecuteItems(itemIds?: string[]) {
    if (!detail) return;
    setBusyAction(itemIds && itemIds.length === 1 ? `exec:${itemIds[0]}` : "execute_all");
    setFeedback(null);
    try {
      const started = await adapter.testData.startExecutePlan({
        plan_id: detail.plan.id,
        item_ids: itemIds,
        web_target_url: execWebTargetUrl.trim() || null,
        web_headless: !execWebVisible,
        device_ref: execDeviceRef || null,
        target_app_bundle: execAppBundle.trim() || null,
        agent_id: activeDataPrepAgent?.id ?? detail.plan.agent_id ?? null,
        auto_sync_feishu: execAutoSyncFeishu,
        feishu_bot_id: execFeishuBotId || null,
      });
      setDetail(started);
      const msg =
        "已启动后台 UI 自动化造数任务，实时步骤与 Jev 画面决策将逐条回传（支持随时中止）。";
      setFeedback({ kind: "ok", text: msg });
      pushToast("info", msg);
    } catch (err) {
      const msg = formatError(err, "启动测试数据构造失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusyAction(null);
    }
  }

  async function handleCancelPlan() {
    if (!detail) return;
    setBusyAction("cancel_plan");
    try {
      await adapter.testData.cancelPlan(detail.plan.id);
      await loadPlansAndDetail(detail.plan.id);
      const msg = "已中止当前造数任务，并关闭关联的浏览器与真机控制会话。";
      setFeedback({ kind: "ok", text: msg });
      pushToast("info", msg);
    } catch (err) {
      const msg = formatError(err, "中止造数任务失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusyAction(null);
    }
  }

  async function handlePublishFeishu() {
    if (!detail) return;
    setBusyAction("publish_feishu");
    setFeedback(null);
    try {
      const res = await adapter.testData.publishFeishu({
        plan_id: detail.plan.id,
        feishu_bot_id: execFeishuBotId || null,
        existing_doc_token: detail.plan.feishu_doc_token,
      });
      setLastPublishResult(res);
      await loadPlansAndDetail(detail.plan.id);
      setFeedback({ kind: res.synced_to_feishu ? "ok" : "err", text: res.message });
      pushToast(res.synced_to_feishu ? "success" : "info", res.message);
    } catch (err) {
      const msg = formatError(err, "同步造数账本至飞书文档失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusyAction(null);
    }
  }

  async function handleBindAccountCredential(index: number, credentialId: string) {
    if (!detail) return;
    const cred = credentials.find((c) => c.id === credentialId) ?? null;
    const nextBindings: TestAccountBinding[] = detail.plan.account_bindings.map((b, i) =>
      i === index
        ? {
            ...b,
            credential_id: cred ? cred.id : null,
            username_display: cred ? cred.username : b.username_display,
            status: cred ? "ready" : "missing",
            source: cred ? "vault" : b.source,
          }
        : b,
    );
    setBusyAction(`bind:${index}`);
    try {
      const updated = await adapter.testData.updateAccounts(detail.plan.id, nextBindings);
      setDetail(updated);
      pushToast("success", cred ? `已绑定加密凭据「${cred.label}」` : "已解绑该账号槽位");
    } catch (err) {
      pushToast("error", formatError(err, "更新账号槽位绑定失败"));
    } finally {
      setBusyAction(null);
    }
  }

  async function handleSaveItem(e: FormEvent) {
    e.preventDefault();
    if (!detail) return;
    setBusyAction("save_item");
    try {
      await adapter.testData.upsertItem(detail.plan.id, {
        ...itemForm,
        title: itemForm.title.trim(),
        system_name: (itemForm.system_name || "业务系统").trim(),
        target_url: (itemForm.target_url || "").trim(),
        target_app_bundle: (itemForm.target_app_bundle || "").trim(),
        credential_id: itemForm.credential_id || null,
      });
      setItemFormOpen(false);
      await loadPlansAndDetail(detail.plan.id);
      pushToast("success", itemForm.id ? "已更新造数项" : "已新增造数项");
    } catch (err) {
      pushToast("error", formatError(err, "保存造数项失败"));
    } finally {
      setBusyAction(null);
    }
  }

  async function handleQuickMarkReady(item: TestDataItem) {
    if (!detail) return;
    setBusyAction(`mark:${item.id}`);
    try {
      await adapter.testData.upsertItem(detail.plan.id, {
        id: item.id,
        seq_order: item.seq_order,
        title: item.title,
        system_name: item.system_name,
        execution_mode: item.execution_mode,
        target_url: item.target_url,
        target_app_bundle: item.target_app_bundle,
        required_account_role: item.required_account_role,
        credential_id: item.credential_id,
        linked_case_ids: item.linked_case_ids,
        spec_md: item.spec_md,
        expected_artifact: item.expected_artifact,
        status: item.status === "ready" ? "pending" : "ready",
        actual_result_md:
          item.actual_result_md.trim() ||
          (item.status === "ready" ? "" : "人工确认数据已就绪"),
      });
      await loadPlansAndDetail(detail.plan.id);
      pushToast(
        "success",
        item.status === "ready" ? "已重置为待执行" : `已标记「${item.title}」为已就绪`,
      );
    } catch (err) {
      pushToast("error", formatError(err, "更新造数项状态失败"));
    } finally {
      setBusyAction(null);
    }
  }

  async function handleConfirmDelete() {
    if (!confirmDelete) return;
    setBusyAction("delete");
    try {
      if (confirmDelete.kind === "plan") {
        await adapter.testData.deletePlan(confirmDelete.plan.id);
        pushToast("success", `已删除造数计划「${confirmDelete.plan.name}」`);
        setConfirmDelete(null);
        await loadPlansAndDetail(null);
      } else if (detail) {
        await adapter.testData.deleteItem(detail.plan.id, confirmDelete.item.id);
        pushToast("success", `已删除造数项「${confirmDelete.item.title}」`);
        setConfirmDelete(null);
        await loadPlansAndDetail(detail.plan.id);
      }
    } catch (err) {
      pushToast("error", formatError(err, "删除失败"));
    } finally {
      setBusyAction(null);
    }
  }

  function openEditItem(item: TestDataItem) {
    setItemForm({
      id: item.id,
      seq_order: item.seq_order,
      title: item.title,
      system_name: item.system_name,
      execution_mode: item.execution_mode,
      target_url: item.target_url,
      target_app_bundle: item.target_app_bundle,
      required_account_role: item.required_account_role,
      credential_id: item.credential_id,
      linked_case_ids: item.linked_case_ids,
      spec_md: item.spec_md,
      expected_artifact: item.expected_artifact,
      status: item.status,
      actual_result_md: item.actual_result_md,
    });
    setItemFormOpen(true);
  }

  const credById = useMemo(() => {
    const map = new Map<string, TestCredentialItem>();
    for (const c of credentials) map.set(c.id, c);
    return map;
  }, [credentials]);

  return (
    <div className="space-y-4">
      {/* 顶部三段式闭环与动态 MCP/SKILL 挂载状态栏 */}
      <div className="rounded-xl border border-cyan-200 bg-cyan-50/40 p-4 space-y-3">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="space-y-1">
            <div className="flex flex-wrap items-center gap-2">
              <Database className="w-4 h-4 text-cyan-700" />
              <span className="text-sm font-semibold text-slate-900">
                阶段二 · 跨系统测试数据构造与飞书账本
              </span>
              <span className={`rounded border px-2 py-0.5 text-[11px] ${badgeClass("blue")}`}>
                <Bot className="w-3 h-3 inline mr-1" />
                {detail?.active_agent_name ?? activeDataPrepAgent?.name ?? "未启用造数 Agent"}
              </span>
              <span className={`rounded border px-2 py-0.5 text-[11px] ${badgeClass("emerald")}`}>
                <Wrench className="w-3 h-3 inline mr-1" />
                已挂载 {detail ? detail.mounted_mcp_tools_count : (activeDataPrepAgent?.bound_mcp_ids.length ?? 0)}{" "}
                {detail ? "个 MCP 工具" : "个 MCP 服务"} ·{" "}
                {detail ? detail.mounted_skills_count : (activeDataPrepAgent?.bound_skill_ids.length ?? 0)}{" "}
                个 SKILL
              </span>
            </div>
            <p className="text-xs text-slate-600">
              从飞书账号文档批量加密导入测试账号 → 动态调用当前 Agent 挂载的 MCP 与 SKILL
              跨系统造数（备授课建课/练习、多学生学习与自学、数据库核验）→ 实造账本同步落档飞书文档并直接喂给阶段三自动化测试。
            </p>
          </div>

          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              onClick={() => {
                setImportOpen((v) => !v);
                setGenOpen(false);
              }}
              className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50"
            >
              <KeyRound className="w-3.5 h-3.5 text-amber-600" />
              导入飞书账号文档
            </button>
            <button
              type="button"
              onClick={() => {
                setGenOpen((v) => !v);
                setImportOpen(false);
              }}
              className="inline-flex items-center gap-1.5 rounded-lg bg-cyan-700 px-3 py-1.5 text-xs font-medium text-white hover:bg-cyan-800"
            >
              <Sparkles className="w-3.5 h-3.5" />
              AI 规划造数方案
            </button>
            {detail && (
              <>
                {isPlanRunning ? (
                  <button
                    type="button"
                    disabled={busyAction === "cancel_plan"}
                    onClick={() => void handleCancelPlan()}
                    className="inline-flex items-center gap-1.5 rounded-lg bg-rose-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-rose-700 disabled:opacity-50"
                  >
                    {busyAction === "cancel_plan" ? (
                      <Loader2 className="w-3.5 h-3.5 animate-spin" />
                    ) : (
                      <Square className="w-3.5 h-3.5 fill-current" />
                    )}
                    中止造数
                  </button>
                ) : (
                  <button
                    type="button"
                    disabled={busyAction !== null}
                    onClick={() => void handleExecuteItems()}
                    className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
                  >
                    {busyAction === "execute_all" ? (
                      <Loader2 className="w-3.5 h-3.5 animate-spin" />
                    ) : (
                      <Cpu className="w-3.5 h-3.5" />
                    )}
                    {busyAction === "execute_all" ? "正在启动..." : "一键执行待造项"}
                  </button>
                )}
                <button
                  type="button"
                  disabled={busyAction !== null}
                  onClick={() => void handlePublishFeishu()}
                  className="inline-flex items-center gap-1.5 rounded-lg border border-indigo-200 bg-indigo-50 px-3 py-1.5 text-xs font-medium text-indigo-700 hover:bg-indigo-100 disabled:opacity-50"
                >
                  {busyAction === "publish_feishu" ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin" />
                  ) : (
                    <Share2 className="w-3.5 h-3.5" />
                  )}
                  落档至飞书文档
                </button>
                <button
                  type="button"
                  onClick={() => onLaunchAutoTestWithPlan(detail.plan.id)}
                  className="inline-flex items-center gap-1.5 rounded-lg bg-emerald-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-emerald-700"
                >
                  <Play className="w-3.5 h-3.5" />
                  带本账本发起自动化测试
                </button>
              </>
            )}
          </div>
        </div>

        {/* 计划切换器 + 飞书账本落档链接 */}
        {plans.length > 0 && (
          <div className="flex flex-wrap items-center justify-between gap-2 pt-2 border-t border-cyan-200/70 text-xs">
            <div className="flex flex-wrap items-center gap-2">
              <span className="text-slate-600 font-medium">当前造数计划：</span>
              <select
                value={selectedPlanId ?? ""}
                onChange={(e) => void handleSelectPlan(e.target.value)}
                className="rounded-lg border border-slate-200 bg-white px-2.5 py-1 text-xs"
              >
                {plans.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.name}（{p.environment} · 就绪 {p.ready_items}/{p.total_items}）
                  </option>
                ))}
              </select>
              <button
                type="button"
                onClick={() => void loadPlansAndDetail(selectedPlanId)}
                className="rounded-lg border border-slate-200 bg-white p-1.5 text-slate-500 hover:bg-slate-50"
                title="刷新造数状态"
              >
                <RefreshCw className="w-3.5 h-3.5" />
              </button>
              {detail && (
                <button
                  type="button"
                  onClick={() => setConfirmDelete({ kind: "plan", plan: detail.plan })}
                  className="rounded-lg border border-slate-200 bg-white p-1.5 text-slate-400 hover:bg-rose-50 hover:text-rose-600"
                  title="删除当前造数计划"
                >
                  <Trash2 className="w-3.5 h-3.5" />
                </button>
              )}
            </div>

            {detail?.plan.feishu_doc_url && (
              <div className="flex items-center gap-2">
                <span className="text-[11px] text-slate-500">
                  飞书账本同步于 {formatDateTime(detail.plan.feishu_synced_at)}
                </span>
                <button
                  type="button"
                  onClick={() => void adapter.system.openExternalUrl(detail.plan.feishu_doc_url!)}
                  className="inline-flex items-center gap-1 rounded-lg border border-emerald-200 bg-emerald-50 px-2.5 py-1 text-[11px] font-medium text-emerald-700 hover:bg-emerald-100"
                >
                  <FileSpreadsheet className="w-3.5 h-3.5" />
                  打开飞书造数账本
                  <ExternalLink className="w-3 h-3" />
                </button>
              </div>
            )}
          </div>
        )}
      </div>

      {feedback && (
        <div
          className={`rounded-xl border px-4 py-2.5 text-xs ${
            feedback.kind === "ok"
              ? "border-emerald-200 bg-emerald-50 text-emerald-800"
              : "border-rose-200 bg-rose-50 text-rose-700"
          }`}
        >
          {feedback.text}
          {lastPublishResult?.local_export_path && (
            <div className="mt-1 font-mono text-[11px] text-slate-600">
              本地账本副本：{lastPublishResult.local_export_path}
            </div>
          )}
        </div>
      )}

      {/* 折叠面板 A：从飞书文档批量加密导入测试账号 */}
      {importOpen && (
        <form
          onSubmit={(e) => void handleImportFeishuAccounts(e)}
          className="rounded-xl border border-amber-200 bg-amber-50/40 p-4 space-y-3"
        >
          <div className="flex items-center justify-between">
            <div className="text-xs font-semibold text-amber-950 flex items-center gap-1.5">
              <KeyRound className="w-4 h-4 text-amber-600" />
              从飞书账号文档批量解析并 AES-256-GCM 加密入库（自动区分「测试环境 / 线上环境」章节）
            </div>
            <button
              type="button"
              onClick={() => setImportOpen(false)}
              className="text-xs text-slate-500 hover:text-slate-800"
            >
              收起
            </button>
          </div>
          <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-4 gap-3 text-xs">
            <label className="block space-y-1 md:col-span-2">
              <span className="font-medium text-slate-700">飞书账号文档链接或 Token *</span>
              <input
                required
                value={importDocUrl}
                onChange={(e) => setImportDocUrl(e.target.value)}
                placeholder="https://xxx.feishu.cn/docx/SPhwddWliomsNoxYWA5clZIMnwg"
                className="w-full rounded-lg border border-slate-200 bg-white px-3 py-1.5 font-mono text-xs"
              />
            </label>
            <label className="block space-y-1">
              <span className="font-medium text-slate-700">目标环境章节 *</span>
              <select
                value={importEnv}
                onChange={(e) => setImportEnv(e.target.value)}
                className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs"
              >
                <option value="test">仅导入「测试环境」(推荐)</option>
                <option value="staging">仅导入「预发环境」</option>
                <option value="all">导入全部环境章节</option>
              </select>
            </label>
            <label className="block space-y-1">
              <span className="font-medium text-slate-700">测试账号默认密码 *（仅用于加密）</span>
              <input
                required
                type="password"
                autoComplete="off"
                value={importPassword}
                onChange={(e) => setImportPassword(e.target.value)}
                placeholder="输入后立即加密，绝不明文落盘"
                className="w-full rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs"
              />
            </label>
            <label className="block space-y-1 md:col-span-2">
              <span className="font-medium text-slate-700">作用域前缀（便于区分项目）</span>
              <input
                value={importScopePrefix}
                onChange={(e) => setImportScopePrefix(e.target.value)}
                placeholder="如：智课成长页"
                className="w-full rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs"
              />
            </label>
            <label className="block space-y-1">
              <span className="font-medium text-slate-700">读取文档凭据</span>
              <select
                value={importBotId}
                onChange={(e) => setImportBotId(e.target.value)}
                className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs"
              >
                <option value="">自动（优先机器人，无权限时降级本机飞书登录态）</option>
                {feishuBots.map((b) => (
                  <option key={b.id} value={b.id}>
                    {b.name}
                  </option>
                ))}
              </select>
            </label>
            <div className="flex items-end justify-end">
              <button
                type="submit"
                disabled={busyAction !== null}
                className="inline-flex items-center gap-1.5 rounded-lg bg-amber-600 px-3.5 py-1.5 text-xs font-medium text-white hover:bg-amber-700 disabled:opacity-50"
              >
                {busyAction === "import_accounts" && (
                  <Loader2 className="w-3.5 h-3.5 animate-spin" />
                )}
                解析并加密导入账号
              </button>
            </div>
          </div>

          {lastImportResult && (
            <div className="rounded-lg border border-amber-200 bg-white p-3 text-xs space-y-1.5">
              <div className="font-medium text-slate-800">
                最近导入：「{lastImportResult.doc_title}」（{lastImportResult.environment}，共{" "}
                {lastImportResult.parsed_count} 个账号）
              </div>
              <div className="flex flex-wrap gap-1.5 max-h-24 overflow-y-auto">
                {lastImportResult.accounts.map((acc) => (
                  <span
                    key={acc.credential_id}
                    className={`rounded border px-2 py-0.5 text-[11px] font-mono ${badgeClass(
                      acc.created_new ? "emerald" : "neutral",
                    )}`}
                  >
                    {acc.label} ({acc.username}) · {acc.username_placeholder}
                  </span>
                ))}
              </div>
            </div>
          )}
        </form>
      )}

      {/* 折叠面板 B：AI 智能规划跨系统造数方案 */}
      {genOpen && (
        <form
          onSubmit={(e) => void handleGeneratePlan(e)}
          className="rounded-xl border border-cyan-200 bg-white p-4 space-y-3 shadow-2xs"
        >
          <div className="flex items-center justify-between">
            <div className="text-xs font-semibold text-slate-900 flex items-center gap-1.5">
              <Sparkles className="w-4 h-4 text-cyan-600" />
              AI 分析需求用例与已挂载 MCP/SKILL，生成有序跨系统造数计划
            </div>
            <button
              type="button"
              onClick={() => setGenOpen(false)}
              className="text-xs text-slate-500 hover:text-slate-800"
            >
              收起
            </button>
          </div>
          <div className="grid grid-cols-1 md:grid-cols-3 gap-3 text-xs">
            <label className="block space-y-1">
              <span className="font-medium text-slate-700">计划名称（可选）</span>
              <input
                value={genPlanName}
                onChange={(e) => setGenPlanName(e.target.value)}
                placeholder={`${requirement.title} · 测试环境造数`}
                className="w-full rounded-lg border border-slate-200 px-3 py-1.5 text-xs"
              />
            </label>
            <label className="block space-y-1">
              <span className="font-medium text-slate-700">目标环境</span>
              <select
                value={genEnv}
                onChange={(e) => setGenEnv(e.target.value)}
                className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs"
              >
                <option value="test">test（测试环境）</option>
                <option value="staging">staging（预发环境）</option>
              </select>
            </label>
            <label className="block space-y-1">
              <span className="font-medium text-slate-700">造数规划 Agent</span>
              <select
                value={genAgentId}
                onChange={(e) => setGenAgentId(e.target.value)}
                className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs"
              >
                <option value="">自动选用生效的「测试数据构造」Agent</option>
                {dataPrepAgents.map((a) => (
                  <option key={a.id} value={a.id}>
                    {a.name}（{a.bound_skill_ids.length} SKILL / {a.bound_mcp_ids.length} MCP）
                  </option>
                ))}
              </select>
            </label>
            <label className="block space-y-1 md:col-span-2">
              <span className="font-medium text-slate-700">
                飞书账号文档链接（可选，填写且输入密码将在规划前自动导入账号）
              </span>
              <input
                value={genDocUrl}
                onChange={(e) => setGenDocUrl(e.target.value)}
                placeholder="https://xxx.feishu.cn/docx/..."
                className="w-full rounded-lg border border-slate-200 px-3 py-1.5 font-mono text-xs"
              />
            </label>
            <label className="block space-y-1">
              <span className="font-medium text-slate-700">账号默认密码（可选）</span>
              <input
                type="password"
                autoComplete="off"
                value={genPassword}
                onChange={(e) => setGenPassword(e.target.value)}
                placeholder="随文档自动加密入库"
                className="w-full rounded-lg border border-slate-200 px-3 py-1.5 text-xs"
              />
            </label>
          </div>
          <label className="block space-y-1 text-xs">
            <span className="font-medium text-slate-700">补充业务造数要求（可选）</span>
            <textarea
              rows={3}
              value={genExtraInstructions}
              onChange={(e) => setGenExtraInstructions(e.target.value)}
              placeholder="例如：需要在备授课系统先给测试班级1布置含视频+题目的课时与练习；学生A完成全部且高正确率，学生B留1节未完成+1份未提交+收录2道错题并在学习Tab自学1个视频；二班学生用于切换账号验证隔离。"
              className="w-full rounded-lg border border-slate-200 px-3 py-2 text-xs"
            />
          </label>
          <div className="flex items-center justify-between text-xs">
            <span className="text-slate-500">
              规划阶段会安全只读探测 Agent 绑定的 MCP（如 CodeWiki/DB 元数据）并结合本地{" "}
              {credentials.length} 条已加密测试账号。
            </span>
            <button
              type="submit"
              disabled={busyAction !== null}
              className="inline-flex items-center gap-1.5 rounded-lg bg-cyan-700 px-4 py-1.5 text-xs font-medium text-white hover:bg-cyan-800 disabled:opacity-50"
            >
              {busyAction === "generate" ? (
                <Loader2 className="w-3.5 h-3.5 animate-spin" />
              ) : (
                <Sparkles className="w-3.5 h-3.5" />
              )}
              {busyAction === "generate"
                ? `AI 规划中 ${planProgress?.percent ?? 0}%...`
                : "立即生成造数计划"}
            </button>
          </div>
        </form>
      )}

      {/* AI 规划实时执行进度与 MCP 探测轨迹 */}
      {planProgress && (
        <div
          className={`rounded-xl border p-4 space-y-2.5 shadow-2xs ${
            planProgress.stage === "failed"
              ? "border-rose-200 bg-rose-50/60"
              : planProgress.stage === "done"
                ? "border-emerald-200 bg-emerald-50/50"
                : "border-cyan-200 bg-cyan-50/50"
          }`}
        >
          <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
            <div className="flex flex-wrap items-center gap-2">
              {planProgress.active ? (
                <Loader2 className="w-3.5 h-3.5 animate-spin text-cyan-700" />
              ) : planProgress.stage === "done" ? (
                <CheckCircle2 className="w-3.5 h-3.5 text-emerald-600" />
              ) : (
                <XCircle className="w-3.5 h-3.5 text-rose-600" />
              )}
              <span className="font-semibold text-slate-900">AI 规划造数方案实时进度</span>
              <span
                className={`rounded border px-1.5 py-0.5 text-[11px] font-medium ${badgeClass(
                  (PLAN_STAGE_META[planProgress.stage] ?? { tone: "blue" as const }).tone,
                )}`}
              >
                {(PLAN_STAGE_META[planProgress.stage] ?? { label: planProgress.stage }).label}
              </span>
              <span className="font-mono font-semibold text-cyan-800">
                {planProgress.percent}%
              </span>
            </div>
            <div className="flex items-center gap-2 text-[11px] text-slate-500">
              <span>
                已耗时{" "}
                {Math.max(
                  0,
                  Math.round(
                    ((planProgress.active ? planClockMs : Date.now()) - planProgress.startedAt) /
                      1000,
                  ),
                )}
                s
              </span>
              {!planProgress.active && (
                <button
                  type="button"
                  onClick={() => setPlanProgress(null)}
                  className="text-slate-400 hover:text-slate-700"
                >
                  关闭
                </button>
              )}
            </div>
          </div>

          <div className="w-full h-1.5 rounded-full bg-white/90 overflow-hidden border border-slate-200/70">
            <div
              className={`h-full rounded-full transition-all duration-300 ${
                planProgress.stage === "failed"
                  ? "bg-rose-500"
                  : planProgress.stage === "done"
                    ? "bg-emerald-500"
                    : "bg-cyan-600"
              }`}
              style={{
                width: `${Math.max(planProgress.percent, planProgress.active ? 4 : 0)}%`,
              }}
            />
          </div>

          <div className="text-xs text-slate-700 font-medium">{planProgress.message}</div>

          {planProgress.logs.length > 0 && (
            <div className="rounded-lg border border-slate-200/80 bg-white/90 p-2.5 max-h-40 overflow-y-auto space-y-1.5 text-[11px]">
              {planProgress.logs.map((entry, idx) => {
                const isLatest = idx === planProgress.logs.length - 1;
                return (
                  <div
                    key={`${entry.time}-${idx}`}
                    className={`flex items-start gap-2 ${
                      isLatest ? "text-slate-900 font-medium" : "text-slate-500"
                    }`}
                  >
                    <span className="font-mono text-[10px] text-slate-400 shrink-0 pt-0.5">
                      {entry.time}
                    </span>
                    <span className="font-mono text-[10px] text-cyan-700 shrink-0 pt-0.5 w-8 text-right">
                      {entry.percent}%
                    </span>
                    <div className="min-w-0 flex-1">
                      <div className="break-words">{entry.message}</div>
                      {entry.detail && (
                        <div className="text-[10px] text-slate-400 truncate">{entry.detail}</div>
                      )}
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      )}

      {/* 主体内容 */}
      {loading ? (
        <div className="py-12 text-center text-xs text-slate-400">
          正在加载该需求的测试数据准备计划...
        </div>
      ) : !detail ? (
        <div className="rounded-xl border border-dashed border-slate-200 bg-slate-50/50 p-10 text-center space-y-3">
          <Database className="w-8 h-8 text-slate-300 mx-auto" />
          <div className="text-sm font-medium text-slate-700">
            该需求尚未创建测试数据准备计划
          </div>
          <p className="text-xs text-slate-500 max-w-xl mx-auto">
            对于依赖上游业务数据（如备授课建课/练习、多学生学习梯度、跨班级切号）的需求，建议先导入测试环境账号，再点击「AI 规划造数方案」通过已挂载的 MCP 与 SKILL 构造实造数据并落档飞书账本。
          </p>
          <div className="flex items-center justify-center gap-2 pt-1">
            <button
              type="button"
              onClick={() => setImportOpen(true)}
              className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3.5 py-2 text-xs font-medium text-slate-700 hover:bg-slate-50"
            >
              <KeyRound className="w-3.5 h-3.5 text-amber-600" />
              1. 导入飞书账号文档
            </button>
            <button
              type="button"
              onClick={() => setGenOpen(true)}
              className="inline-flex items-center gap-1.5 rounded-lg bg-cyan-700 px-3.5 py-2 text-xs font-medium text-white hover:bg-cyan-800"
            >
              <Sparkles className="w-3.5 h-3.5" />
              2. AI 规划跨系统造数方案
            </button>
          </div>
        </div>
      ) : (
        <div className="space-y-4">
          {/* 计划摘要 + 执行运行选项（真机可选 + 飞书自动同步） */}
          <div className="rounded-xl border border-slate-200 bg-white p-4 space-y-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-wrap items-center gap-2">
                <span className="text-sm font-semibold text-slate-900">{detail.plan.name}</span>
                <span className={`rounded border px-2 py-0.5 text-[11px] font-mono ${badgeClass("neutral")}`}>
                  {detail.plan.environment}
                </span>
                <span
                  className={`rounded border px-2 py-0.5 text-[11px] font-medium ${badgeClass(
                    detail.plan.ready_items === detail.plan.total_items && detail.plan.total_items > 0
                      ? "emerald"
                      : detail.plan.failed_items > 0
                        ? "rose"
                        : "blue",
                  )}`}
                >
                  就绪 {detail.plan.ready_items} / {detail.plan.total_items}
                  {detail.plan.failed_items > 0 ? ` · 失败 ${detail.plan.failed_items}` : ""}
                </span>
              </div>
              <span className="text-[11px] text-slate-400">
                更新于 {formatDateTime(detail.plan.updated_at)}
              </span>
            </div>

            {detail.plan.summary && (
              <p className="text-xs text-slate-600 leading-relaxed bg-slate-50 rounded-lg p-3 border border-slate-100">
                {detail.plan.summary}
              </p>
            )}

            <div className="grid grid-cols-1 md:grid-cols-3 lg:grid-cols-5 gap-2.5 pt-1 text-xs">
              <label className="space-y-1">
                <span className="text-[11px] font-medium text-slate-600 flex items-center gap-1">
                  <Globe className="w-3 h-3 text-blue-600" />
                  Web 端入口 URL（如备授课教师端）
                </span>
                <input
                  value={execWebTargetUrl}
                  onChange={(e) => setExecWebTargetUrl(e.target.value)}
                  placeholder="https://school-test.yangcongxueyuan.com/"
                  className="w-full rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs font-mono"
                />
              </label>
              <label className="space-y-1">
                <span className="text-[11px] font-medium text-slate-600 flex items-center justify-between gap-1">
                  <span className="inline-flex items-center gap-1">
                    <Smartphone className="w-3 h-3 text-emerald-600" />
                    真机 UI 造数设备（学生端 App）
                  </span>
                  <button
                    type="button"
                    onClick={() => void refreshMobileDevices()}
                    disabled={refreshingDevices}
                    title="重新扫描在线 Android / HarmonyOS 真机"
                    className="inline-flex items-center gap-0.5 text-[10px] font-normal text-cyan-700 hover:text-cyan-900 disabled:opacity-50"
                  >
                    <RefreshCw
                      className={`w-2.5 h-2.5 ${refreshingDevices ? "animate-spin" : ""}`}
                    />
                    刷新
                  </button>
                </span>
                <select
                  value={execDeviceRef}
                  onChange={(e) => setExecDeviceRef(e.target.value)}
                  className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs"
                >
                  <option value="">
                    {devices.length > 0
                      ? "不绑定真机（仅跑 Web/MCP 项）"
                      : offlineMobileDevices.length > 0
                        ? `暂无在线真机（检测到 ${offlineMobileDevices.length} 台离线）`
                        : "暂无在线 Android/Harmony 真机"}
                  </option>
                  {devices.map((d) => (
                    <option key={d.edge_ref} value={d.edge_ref}>
                      {d.display_name} ({platformLabels[d.platform] ?? d.platform})
                    </option>
                  ))}
                  {offlineMobileDevices.map((d) => (
                    <option key={`offline-${d.edge_ref}`} value="" disabled>
                      [离线/待授权] {d.display_name} ({d.readiness_reason || d.edge_ref})
                    </option>
                  ))}
                </select>
              </label>
              <label className="space-y-1">
                <span className="text-[11px] font-medium text-slate-600">
                  真机目标 App 包名（可选）
                </span>
                <input
                  value={execAppBundle}
                  onChange={(e) => setExecAppBundle(e.target.value)}
                  placeholder="com.yangcong345.zhike"
                  className="w-full rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs font-mono"
                />
              </label>
              <label className="space-y-1">
                <span className="text-[11px] font-medium text-slate-600">飞书落档凭据</span>
                <select
                  value={execFeishuBotId}
                  onChange={(e) => setExecFeishuBotId(e.target.value)}
                  className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs"
                >
                  <option value="">自动（优先机器人，降级本机飞书登录态）</option>
                  {feishuBots.map((b) => (
                    <option key={b.id} value={b.id}>
                      {b.name}
                    </option>
                  ))}
                </select>
              </label>
              <div className="flex flex-col justify-center gap-1.5 pt-2 text-[11px] text-slate-700">
                <label className="flex items-center gap-1.5 cursor-pointer">
                  <input
                    type="checkbox"
                    checked={execWebVisible}
                    onChange={(e) => setExecWebVisible(e.target.checked)}
                  />
                  弹出浏览器实时观看 Web 造数
                </label>
                <label className="flex items-center gap-1.5 cursor-pointer">
                  <input
                    type="checkbox"
                    checked={execAutoSyncFeishu}
                    onChange={(e) => setExecAutoSyncFeishu(e.target.checked)}
                  />
                  执行后自动同步飞书账本
                </label>
              </div>
            </div>
          </div>

          {/* 测试账号角色槽位映射表（严禁明文密码） */}
          <div className="rounded-xl border border-slate-200 bg-white overflow-hidden">
            <div className="px-4 py-3 border-b border-slate-100 flex items-center justify-between">
              <div className="text-xs font-semibold text-slate-900 flex items-center gap-1.5">
                <ShieldCheck className="w-4 h-4 text-emerald-600" />
                多角色测试账号绑定（密码全程 AES-256-GCM 加密托管，仅向下游传递安全占位符）
              </div>
              <span className="text-[11px] text-slate-500">
                本地加密凭据库共 {credentials.length} 个账号可用
              </span>
            </div>
            {detail.plan.account_bindings.length === 0 ? (
              <div className="p-4 text-xs text-slate-400">
                该计划暂未定义角色账号槽位；也可直接从上方「导入飞书账号文档」补全测试环境账号。
              </div>
            ) : (
              <div className="overflow-x-auto">
                <table className="w-full text-left text-xs">
                  <thead className="bg-slate-50 text-slate-500 border-b border-slate-100">
                    <tr>
                      <th className="px-4 py-2 font-medium">角色</th>
                      <th className="px-3 py-2 font-medium">班级 / 范围</th>
                      <th className="px-3 py-2 font-medium">绑定加密凭据</th>
                      <th className="px-3 py-2 font-medium">安全占位符</th>
                      <th className="px-3 py-2 font-medium">状态</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-slate-100">
                    {detail.plan.account_bindings.map((binding, idx) => {
                      const boundCred = binding.credential_id
                        ? credById.get(binding.credential_id)
                        : null;
                      return (
                        <tr key={`${binding.role_key}-${idx}`} className="hover:bg-slate-50/60">
                          <td className="px-4 py-2.5">
                            <div className="font-medium text-slate-900">{binding.role_label}</div>
                            <div className="text-[11px] font-mono text-slate-400">
                              {binding.role_key}
                            </div>
                          </td>
                          <td className="px-3 py-2.5 text-slate-600">
                            <div>{binding.class_or_scope || "—"}</div>
                            {binding.notes && (
                              <div className="text-[11px] text-slate-400">{binding.notes}</div>
                            )}
                          </td>
                          <td className="px-3 py-2.5">
                            <select
                              value={binding.credential_id ?? ""}
                              disabled={busyAction === `bind:${idx}`}
                              onChange={(e) => void handleBindAccountCredential(idx, e.target.value)}
                              className="rounded-lg border border-slate-200 bg-white px-2 py-1 text-xs max-w-[240px]"
                            >
                              <option value="">-- 未绑定加密账号 --</option>
                              {credentials.map((c) => (
                                <option key={c.id} value={c.id}>
                                  {c.label} ({c.username})
                                </option>
                              ))}
                            </select>
                          </td>
                          <td className="px-3 py-2.5 font-mono text-[11px] text-slate-600">
                            {boundCred ? (
                              <span>{`{{CRED:${boundCred.id}:username}}`}</span>
                            ) : (
                              <span className="text-slate-400">待绑定</span>
                            )}
                          </td>
                          <td className="px-3 py-2.5">
                            <span
                              className={`rounded border px-1.5 py-0.5 text-[10px] ${badgeClass(
                                binding.credential_id ? "emerald" : "amber",
                              )}`}
                            >
                              {binding.credential_id ? "已加密绑定" : "待补充"}
                            </span>
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            )}
          </div>

          {/* 跨系统有序造数任务清单 */}
          <div className="rounded-xl border border-slate-200 bg-white overflow-hidden">
            <div className="px-4 py-3 border-b border-slate-100 flex flex-wrap items-center justify-between gap-2">
              <div className="text-xs font-semibold text-slate-900">
                跨系统有序造数任务清单（共 {detail.items.length} 项）
              </div>
              <button
                type="button"
                onClick={() => {
                  const nextOrd =
                    detail.items.reduce((mx, it) => Math.max(mx, it.seq_order), 0) + 1;
                  setItemForm(emptyItemForm(nextOrd));
                  setItemFormOpen(true);
                }}
                className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1 text-xs font-medium text-slate-700 hover:bg-slate-50"
              >
                <Plus className="w-3.5 h-3.5" />
                新增造数项
              </button>
            </div>

            {itemFormOpen && (
              <form
                onSubmit={(e) => void handleSaveItem(e)}
                className="p-4 border-b border-slate-200 bg-slate-50/70 space-y-3 text-xs"
              >
                <div className="font-semibold text-slate-800">
                  {itemForm.id ? "编辑造数任务项" : "新增造数任务项"}
                </div>
                <div className="grid grid-cols-1 md:grid-cols-4 gap-3">
                  <label className="space-y-1">
                    <span className="font-medium text-slate-700">顺序 *</span>
                    <input
                      type="number"
                      min={1}
                      required
                      value={itemForm.seq_order}
                      onChange={(e) =>
                        setItemForm({ ...itemForm, seq_order: Number(e.target.value) || 1 })
                      }
                      className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5"
                    />
                  </label>
                  <label className="space-y-1 md:col-span-2">
                    <span className="font-medium text-slate-700">造数任务标题 *</span>
                    <input
                      required
                      value={itemForm.title}
                      onChange={(e) => setItemForm({ ...itemForm, title: e.target.value })}
                      placeholder="例如：在备授课系统创建含视频与测验的数学课时并布置给测试班级1"
                      className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5"
                    />
                  </label>
                  <label className="space-y-1">
                    <span className="font-medium text-slate-700">目标系统</span>
                    <input
                      value={itemForm.system_name ?? ""}
                      onChange={(e) => setItemForm({ ...itemForm, system_name: e.target.value })}
                      placeholder="备授课系统 / 智课学生端 / 数据库核验"
                      className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5"
                    />
                  </label>
                  <label className="space-y-1">
                    <span className="font-medium text-slate-700">执行方式</span>
                    <select
                      value={itemForm.execution_mode ?? "mcp_tool"}
                      onChange={(e) =>
                        setItemForm({ ...itemForm, execution_mode: e.target.value })
                      }
                      className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5"
                    >
                      {Object.entries(EXEC_MODE_LABELS).map(([k, v]) => (
                        <option key={k} value={k}>
                          {v}
                        </option>
                      ))}
                    </select>
                  </label>
                  <label className="space-y-1">
                    <span className="font-medium text-slate-700">账号角色</span>
                    <input
                      value={itemForm.required_account_role ?? ""}
                      onChange={(e) =>
                        setItemForm({ ...itemForm, required_account_role: e.target.value })
                      }
                      placeholder="如：teacher_primary / student_c1_active"
                      className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5"
                    />
                  </label>
                  <label className="space-y-1">
                    <span className="font-medium text-slate-700">绑定加密账号</span>
                    <select
                      value={itemForm.credential_id ?? ""}
                      onChange={(e) =>
                        setItemForm({ ...itemForm, credential_id: e.target.value || null })
                      }
                      className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5"
                    >
                      <option value="">不单独指定</option>
                      {credentials.map((c) => (
                        <option key={c.id} value={c.id}>
                          {c.label} ({c.username})
                        </option>
                      ))}
                    </select>
                  </label>
                  <label className="space-y-1">
                    <span className="font-medium text-slate-700">状态</span>
                    <select
                      value={itemForm.status ?? "pending"}
                      onChange={(e) => setItemForm({ ...itemForm, status: e.target.value })}
                      className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5"
                    >
                      {Object.entries(ITEM_STATUS_META).map(([k, v]) => (
                        <option key={k} value={k}>
                          {v.label}
                        </option>
                      ))}
                    </select>
                  </label>
                  <label className="space-y-1 md:col-span-2">
                    <span className="font-medium text-slate-700">Web 入口 URL（web_ui / hybrid 项可选）</span>
                    <input
                      value={itemForm.target_url ?? ""}
                      onChange={(e) => setItemForm({ ...itemForm, target_url: e.target.value })}
                      placeholder="https://school-test.yangcongxueyuan.com/"
                      className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 font-mono"
                    />
                  </label>
                  <label className="space-y-1 md:col-span-2">
                    <span className="font-medium text-slate-700">移动端 App 包名（device_ui / hybrid 项可选）</span>
                    <input
                      value={itemForm.target_app_bundle ?? ""}
                      onChange={(e) =>
                        setItemForm({ ...itemForm, target_app_bundle: e.target.value })
                      }
                      placeholder="com.yangcong345.zhike"
                      className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 font-mono"
                    />
                  </label>
                </div>
                <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
                  <label className="space-y-1">
                    <span className="font-medium text-slate-700">造数规格说明</span>
                    <textarea
                      rows={3}
                      value={itemForm.spec_md ?? ""}
                      onChange={(e) => setItemForm({ ...itemForm, spec_md: e.target.value })}
                      className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5"
                    />
                  </label>
                  <label className="space-y-1">
                    <span className="font-medium text-slate-700">预期产物 / 实造结果记录</span>
                    <textarea
                      rows={3}
                      value={itemForm.actual_result_md ?? ""}
                      onChange={(e) =>
                        setItemForm({ ...itemForm, actual_result_md: e.target.value })
                      }
                      placeholder="可手动填写实造出的课时ID、练习ID、学生正确率等记录，直接同步进飞书账本与测试上下文"
                      className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5"
                    />
                  </label>
                </div>
                <div className="flex justify-end gap-2">
                  <button
                    type="button"
                    onClick={() => setItemFormOpen(false)}
                    className="rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-slate-600 hover:bg-slate-50"
                  >
                    取消
                  </button>
                  <button
                    type="submit"
                    disabled={busyAction !== null}
                    className="rounded-lg bg-blue-600 px-3.5 py-1.5 font-medium text-white hover:bg-blue-700 disabled:opacity-50"
                  >
                    保存造数项
                  </button>
                </div>
              </form>
            )}

            <div className="divide-y divide-slate-100">
              {detail.items.map((item) => {
                const st = ITEM_STATUS_META[item.status] ?? {
                  label: item.status,
                  tone: "neutral" as const,
                };
                const auditsExpanded = Boolean(expandedAuditIds[item.id]);
                const boundCred = item.credential_id ? credById.get(item.credential_id) : null;
                return (
                  <div key={item.id} className="p-4 space-y-2.5 hover:bg-slate-50/40">
                    <div className="flex flex-wrap items-start justify-between gap-2">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="rounded bg-slate-900 text-white px-1.5 py-0.5 text-[11px] font-mono">
                          #{item.seq_order}
                        </span>
                        <span className={`rounded border px-2 py-0.5 text-[11px] font-medium ${badgeClass(st.tone)}`}>
                          {st.label}
                        </span>
                        <span className="rounded bg-cyan-50 border border-cyan-200 text-cyan-800 px-2 py-0.5 text-[11px]">
                          {item.system_name}
                        </span>
                        <span className="rounded bg-slate-100 text-slate-600 px-2 py-0.5 text-[11px]">
                          {EXEC_MODE_LABELS[item.execution_mode] ?? item.execution_mode}
                        </span>
                        <span className="text-sm font-semibold text-slate-900">{item.title}</span>
                      </div>

                      <div className="flex items-center gap-1">
                        {item.execution_mode !== "manual_confirm" && (
                          <button
                            type="button"
                            disabled={busyAction !== null || isPlanRunning}
                            onClick={() => void handleExecuteItems([item.id])}
                            title="使用当前挂载 MCP/SKILL 与 UI 自动化执行本造数项"
                            className="inline-flex items-center gap-1 rounded-lg border border-blue-200 bg-blue-50 px-2.5 py-1 text-[11px] font-medium text-blue-700 hover:bg-blue-100 disabled:opacity-50"
                          >
                            {item.status === "running" || busyAction === `exec:${item.id}` ? (
                              <Loader2 className="w-3 h-3 animate-spin" />
                            ) : (
                              <Play className="w-3 h-3" />
                            )}
                            {item.status === "running" ? "执行中..." : "AI 执行"}
                          </button>
                        )}
                        <button
                          type="button"
                          disabled={busyAction !== null}
                          onClick={() => void handleQuickMarkReady(item)}
                          title={item.status === "ready" ? "重置为待执行" : "人工确认标记就绪"}
                          className="inline-flex items-center gap-1 rounded-lg border border-emerald-200 bg-emerald-50 px-2 py-1 text-[11px] font-medium text-emerald-700 hover:bg-emerald-100 disabled:opacity-50"
                        >
                          <CheckCircle2 className="w-3 h-3" />
                          {item.status === "ready" ? "撤销就绪" : "标为就绪"}
                        </button>
                        <button
                          type="button"
                          onClick={() => openEditItem(item)}
                          title="编辑造数项"
                          className="rounded-lg p-1.5 text-slate-500 hover:bg-slate-100"
                        >
                          <Pencil className="w-3.5 h-3.5" />
                        </button>
                        <button
                          type="button"
                          onClick={() => setConfirmDelete({ kind: "item", item })}
                          title="删除造数项"
                          className="rounded-lg p-1.5 text-slate-400 hover:bg-rose-50 hover:text-rose-600"
                        >
                          <Trash2 className="w-3.5 h-3.5" />
                        </button>
                      </div>
                    </div>

                    <div className="flex flex-wrap items-center gap-3 text-[11px] text-slate-500">
                      {item.target_url && (
                        <span className="font-mono text-blue-700">Web: {item.target_url}</span>
                      )}
                      {item.target_app_bundle && (
                        <span className="font-mono text-emerald-700">App: {item.target_app_bundle}</span>
                      )}
                      {item.required_account_role && (
                        <span>
                          账号角色：<strong className="text-slate-700">{item.required_account_role}</strong>
                          {boundCred ? ` (${boundCred.label} · ${boundCred.username})` : ""}
                        </span>
                      )}
                      {item.linked_case_ids.length > 0 && (
                        <span>支撑用例：{item.linked_case_ids.length} 条</span>
                      )}
                      {item.expected_artifact && (
                        <span>预期产物：{item.expected_artifact}</span>
                      )}
                    </div>

                    {item.spec_md && (
                      <div className="text-xs text-slate-700 bg-slate-50 rounded-lg px-3 py-2 border border-slate-100 whitespace-pre-wrap">
                        {item.spec_md}
                      </div>
                    )}

                    {item.status === "running" && (
                      <div className="rounded-lg border border-blue-200 bg-blue-50/70 px-3 py-2.5 space-y-1.5 text-xs">
                        <div className="flex items-center justify-between text-blue-900 font-medium">
                          <span className="inline-flex items-center gap-1.5">
                            <Loader2 className="w-3.5 h-3.5 animate-spin text-blue-600" />
                            实时执行轨迹（已完成 {item.tool_calls.length} 步）
                          </span>
                          <span className="text-[11px] text-blue-600">自动刷新中</span>
                        </div>
                        {item.tool_calls.length > 0 && (
                          <div className="space-y-1 text-[11px] text-slate-700">
                            {item.tool_calls.slice(-5).map((tc, i) => (
                              <div key={`${tc.tool_name}-live-${i}`} className="flex items-center gap-1.5 truncate">
                                <span className="font-mono text-blue-800 shrink-0">
                                  #{item.tool_calls.length - Math.min(5, item.tool_calls.length) + i + 1}{" "}
                                  {tc.tool_name}
                                </span>
                                <span className="text-slate-400 shrink-0">({tc.duration_ms}ms)</span>
                                <span className="truncate">{tc.summary}</span>
                              </div>
                            ))}
                          </div>
                        )}
                      </div>
                    )}

                    {item.actual_result_md && item.status !== "running" && (
                      <div
                        className={`text-xs rounded-lg px-3 py-2 border whitespace-pre-wrap ${
                          item.status === "ready"
                            ? "border-emerald-200 bg-emerald-50/50 text-emerald-950"
                            : item.status === "failed"
                              ? "border-rose-200 bg-rose-50/50 text-rose-900"
                              : "border-slate-200 bg-white text-slate-700"
                        }`}
                      >
                        <span className="font-semibold">实造记录：</span>
                        {item.actual_result_md}
                      </div>
                    )}

                    {(item.tool_calls.length > 0 || item.evidence.length > 0) && (
                      <div className="pt-0.5">
                        <button
                          type="button"
                          onClick={() =>
                            setExpandedAuditIds((prev) => ({
                              ...prev,
                              [item.id]: !prev[item.id],
                            }))
                          }
                          className="inline-flex items-center gap-1 text-[11px] font-medium text-blue-700 hover:underline"
                        >
                          {auditsExpanded ? (
                            <ChevronDown className="w-3.5 h-3.5" />
                          ) : (
                            <ChevronRight className="w-3.5 h-3.5" />
                          )}
                          查看 MCP / 工具调用审计（{item.tool_calls.length} 次调用 ·{" "}
                          {item.evidence.length} 条证据）
                        </button>

                        {auditsExpanded && (
                          <div className="mt-2 rounded-lg border border-slate-200 bg-slate-50/80 p-3 space-y-2 text-[11px]">
                            {item.tool_calls.map((tc, i) => (
                              <div
                                key={`${tc.tool_name}-${i}`}
                                className="flex items-start gap-2 border-b border-slate-200/60 pb-1.5 last:border-0 last:pb-0"
                              >
                                {tc.ok ? (
                                  <CheckCircle2 className="w-3.5 h-3.5 text-emerald-600 shrink-0 mt-0.5" />
                                ) : (
                                  <XCircle className="w-3.5 h-3.5 text-rose-600 shrink-0 mt-0.5" />
                                )}
                                <div className="min-w-0 flex-1 space-y-0.5">
                                  <div className="flex flex-wrap items-center gap-1.5">
                                    <span className="font-mono font-semibold text-slate-800">
                                      {tc.tool_name}
                                    </span>
                                    {tc.server_name && (
                                      <span className="rounded bg-white border border-slate-200 px-1.5 py-0.2 text-[10px] text-slate-500">
                                        MCP: {tc.server_name}
                                      </span>
                                    )}
                                    <span className="text-slate-400">{tc.duration_ms}ms</span>
                                  </div>
                                  <div className="text-slate-600 break-all">{tc.summary}</div>
                                </div>
                              </div>
                            ))}
                            {item.evidence.length > 0 && (
                              <div className="pt-1 border-t border-slate-200">
                                <div className="font-semibold text-slate-700 mb-1">核验证据：</div>
                                <ul className="list-disc pl-4 space-y-0.5 text-slate-600">
                                  {item.evidence.map((ev, idx) => (
                                    <li key={idx}>{ev}</li>
                                  ))}
                                </ul>
                              </div>
                            )}
                          </div>
                        )}
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          </div>
        </div>
      )}

      <ConfirmDialog
        open={confirmDelete !== null}
        title={
          confirmDelete?.kind === "plan"
            ? `删除造数计划「${confirmDelete.plan.name}」？`
            : `删除造数项「${confirmDelete?.item.title ?? ""}」？`
        }
        description="删除后本地计划记录将被清除（已同步至飞书云文档的内容不会受影响）。"
        busy={busyAction === "delete"}
        onCancel={() => setConfirmDelete(null)}
        onConfirm={() => void handleConfirmDelete()}
      />
    </div>
  );
}
