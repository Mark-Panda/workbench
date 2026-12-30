import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import {
  Archive,
  ArchiveRestore,
  ArrowLeft,
  Bot,
  CheckCircle2,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  Clock,
  Database,
  Download,
  ExternalLink,
  Eye,
  FileCode2,
  FileText,
  GitBranch,
  History,
  KeyRound,
  Layers,
  ListChecks,
  Loader2,
  MessageSquare,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  RotateCcw,
  Search,
  Share2,
  ShieldCheck,
  Sparkles,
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
  PrdMindmapTree,
  RequirementBaselineItem,
  RequirementImportJob,
  RequirementItem,
  SyncOperationItem,
  TestCaseItem,
  TestCredentialItem,
} from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";
import { AgentBatchRunModal } from "./AgentBatchRunModal";
import {
  CaseEditorDrawer,
  CasePreviewDrawer,
  CaseRevisionsDrawer,
} from "./CaseDetailDrawers";
import { CaseEditDrawer } from "./CaseEditDrawer";
import { CredentialsTab } from "./CredentialsTab";
import { TestDataPrepTab } from "./TestDataPrepTab";

interface RequirementsFeatureProps {
  requirements: RequirementItem[];
  agents: AgentItem[];
  feishuBots: FeishuBotItem[];
  onRefreshGlobal: () => Promise<void>;
  onRunWebCases: (opts: {
    requirementId?: string;
    testCaseIds?: string[];
    title?: string;
  }) => Promise<void>;
  onOpenTestRun?: (runId: string) => void;
}

type TopViewTab = "prds" | "imports" | "cases" | "credentials";
type DetailTab = "mindmap" | "cases" | "data_prep" | "source" | "sync";

const importStateMeta: Record<
  string,
  { label: string; tone: "neutral" | "blue" | "emerald" | "amber" | "rose" }
> = {
  queued: { label: "排队中", tone: "neutral" },
  running: { label: "处理中", tone: "blue" },
  succeeded: { label: "已完成", tone: "emerald" },
  failed: { label: "失败", tone: "rose" },
};

const importStageLabels: Record<string, string> = {
  queued: "已入队等待执行",
  reading: "读取飞书文档 / 思维笔记",
  mcp_enrich: "调用挂载 MCP 检索业务规则",
  planning: "语义分段规划与独立查漏",
  drafting: "初始化拆分 Agent 与能力",
  generating: "并发分批生成测试用例",
  saving: "写入新版本、导图与用例",
  publishing: "发布飞书白板思维导图",
  done: "拆分完成",
  failed: "执行失败",
};

const splitPipelineSteps = [
  { key: "mcp_enrich", label: "MCP 检索" },
  { key: "planning", label: "分段规划查漏" },
  { key: "generating", label: "分批生成用例" },
  { key: "saving", label: "落库保存" },
  { key: "done", label: "完成" },
] as const;

function splitStageStepIndex(stage: string): number {
  switch (stage) {
    case "queued":
    case "reading":
    case "drafting":
      return 0;
    case "mcp_enrich":
      return 1;
    case "planning":
      return 2;
    case "generating":
      return 3;
    case "saving":
    case "publishing":
      return 4;
    case "done":
      return 5;
    default:
      return 0;
  }
}

function jobSourceMeta(sourceType: string): {
  label: string;
  tone: "blue" | "emerald" | "neutral";
} {
  if (sourceType === "resplit") return { label: "重新拆分", tone: "blue" };
  if (sourceType === "feishu_docx" || sourceType === "feishu_mindnote") {
    return { label: "飞书导入", tone: "emerald" };
  }
  return { label: "需求拆分", tone: "neutral" };
}

function formatElapsedSec(createdAt: string, nowMs: number): string {
  const start = Date.parse(createdAt);
  if (!Number.isFinite(start)) return "";
  const sec = Math.max(0, Math.floor((nowMs - start) / 1000));
  if (sec < 60) return `${sec}s`;
  const m = Math.floor(sec / 60);
  const s = sec % 60;
  return `${m}分${s}秒`;
}

const syncStateMeta: Record<
  string,
  { label: string; tone: "neutral" | "blue" | "emerald" | "amber" | "rose" }
> = {
  succeeded: { label: "已同步", tone: "emerald" },
  failed: { label: "同步失败", tone: "rose" },
  pending: { label: "待同步", tone: "amber" },
  conflict: { label: "同步冲突", tone: "rose" },
};

function isImportActive(job: RequirementImportJob): boolean {
  return job.state === "queued" || job.state === "running";
}

function exportFreemindXml(tree: PrdMindmapTree): string {
  const esc = (s: string) =>
    s
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  const lines = [`<map version="1.0.1">`, `  <node TEXT="${esc(tree.root)}">`];
  for (const m of tree.modules) {
    lines.push(`    <node TEXT="${esc(m.title)}">`);
    for (const sc of m.scenarios) {
      lines.push(`      <node TEXT="${esc(sc.title)}">`);
      for (const c of sc.cases) {
        lines.push(
          `        <node TEXT="${esc(`[${c.acceptance_id}] ${c.title} (${c.platform})`)}" />`,
        );
      }
      lines.push(`      </node>`);
    }
    lines.push(`    </node>`);
  }
  lines.push(`  </node>`, `</map>`);
  return lines.join("\n");
}

function exportPlantUml(tree: PrdMindmapTree): string {
  const clean = (s: string) => s.replace(/[\r\n]/g, " ").replace(/\*/g, "·").trim().slice(0, 48);
  const lines = ["@startmindmap", `* ${clean(tree.root)}`];
  for (const m of tree.modules) {
    lines.push(`** ${clean(m.title)}`);
    for (const sc of m.scenarios) {
      lines.push(`*** ${clean(sc.title)}`);
      for (const c of sc.cases) {
        lines.push(`**** [${clean(c.acceptance_id)}][${clean(c.platform)}] ${clean(c.title)}`);
      }
    }
  }
  lines.push("@endmindmap");
  return lines.join("\n");
}

function buildFallbackMindmap(req: RequirementItem): PrdMindmapTree {
  if (req.mindmap && req.mindmap.modules.length > 0) {
    return req.mindmap;
  }
  const byMod = new Map<string, TestCaseItem[]>();
  for (const c of req.cases) {
    const mod = (c.module_path || "核心验收模块").split("/")[0]?.trim() || "核心验收模块";
    const list = byMod.get(mod) ?? [];
    list.push(c);
    byMod.set(mod, list);
  }
  return {
    root: req.title,
    modules: Array.from(byMod.entries()).map(([modTitle, cases]) => ({
      title: modTitle,
      scenarios: [
        {
          title: "已关联测试用例",
          cases: cases.map((c) => ({
            acceptance_id: c.acceptance_id || "AC",
            title: c.title,
            platform: c.platform || "web",
            priority: c.priority || "P1",
            test_case_id: c.id,
            base_record_id: c.base_record_id,
          })),
        },
      ],
    })),
    source_coverage: req.mindmap?.source_coverage ?? null,
  };
}

function sourceTypeLabel(sourceType: string): string {
  if (sourceType === "feishu_mindnote") return "飞书思维笔记";
  if (sourceType === "feishu_docx") return "飞书文档";
  return "本地录入";
}

function caseStatusBadge(c: TestCaseItem): {
  label: string;
  tone: "neutral" | "blue" | "emerald" | "amber" | "rose";
} {
  if (c.archived) return { label: "已归档", tone: "amber" };
  if (c.sync_state && syncStateMeta[c.sync_state]) return syncStateMeta[c.sync_state];
  if (c.base_record_id) return { label: "已同步飞书", tone: "emerald" };
  if (c.review_status === "approved") return { label: "已确认", tone: "blue" };
  return { label: "草稿", tone: "neutral" };
}

export function RequirementsFeature({
  requirements,
  agents,
  feishuBots,
  onRefreshGlobal,
  onRunWebCases,
  onOpenTestRun,
}: RequirementsFeatureProps) {
  const adapter = usePlatformAdapter();
  const { pushToast } = useToast();

  const prdAgents = useMemo(
    () =>
      agents.filter((a) => a.enabled && (a.category === "prd" || a.category === "general")),
    [agents],
  );

  // 顶层视图与钻取状态
  const [topTab, setTopTab] = useState<TopViewTab>("prds");
  const [activeReqId, setActiveReqId] = useState<string | null>(null);
  const [detailTab, setDetailTab] = useState<DetailTab>("mindmap");

  // 附属数据状态（导入任务 / 跨端独立用例库 / 加密账号 / 基线 / 同步账本）
  const [importJobs, setImportJobs] = useState<RequirementImportJob[]>([]);
  const [allCases, setAllCases] = useState<TestCaseItem[]>([]);
  const [credentials, setCredentials] = useState<TestCredentialItem[]>([]);
  const [baselines, setBaselines] = useState<RequirementBaselineItem[]>([]);
  const [syncOps, setSyncOps] = useState<SyncOperationItem[]>([]);

  // 通用交互反馈
  const [busy, setBusy] = useState(false);
  const [runningTarget, setRunningTarget] = useState<string | null>(null);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);
  const [confirmTarget, setConfirmTarget] = useState<
    | { kind: "req"; item: RequirementItem }
    | { kind: "case"; item: TestCaseItem }
    | { kind: "archive"; item: TestCaseItem; archived: boolean }
    | { kind: "import_job"; item: RequirementImportJob }
    | null
  >(null);
  const [retryingJobId, setRetryingJobId] = useState<string | null>(null);

  // 一级需求列表筛选分页
  const [reqSearch, setReqSearch] = useState("");
  const [reqStatusFilter, setReqStatusFilter] = useState<"all" | "approved" | "draft">("all");
  const [reqPage, setReqPage] = useState(1);
  const reqPageSize = 6;

  // 二级需求内用例筛选、分页与导图折叠
  const [caseSearch, setCaseSearch] = useState("");
  const [casePlatformFilter, setCasePlatformFilter] = useState<string>("all");
  const [showArchivedCases, setShowArchivedCases] = useState(false);
  const [casePage, setCasePage] = useState(1);
  const casePageSize = 8;
  const [selectedCaseIds, setSelectedCaseIds] = useState<string[]>([]);
  const [collapsedModules, setCollapsedModules] = useState<Record<string, boolean>>({});
  const [coverageOpen, setCoverageOpen] = useState(true);
  const [splitAuditOpen, setSplitAuditOpen] = useState(false);

  // 独立跨端用例库筛选与分页
  const [libScope, setLibScope] = useState<"all" | "standalone">("all");
  const [libPlatformFilter, setLibPlatformFilter] = useState<string>("all");
  const [libSearch, setLibSearch] = useState("");
  const [libShowArchived, setLibShowArchived] = useState(false);
  const [libPage, setLibPage] = useState(1);
  const libPageSize = 8;
  const [selectedLibCaseIds, setSelectedLibCaseIds] = useState<string[]>([]);

  // 拆分 / 导入新需求表单
  const [splitOpen, setSplitOpen] = useState(false);
  const [splitMode, setSplitMode] = useState<"manual" | "feishu">("manual");
  const [feishuAsyncMode, setFeishuAsyncMode] = useState(true);
  const [publishMindmapOnImport, setPublishMindmapOnImport] = useState(false);
  const [reqTitle, setReqTitle] = useState("");
  const [reqContent, setReqContent] = useState("");
  const [feishuDocUrl, setFeishuDocUrl] = useState("");
  const [feishuRevision, setFeishuRevision] = useState("rev-1");
  const [selectedBotId, setSelectedBotId] = useState(feishuBots[0]?.id ?? "");
  const [selectedAgentId, setSelectedAgentId] = useState(prdAgents[0]?.id ?? "");
  const [selectedPlatforms, setSelectedPlatforms] = useState<string[]>(["web"]);
  const [defaultTargetUrl, setDefaultTargetUrl] = useState("");

  // 重新拆分控制条与异步进度追踪
  const [resplitAgentId, setResplitAgentId] = useState("");
  const [resplitPlatforms, setResplitPlatforms] = useState<string[]>(["web"]);
  const [resplitPublishMindmap, setResplitPublishMindmap] = useState(false);
  const [resplitting, setResplitting] = useState(false);
  const [recentTrackedJobIds, setRecentTrackedJobIds] = useState<string[]>([]);
  const [dismissedJobIds, setDismissedJobIds] = useState<string[]>([]);
  const [clockMs, setClockMs] = useState(() => Date.now());
  const activeJobIdsRef = useRef<Set<string>>(new Set());
  const notifiedJobIdsRef = useRef<Set<string>>(new Set());

  // 基线确认与飞书多维表格同步面板
  const [baselineOpen, setBaselineOpen] = useState(false);
  const [baselineNo, setBaselineNo] = useState("");
  const [baseAppToken, setBaseAppToken] = useState("");
  const [baseTableId, setBaseTableId] = useState("");
  const [baselineBotId, setBaselineBotId] = useState(feishuBots[0]?.id ?? "");
  const [approvingBaseline, setApprovingBaseline] = useState(false);
  const [withdrawTargetId, setWithdrawTargetId] = useState<string | null>(null);
  const [withdrawReason, setWithdrawReason] = useState("");

  // 各类抽屉与模态框
  const [previewCase, setPreviewCase] = useState<TestCaseItem | null>(null);
  const [editorState, setEditorState] = useState<{
    open: boolean;
    editingCase: TestCaseItem | null;
    defaultRequirementId: string | null;
    defaultAcceptanceId: string;
  }>({
    open: false,
    editingCase: null,
    defaultRequirementId: null,
    defaultAcceptanceId: "AC-01",
  });
  const [revisionCase, setRevisionCase] = useState<TestCaseItem | null>(null);
  const [caseEditOpen, setCaseEditOpen] = useState(false);
  const [batchModal, setBatchModal] = useState<{
    requirementId: string | null;
    cases: TestCaseItem[];
    initialDataPlanId?: string | null;
  } | null>(null);

  useEffect(() => {
    if (selectedAgentId && prdAgents.some((a) => a.id === selectedAgentId)) {
      return;
    }
    const next = prdAgents[0]?.id ?? "";
    if (next !== selectedAgentId) setSelectedAgentId(next);
  }, [prdAgents, selectedAgentId]);

  useEffect(() => {
    if (!resplitAgentId && prdAgents[0]) {
      setResplitAgentId(prdAgents[0].id);
    }
  }, [prdAgents, resplitAgentId]);

  useEffect(() => {
    if (!selectedBotId && feishuBots[0]) setSelectedBotId(feishuBots[0].id);
    if (!baselineBotId && feishuBots[0]) setBaselineBotId(feishuBots[0].id);
  }, [feishuBots, selectedBotId, baselineBotId]);

  const syncImportJobs = useCallback(async () => {
    try {
      const jobs = await adapter.requirements.listImportJobs();
      setImportJobs(jobs);

      const newlyActive: string[] = [];
      let completedAny = false;
      for (const job of jobs) {
        if (isImportActive(job)) {
          if (!activeJobIdsRef.current.has(job.id)) {
            activeJobIdsRef.current.add(job.id);
            newlyActive.push(job.id);
          }
        } else if (
          activeJobIdsRef.current.has(job.id) &&
          !notifiedJobIdsRef.current.has(job.id)
        ) {
          activeJobIdsRef.current.delete(job.id);
          notifiedJobIdsRef.current.add(job.id);
          completedAny = true;
          if (job.state === "succeeded") {
            const msg =
              job.progress_message ||
              `需求「${job.source_ref}」${job.source_type === "resplit" ? "重新拆分" : "导入拆分"}完成`;
            setFeedback({ kind: "ok", text: msg });
            pushToast("success", msg);
          } else if (job.state === "failed") {
            const msg = `需求「${job.source_ref}」拆分失败：${
              job.error_message ?? job.progress_message ?? "未知错误"
            }`;
            setFeedback({ kind: "err", text: msg });
            pushToast("error", msg);
          }
        }
      }

      if (newlyActive.length > 0) {
        setRecentTrackedJobIds((prev) => Array.from(new Set([...newlyActive, ...prev])).slice(0, 20));
      }
      if (completedAny) {
        void onRefreshGlobal();
      }
    } catch {
      // ignore non-fatal jobs refresh failure
    }
  }, [adapter, onRefreshGlobal, pushToast]);

  const loadAuxData = useCallback(async () => {
    try {
      const [jobs, cases, creds, bls, ops] = await Promise.all([
        adapter.requirements.listImportJobs().catch(() => [] as RequirementImportJob[]),
        adapter.requirements.listTestCases(null).catch(() => [] as TestCaseItem[]),
        adapter.testCredentials.list().catch(() => [] as TestCredentialItem[]),
        adapter.requirements.listBaselines(null).catch(() => [] as RequirementBaselineItem[]),
        adapter.requirements.listSyncOperations(null).catch(() => [] as SyncOperationItem[]),
      ]);
      setImportJobs(jobs);
      const runningIds = jobs.filter(isImportActive).map((j) => j.id);
      for (const id of runningIds) {
        activeJobIdsRef.current.add(id);
      }
      if (runningIds.length > 0) {
        setRecentTrackedJobIds((prev) => Array.from(new Set([...runningIds, ...prev])).slice(0, 20));
      }
      setAllCases(cases);
      setCredentials(creds);
      setBaselines(bls);
      setSyncOps(ops);
    } catch {
      // ignore non-fatal aux refresh failure
    }
  }, [adapter]);

  useEffect(() => {
    void loadAuxData();
  }, [loadAuxData, requirements]);

  // 实时订阅后端拆分/导入任务进度事件（避免仅依赖轮询）
  useEffect(() => {
    let alive = true;
    let unlisten: (() => void) | undefined;
    void adapter.events
      .subscribe((evt) => {
        if (!alive) return;
        if (
          evt.type === "data_changed" &&
          (evt.domain === "requirement_jobs" || evt.domain === "requirements")
        ) {
          void syncImportJobs();
        }
      })
      .then((fn) => {
        if (alive) unlisten = fn;
        else fn();
      });
    return () => {
      alive = false;
      unlisten?.();
    };
  }, [adapter, syncImportJobs]);

  // 有排队/运行中的拆分或导入任务时每 1.5 秒兜底刷新进度，并驱动已耗时计时器
  const activeImportCount = useMemo(
    () => importJobs.filter(isImportActive).length,
    [importJobs],
  );

  useEffect(() => {
    if (activeImportCount === 0) return;
    const pollTimer = setInterval(() => {
      void syncImportJobs();
    }, 1500);
    const clockTimer = setInterval(() => {
      setClockMs(Date.now());
    }, 1000);
    return () => {
      clearInterval(pollTimer);
      clearInterval(clockTimer);
    };
  }, [activeImportCount, syncImportJobs]);

  const activeReq = useMemo(
    () => requirements.find((r) => r.id === activeReqId) ?? null,
    [requirements, activeReqId],
  );

  const activeJobByReqId = useMemo(() => {
    const map = new Map<string, RequirementImportJob>();
    for (const job of importJobs) {
      if (job.requirement_id && isImportActive(job) && !map.has(job.requirement_id)) {
        map.set(job.requirement_id, job);
      }
    }
    return map;
  }, [importJobs]);

  const activeReqJob = useMemo(() => {
    if (!activeReq) return null;
    const running = activeJobByReqId.get(activeReq.id);
    if (running) return running;
    const latest = importJobs.find((j) => j.requirement_id === activeReq.id);
    if (!latest || dismissedJobIds.includes(latest.id)) return null;
    if (recentTrackedJobIds.includes(latest.id)) return latest;
    const updatedMs = Date.parse(latest.updated_at);
    if (Number.isFinite(updatedMs) && Date.now() - updatedMs < 5 * 60 * 1000) {
      return latest;
    }
    return null;
  }, [activeReq, activeJobByReqId, importJobs, dismissedJobIds, recentTrackedJobIds]);

  const isActiveReqResplitting = Boolean(activeReqJob && isImportActive(activeReqJob));

  // 同步当前需求的重新拆分默认平台，并在重新拆分落库后自动清理已失效的勾选 ID
  useEffect(() => {
    if (!activeReq) return;
    const activeCases = activeReq.cases.filter((c) => !c.archived);
    const uniq = Array.from(
      new Set(activeCases.map((c) => c.platform).filter(Boolean)),
    );
    setResplitPlatforms(uniq.length > 0 ? uniq : ["web"]);
    const validIds = new Set(activeCases.map((c) => c.id));
    setSelectedCaseIds((prev) => {
      const kept = prev.filter((id) => validIds.has(id));
      if (kept.length > 0) return kept;
      return activeCases.map((c) => c.id);
    });
  }, [activeReq]);

  const reqTitleById = useMemo(() => {
    const map = new Map<string, string>();
    for (const r of requirements) map.set(r.id, r.title);
    return map;
  }, [requirements]);

  // 一级需求过滤与分页
  const filteredReqs = useMemo(() => {
    const q = reqSearch.trim().toLowerCase();
    return requirements.filter((r) => {
      if (reqStatusFilter === "approved" && r.status !== "approved") return false;
      if (reqStatusFilter === "draft" && r.status === "approved") return false;
      if (!q) return true;
      return (
        r.title.toLowerCase().includes(q) ||
        (r.split_agent_name ?? "").toLowerCase().includes(q) ||
        r.cases.some(
          (c) =>
            c.title.toLowerCase().includes(q) || c.acceptance_id.toLowerCase().includes(q),
        )
      );
    });
  }, [requirements, reqSearch, reqStatusFilter]);

  const reqTotalPages = Math.max(1, Math.ceil(filteredReqs.length / reqPageSize));
  const pagedReqs = useMemo(() => {
    const safe = Math.min(reqPage, reqTotalPages);
    return filteredReqs.slice((safe - 1) * reqPageSize, safe * reqPageSize);
  }, [filteredReqs, reqPage, reqTotalPages]);

  // 二级需求内用例筛选与分页
  const filteredActiveCases = useMemo(() => {
    if (!activeReq) return [];
    const q = caseSearch.trim().toLowerCase();
    return activeReq.cases.filter((c) => {
      if (!showArchivedCases && c.archived) return false;
      if (casePlatformFilter !== "all" && c.platform !== casePlatformFilter) return false;
      if (!q) return true;
      return (
        c.title.toLowerCase().includes(q) ||
        c.acceptance_id.toLowerCase().includes(q) ||
        c.module_path.toLowerCase().includes(q) ||
        c.assertion_spec.toLowerCase().includes(q)
      );
    });
  }, [activeReq, caseSearch, casePlatformFilter, showArchivedCases]);

  const caseTotalPages = Math.max(1, Math.ceil(filteredActiveCases.length / casePageSize));
  const pagedActiveCases = useMemo(() => {
    const safe = Math.min(casePage, caseTotalPages);
    return filteredActiveCases.slice((safe - 1) * casePageSize, safe * casePageSize);
  }, [filteredActiveCases, casePage, caseTotalPages]);

  // 独立跨端用例库筛选与分页
  const filteredLibCases = useMemo(() => {
    const q = libSearch.trim().toLowerCase();
    return allCases.filter((c) => {
      if (libScope === "standalone" && c.requirement_id !== null) return false;
      if (!libShowArchived && c.archived) return false;
      if (libPlatformFilter !== "all" && c.platform !== libPlatformFilter) return false;
      if (!q) return true;
      return (
        c.title.toLowerCase().includes(q) ||
        c.acceptance_id.toLowerCase().includes(q) ||
        c.module_path.toLowerCase().includes(q) ||
        c.platform.toLowerCase().includes(q)
      );
    });
  }, [allCases, libScope, libShowArchived, libPlatformFilter, libSearch]);

  const libTotalPages = Math.max(1, Math.ceil(filteredLibCases.length / libPageSize));
  const pagedLibCases = useMemo(() => {
    const safe = Math.min(libPage, libTotalPages);
    return filteredLibCases.slice((safe - 1) * libPageSize, safe * libPageSize);
  }, [filteredLibCases, libPage, libTotalPages]);

  const activeBaselines = useMemo(
    () => (activeReq ? baselines.filter((b) => b.requirement_id === activeReq.id) : []),
    [baselines, activeReq],
  );
  const activeSyncOps = useMemo(
    () => (activeReq ? syncOps.filter((s) => s.requirement_id === activeReq.id) : []),
    [syncOps, activeReq],
  );

  function enterRequirement(req: RequirementItem) {
    setActiveReqId(req.id);
    setDetailTab("mindmap");
    setCaseSearch("");
    setCasePlatformFilter("all");
    setShowArchivedCases(false);
    setCasePage(1);
    setSelectedCaseIds(req.cases.filter((c) => !c.archived).map((c) => c.id));
    setCollapsedModules({});
    setBaselineOpen(false);
    setBaselineNo(`BL-${new Date().toISOString().slice(0, 10).replace(/-/g, "")}`);
  }

  function togglePlatformInList(
    plat: string,
    setter: React.Dispatch<React.SetStateAction<string[]>>,
  ) {
    setter((prev) => {
      if (prev.includes(plat)) {
        return prev.length > 1 ? prev.filter((p) => p !== plat) : prev;
      }
      return [...prev, plat];
    });
  }

  async function refreshEverything() {
    await onRefreshGlobal();
    await loadAuxData();
  }

  async function triggerWebRun(
    key: string,
    opts: { requirementId?: string; testCaseIds?: string[]; title?: string },
  ) {
    setRunningTarget(key);
    try {
      await onRunWebCases(opts);
    } finally {
      setRunningTarget(null);
    }
  }

  function runSingleCase(tc: TestCaseItem) {
    if (tc.archived) {
      pushToast("error", "已归档用例不可直接执行，请先取消归档。");
      return;
    }
    if (tc.platform === "web" && tc.target_url.trim()) {
      void triggerWebRun(`tc:${tc.id}`, {
        testCaseIds: [tc.id],
        title: `用例执行：${tc.title}`,
      });
    } else {
      setBatchModal({ requirementId: tc.requirement_id, cases: [tc] });
    }
  }

  async function handleSplitSubmit(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setFeedback(null);
    try {
      const primaryPlatform = selectedPlatforms[0] ?? "web";
      if (splitMode === "feishu" && retryingJobId) {
        const job = await adapter.requirements.retryImportJob(retryingJobId, {
          doc_url_or_token: feishuDocUrl.trim(),
          revision: feishuRevision.trim() || "rev-1",
          default_platform: primaryPlatform,
          platforms: selectedPlatforms,
          default_target_url: defaultTargetUrl.trim(),
          feishu_bot_id: selectedBotId || null,
          agent_id: selectedAgentId || null,
          publish_feishu_mindmap: publishMindmapOnImport,
        });
        setImportJobs((prev) => [job, ...prev.filter((j) => j.id !== job.id)]);
        setRetryingJobId(null);
        setSplitOpen(false);
        setFeishuDocUrl("");
        setActiveReqId(null);
        setTopTab("imports");
        const msg = "已按编辑后的参数重新提交飞书导入任务，正在后台分阶段执行。";
        setFeedback({ kind: "ok", text: msg });
        pushToast("success", msg);
        return;
      }

      if (splitMode === "feishu" && feishuAsyncMode) {
        const job = await adapter.requirements.queueImportJob({
          doc_url_or_token: feishuDocUrl.trim(),
          revision: feishuRevision.trim() || "rev-1",
          default_platform: primaryPlatform,
          platforms: selectedPlatforms,
          default_target_url: defaultTargetUrl.trim(),
          feishu_bot_id: selectedBotId || null,
          agent_id: selectedAgentId || null,
          publish_feishu_mindmap: publishMindmapOnImport,
        });
        setImportJobs((prev) => [job, ...prev.filter((j) => j.id !== job.id)]);
        setSplitOpen(false);
        setFeishuDocUrl("");
        setActiveReqId(null);
        setTopTab("imports");
        const msg = "飞书导入任务已受理，正在后台分阶段读取、拆分与生成思维导图。";
        setFeedback({ kind: "ok", text: msg });
        pushToast("success", msg);
        return;
      }

      const saved =
        splitMode === "feishu"
          ? await adapter.requirements.splitFeishuDoc({
              doc_url_or_token: feishuDocUrl.trim(),
              default_platform: primaryPlatform,
              platforms: selectedPlatforms,
              default_target_url: defaultTargetUrl.trim(),
              feishu_bot_id: selectedBotId || null,
              agent_id: selectedAgentId || null,
              publish_feishu_mindmap: publishMindmapOnImport,
            })
          : await adapter.requirements.split({
              title: reqTitle.trim(),
              content_md: reqContent.trim(),
              source_type: "manual",
              default_platform: primaryPlatform,
              platforms: selectedPlatforms,
              default_target_url: defaultTargetUrl.trim(),
              agent_id: selectedAgentId || null,
            });
      setSplitOpen(false);
      setReqTitle("");
      setReqContent("");
      setFeishuDocUrl("");
      const msg = `已将需求「${saved.title}」拆解为思维导图与 ${saved.cases.length} 条可执行测试用例。`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
      await refreshEverything();
      setTopTab("prds");
      enterRequirement(saved);
    } catch (err) {
      const msg = formatError(err, "需求拆分失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusy(false);
    }
  }

  async function handleResplit() {
    if (!activeReq) return;
    setResplitting(true);
    setFeedback(null);
    try {
      const job = await adapter.requirements.queueResplitJob({
        requirement_id: activeReq.id,
        agent_id: resplitAgentId || null,
        platforms: resplitPlatforms,
        publish_feishu_mindmap: resplitPublishMindmap,
        feishu_bot_id: selectedBotId || null,
      });
      activeJobIdsRef.current.add(job.id);
      setClockMs(Date.now());
      setDismissedJobIds((prev) => prev.filter((id) => id !== job.id));
      setRecentTrackedJobIds((prev) => Array.from(new Set([job.id, ...prev])).slice(0, 20));
      setImportJobs((prev) => [job, ...prev.filter((j) => j.id !== job.id)]);
      const msg = `已提交后台重新拆分任务（目标版本 ${job.revision}），下方实时展示分段规划与用例生成进度。`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("info", msg);
    } catch (err) {
      const msg = formatError(err, "提交重新拆分任务失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setResplitting(false);
    }
  }

  async function handlePublishFeishuMindmap() {
    if (!activeReq) return;
    setBusy(true);
    setFeedback(null);
    try {
      const updated = await adapter.requirements.publishFeishuMindmap(
        activeReq.id,
        selectedBotId || null,
      );
      const msg = updated.mindmap_feishu_url
        ? `已将思维导图发布到飞书云文档白板：${updated.mindmap_feishu_url}`
        : "已发布飞书白板思维导图。";
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
      await refreshEverything();
    } catch (err) {
      const msg = formatError(err, "发布飞书白板思维导图失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusy(false);
    }
  }

  async function handleApproveBaseline(e: FormEvent) {
    e.preventDefault();
    if (!activeReq) return;
    setApprovingBaseline(true);
    setFeedback(null);
    try {
      const res = await adapter.requirements.approveBaseline({
        requirement_id: activeReq.id,
        baseline_no: baselineNo.trim() || `BL-${Date.now()}`,
        case_ids: selectedCaseIds,
        base_app_token: baseAppToken.trim(),
        base_table_id: baseTableId.trim(),
        feishu_bot_id: baselineBotId || null,
      });
      const msg =
        res.sync_operations.length > 0
          ? `基线「${res.baseline.baseline_no}」已确认：飞书多维表格同步成功 ${res.synced_count} 条，失败 ${res.failed_count} 条。`
          : `本地需求基线「${res.baseline.baseline_no}」已确认（未填写飞书多维表格 Token，仅完成本地冻结）。`;
      setFeedback({ kind: res.failed_count > 0 ? "err" : "ok", text: msg });
      pushToast(res.failed_count > 0 ? "info" : "success", msg);
      setBaselineOpen(false);
      await refreshEverything();
      setDetailTab("sync");
    } catch (err) {
      const msg = formatError(err, "确认基线失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setApprovingBaseline(false);
    }
  }

  async function handleWithdrawBaseline(baselineId: string) {
    setBusy(true);
    try {
      const updated = await adapter.requirements.withdrawBaseline(
        baselineId,
        withdrawReason.trim() || "人工撤回基线",
      );
      setWithdrawTargetId(null);
      setWithdrawReason("");
      pushToast("info", `基线「${updated.baseline_no}」已撤回。`);
      await refreshEverything();
    } catch (err) {
      pushToast("error", formatError(err, "撤回基线失败"));
    } finally {
      setBusy(false);
    }
  }

  async function handleRetrySync(opKey: string) {
    setBusy(true);
    try {
      const op = await adapter.requirements.retrySyncOperation(opKey, baselineBotId || null);
      pushToast(
        op.state === "succeeded" ? "success" : "error",
        op.state === "succeeded"
          ? `同步操作 ${opKey} 重试成功。`
          : `同步操作 ${opKey} 重试失败：${op.detail}`,
      );
      await refreshEverything();
    } catch (err) {
      pushToast("error", formatError(err, "重试同步失败"));
    } finally {
      setBusy(false);
    }
  }

  async function handleExportMindmap(
    title: string,
    tree: PrdMindmapTree,
    format: "mm" | "puml",
  ) {
    setBusy(true);
    setFeedback(null);
    try {
      const content = format === "mm" ? exportFreemindXml(tree) : exportPlantUml(tree);
      const savedPath = await adapter.storage.exportFile(`${title}.${format}`, content);
      const msg = `思维导图（.${format}）已导出至受控目录：${savedPath}`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
    } catch (err) {
      const msg = formatError(err, "导出思维导图失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusy(false);
    }
  }

  async function handleConfirmAction() {
    if (!confirmTarget) return;
    setBusy(true);
    try {
      if (confirmTarget.kind === "req") {
        await adapter.requirements.delete(confirmTarget.item.id);
        pushToast("success", `已删除需求「${confirmTarget.item.title}」及其关联测试用例。`);
        if (activeReqId === confirmTarget.item.id) {
          setActiveReqId(null);
        }
      } else if (confirmTarget.kind === "case") {
        await adapter.requirements.deleteTestCase(confirmTarget.item.id);
        pushToast("success", `已删除测试用例「${confirmTarget.item.title}」。`);
      } else if (confirmTarget.kind === "archive") {
        await adapter.requirements.archiveTestCase({
          id: confirmTarget.item.id,
          archived: confirmTarget.archived,
          expectedRevision: confirmTarget.item.revision,
          reason: confirmTarget.archived ? "人工归档测试用例" : "人工取消归档测试用例",
        });
        pushToast(
          "success",
          confirmTarget.archived
            ? `已归档用例「${confirmTarget.item.title}」（不再进入测试执行）。`
            : `已恢复用例「${confirmTarget.item.title}」。`,
        );
      } else if (confirmTarget.kind === "import_job") {
        await adapter.requirements.deleteImportJob(confirmTarget.item.id);
        setImportJobs((prev) => prev.filter((j) => j.id !== confirmTarget.item.id));
        if (retryingJobId === confirmTarget.item.id) {
          setRetryingJobId(null);
        }
        pushToast("success", "已删除该拆分/导入任务记录。");
      }
      setConfirmTarget(null);
      await refreshEverything();
    } catch (err) {
      const msg = formatError(err, "操作失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusy(false);
    }
  }

  async function handleOpenImportJobResult(reqId: string) {
    await refreshEverything();
    const fresh = requirements.find((r) => r.id === reqId);
    if (fresh) {
      setTopTab("prds");
      enterRequirement(fresh);
    } else {
      // onRefreshGlobal 完成后立即设置 activeReqId，待下一帧 props 更新后自动展开
      setTopTab("prds");
      setActiveReqId(reqId);
      setDetailTab("mindmap");
    }
  }

  const activeMindmap = activeReq ? buildFallbackMindmap(activeReq) : null;
  const coverageLineMap = useMemo(() => {
    const map = new Map<number, string[]>();
    for (const pt of activeMindmap?.source_coverage?.points ?? []) {
      if (pt.source_line && pt.source_line > 0) {
        const list = map.get(pt.source_line) ?? [];
        list.push(pt.acceptance_id);
        map.set(pt.source_line, list);
      }
    }
    return map;
  }, [activeMindmap]);

  return (
    <div className="space-y-5">
      {/* 顶栏 */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-xl font-semibold text-slate-900">需求拆分为测试用例</h2>
          <p className="text-sm text-slate-500 mt-0.5">
            支持长文档分段全量覆盖拆分、飞书文档/Wiki/思维笔记异步导入、白板导图与多维表格基线同步、对话式修改用例及本地加密测试账号库。
          </p>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => void refreshEverything()}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-2 text-sm text-slate-700 hover:bg-slate-50"
          >
            <RefreshCw className="w-4 h-4" />
            刷新
          </button>
          <button
            type="button"
            onClick={() => setSplitOpen((v) => !v)}
            className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-2 text-sm font-medium text-white hover:bg-blue-700"
          >
            <Sparkles className="w-4 h-4" />
            拆分 / 导入需求
          </button>
        </div>
      </div>

      {feedback && (
        <div
          className={`rounded-lg border px-4 py-3 text-sm flex items-center justify-between gap-2 ${
            feedback.kind === "ok"
              ? "border-emerald-200 bg-emerald-50 text-emerald-800"
              : "border-rose-200 bg-rose-50 text-rose-700"
          }`}
        >
          <span>{feedback.text}</span>
          <button
            type="button"
            onClick={() => setFeedback(null)}
            className="text-xs opacity-60 hover:opacity-100"
          >
            关闭
          </button>
        </div>
      )}

      {/* 拆分 / 导入需求面板 */}
      {splitOpen && (
        <form
          onSubmit={(e) => void handleSplitSubmit(e)}
          className="rounded-xl border border-blue-200 bg-white p-5 space-y-4 shadow-xs"
        >
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <button
                type="button"
                onClick={() => setSplitMode("manual")}
                className={`rounded-lg px-3 py-1.5 text-xs font-medium ${
                  splitMode === "manual"
                    ? "bg-blue-600 text-white"
                    : "bg-slate-100 text-slate-700 hover:bg-slate-200"
                }`}
              >
                粘贴需求正文 / 长文档 Markdown
              </button>
              <button
                type="button"
                onClick={() => setSplitMode("feishu")}
                className={`inline-flex items-center gap-1 rounded-lg px-3 py-1.5 text-xs font-medium ${
                  splitMode === "feishu"
                    ? "bg-blue-600 text-white"
                    : "bg-slate-100 text-slate-700 hover:bg-slate-200"
                }`}
              >
                <Bot className="w-3.5 h-3.5" />
                飞书文档 / Wiki / 思维笔记导入
              </button>
            </div>
            <button
              type="button"
              onClick={() => {
                setSplitOpen(false);
                setRetryingJobId(null);
              }}
              className="text-xs text-slate-500 hover:text-slate-800"
            >
              收起
            </button>
          </div>

          {retryingJobId && splitMode === "feishu" && (
            <div className="rounded-lg border border-amber-200 bg-amber-50 px-3 py-2 flex flex-wrap items-center justify-between gap-2 text-xs text-amber-900">
              <div className="flex items-center gap-1.5">
                <RotateCcw className="w-3.5 h-3.5 text-amber-600 shrink-0" />
                <span>
                  正在编辑失败的导入任务（<span className="font-mono">{retryingJobId}</span>
                  ），修改参数并提交后将在原任务上二次重试。
                </span>
              </div>
              <button
                type="button"
                onClick={() => setRetryingJobId(null)}
                className="text-[11px] font-medium text-amber-700 underline hover:text-amber-950"
              >
                改为新建任务
              </button>
            </div>
          )}

          {splitMode === "manual" ? (
            <>
              <label className="block space-y-1">
                <span className="text-xs font-medium text-slate-700">需求标题</span>
                <input
                  value={reqTitle}
                  onChange={(e) => setReqTitle(e.target.value)}
                  placeholder="例如：商品详情页与加购流程改版（留空自动提取首行）"
                  className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm"
                />
              </label>
              <label className="block space-y-1">
                <span className="text-xs font-medium text-slate-700">
                  需求正文 / PRD Markdown *（超过 6000 字自动触发分段规划 → 遗漏复审 → 并发批量生成全覆盖管线）
                </span>
                <textarea
                  required
                  rows={6}
                  value={reqContent}
                  onChange={(e) => setReqContent(e.target.value)}
                  placeholder={"## 下单模块\n- AC-01: 用户选择规格并加入购物车\n- AC-02: 库存不足时禁止下单并给出提示"}
                  className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm font-mono"
                />
              </label>
            </>
          ) : (
            <div className="space-y-3">
              <div className="grid grid-cols-1 md:grid-cols-3 gap-3">
                <label className="md:col-span-2 block space-y-1">
                  <span className="text-xs font-medium text-slate-700">
                    飞书 Docx / Wiki / 思维笔记 (Mindnote) 链接或 Token *
                  </span>
                  <input
                    required
                    value={feishuDocUrl}
                    onChange={(e) => setFeishuDocUrl(e.target.value)}
                    placeholder="https://xxx.feishu.cn/docx/... 或 /wiki/... 或 /mindnotes/..."
                    className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm font-mono"
                  />
                </label>
                <label className="block space-y-1">
                  <span className="text-xs font-medium text-slate-700">文档修订标记</span>
                  <input
                    value={feishuRevision}
                    onChange={(e) => setFeishuRevision(e.target.value)}
                    placeholder="rev-1"
                    className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm font-mono"
                  />
                </label>
              </div>
              <div className="grid grid-cols-1 md:grid-cols-2 gap-3 items-center">
                <label className="block space-y-1">
                  <span className="text-xs font-medium text-slate-700">使用的飞书应用凭据</span>
                  <select
                    value={selectedBotId}
                    onChange={(e) => setSelectedBotId(e.target.value)}
                    className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm bg-white"
                  >
                    <option value="">自动选用已配置飞书机器人</option>
                    {feishuBots.map((b) => (
                      <option key={b.id} value={b.id}>
                        {b.name} ({b.app_id})
                      </option>
                    ))}
                  </select>
                </label>
                <div className="flex flex-wrap items-center gap-4 pt-4 text-xs text-slate-700">
                  <label className="inline-flex items-center gap-1.5 cursor-pointer">
                    <input
                      type="checkbox"
                      checked={feishuAsyncMode}
                      onChange={(e) => setFeishuAsyncMode(e.target.checked)}
                    />
                    提交后台异步导入任务（推荐，可追踪 4 阶段进度）
                  </label>
                  <label className="inline-flex items-center gap-1.5 cursor-pointer">
                    <input
                      type="checkbox"
                      checked={publishMindmapOnImport}
                      onChange={(e) => setPublishMindmapOnImport(e.target.checked)}
                    />
                    同步发布飞书白板思维导图
                  </label>
                </div>
              </div>
            </div>
          )}

          <div className="space-y-3">
            <div className="space-y-1.5">
              <span className="text-xs font-medium text-slate-700">
                目标测试平台（支持多选，已选 {selectedPlatforms.length} 个 — 多选时将为每个平台生成对应可执行用例）
              </span>
              <div className="flex flex-wrap gap-1.5">
                {Object.entries(platformLabels).map(([k, v]) => {
                  const active = selectedPlatforms.includes(k);
                  return (
                    <button
                      key={k}
                      type="button"
                      onClick={() => togglePlatformInList(k, setSelectedPlatforms)}
                      className={`rounded-lg border px-2.5 py-1.5 text-xs font-medium transition ${
                        active
                          ? "border-blue-500 bg-blue-50 text-blue-700"
                          : "border-slate-200 bg-white text-slate-600 hover:bg-slate-50"
                      }`}
                    >
                      {v}
                    </button>
                  );
                })}
              </div>
            </div>

            <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
              <label className="block space-y-1">
                <span className="text-xs font-medium text-slate-700">默认待测 URL（Web / 桌面可选）</span>
                <input
                  value={defaultTargetUrl}
                  onChange={(e) => setDefaultTargetUrl(e.target.value)}
                  placeholder="https://example.com"
                  className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm font-mono"
                />
              </label>
              <label className="block space-y-1">
                <span className="text-xs font-medium text-slate-700">执行拆分 Agent（ADK-Rust）</span>
                <select
                  value={selectedAgentId}
                  onChange={(e) => setSelectedAgentId(e.target.value)}
                  className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm bg-white"
                >
                  <option value="">默认需求拆分策略</option>
                  {prdAgents.map((a) => (
                    <option key={a.id} value={a.id}>
                      {a.name}
                    </option>
                  ))}
                </select>
              </label>
            </div>
          </div>

          <div className="flex justify-end gap-2 pt-2">
            <button
              type="button"
              onClick={() => {
                setSplitOpen(false);
                setRetryingJobId(null);
              }}
              className="rounded-lg border border-slate-200 px-4 py-2 text-sm text-slate-700"
            >
              取消
            </button>
            <button
              type="submit"
              disabled={busy}
              className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-4 py-2 text-sm font-medium text-white hover:bg-blue-700 disabled:opacity-50"
            >
              {busy ? <Loader2 className="w-4 h-4 animate-spin" /> : <Sparkles className="w-4 h-4" />}
              {busy
                ? "处理中..."
                : splitMode === "feishu" && retryingJobId
                  ? "保存修改并二次重试"
                  : splitMode === "feishu" && feishuAsyncMode
                    ? "提交飞书后台导入任务"
                    : "立即拆分为思维导图与用例"}
            </button>
          </div>
        </form>
      )}

      {/* ==================================================================== */}
      {/* Level-2：单个需求详情钻取视图 */}
      {/* ==================================================================== */}
      {activeReq ? (
        <div className="space-y-4">
          {/* 面包屑与主动作栏 */}
          <div className="rounded-xl border border-slate-200 bg-white p-5 space-y-4">
            <div className="flex flex-wrap items-start justify-between gap-3">
              <div className="space-y-1.5">
                <button
                  type="button"
                  onClick={() => setActiveReqId(null)}
                  className="inline-flex items-center gap-1 text-xs text-blue-600 hover:underline font-medium"
                >
                  <ArrowLeft className="w-3.5 h-3.5" />
                  返回需求列表
                </button>
                <div className="flex flex-wrap items-center gap-2">
                  <h3 className="text-lg font-semibold text-slate-900">{activeReq.title}</h3>
                  <span
                    className={`rounded border px-2 py-0.5 text-[11px] font-medium ${badgeClass(
                      activeReq.status === "approved" ? "emerald" : "blue",
                    )}`}
                  >
                    {activeReq.status === "approved" ? "已确认基线" : "草稿待审"}
                  </span>
                  <span className={`rounded border px-1.5 py-0.5 text-[11px] font-mono ${badgeClass("neutral")}`}>
                    {activeReq.source_revision}
                  </span>
                  {activeReq.split_agent_name && (
                    <span className={`inline-flex items-center gap-1 rounded border px-1.5 py-0.5 text-[11px] ${badgeClass("blue")}`}>
                      <Bot className="w-3 h-3" />
                      {activeReq.split_agent_name}
                    </span>
                  )}
                </div>
                <div className="flex flex-wrap items-center gap-2 text-xs text-slate-500">
                  <span>来源：{sourceTypeLabel(activeReq.source_type)}</span>
                  <span>·</span>
                  <span>
                    活跃用例 {activeReq.cases.filter((c) => !c.archived).length} 条
                    {activeReq.cases.some((c) => c.archived)
                      ? `（已归档 ${activeReq.cases.filter((c) => c.archived).length} 条）`
                      : ""}
                  </span>
                  <span>·</span>
                  <span>更新于 {formatDateTime(activeReq.updated_at)}</span>
                </div>
              </div>

              <div className="flex flex-wrap items-center gap-2">
                {activeReq.source_uri?.startsWith("http") && (
                  <button
                    type="button"
                    onClick={() => void adapter.system.openExternalUrl(activeReq.source_uri!)}
                    className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
                  >
                    <ExternalLink className="w-3.5 h-3.5" />
                    飞书原文
                  </button>
                )}
                {activeReq.mindmap_feishu_url ? (
                  <button
                    type="button"
                    onClick={() => void adapter.system.openExternalUrl(activeReq.mindmap_feishu_url!)}
                    className="inline-flex items-center gap-1 rounded-lg border border-emerald-200 bg-emerald-50 px-2.5 py-1.5 text-xs font-medium text-emerald-700 hover:bg-emerald-100"
                  >
                    <ExternalLink className="w-3.5 h-3.5" />
                    打开飞书思维导图
                  </button>
                ) : (
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => void handlePublishFeishuMindmap()}
                    className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50 disabled:opacity-50"
                  >
                    <Share2 className="w-3.5 h-3.5" />
                    发布飞书白板导图
                  </button>
                )}
                <button
                  type="button"
                  onClick={() => setBaselineOpen((v) => !v)}
                  className="inline-flex items-center gap-1 rounded-lg border border-indigo-200 bg-indigo-50 px-2.5 py-1.5 text-xs font-medium text-indigo-700 hover:bg-indigo-100"
                >
                  <ShieldCheck className="w-3.5 h-3.5" />
                  确认基线 / 同步飞书表格
                </button>
                <button
                  type="button"
                  onClick={() => setCaseEditOpen(true)}
                  className="inline-flex items-center gap-1 rounded-lg border border-blue-200 bg-blue-50 px-2.5 py-1.5 text-xs font-medium text-blue-700 hover:bg-blue-100"
                >
                  <MessageSquare className="w-3.5 h-3.5" />
                  对话修改用例
                  {selectedCaseIds.length > 0 ? ` (${selectedCaseIds.length})` : ""}
                </button>
                <button
                  type="button"
                  disabled={activeReq.cases.filter((c) => !c.archived).length === 0}
                  onClick={() => {
                    const activeCases = activeReq.cases.filter((c) => !c.archived);
                    const picked =
                      selectedCaseIds.length > 0
                        ? activeCases.filter((c) => selectedCaseIds.includes(c.id))
                        : activeCases;
                    setBatchModal({
                      requirementId: activeReq.id,
                      cases: picked.length > 0 ? picked : activeCases,
                    });
                  }}
                  className="inline-flex items-center gap-1 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-40"
                >
                  <Layers className="w-3.5 h-3.5" />
                  多平台批量执行
                </button>
                <button
                  type="button"
                  disabled={
                    activeReq.cases.filter((c) => !c.archived).length === 0 ||
                    runningTarget !== null
                  }
                  onClick={() =>
                    void triggerWebRun(`req:${activeReq.id}`, {
                      requirementId: activeReq.id,
                      title: `需求回归：${activeReq.title}`,
                    })
                  }
                  className="inline-flex items-center gap-1 rounded-lg bg-emerald-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-emerald-700 disabled:opacity-40"
                >
                  {runningTarget === `req:${activeReq.id}` ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin" />
                  ) : (
                    <Play className="w-3.5 h-3.5" />
                  )}
                  快捷 Web 回归
                </button>
              </div>
            </div>

            {/* 用 Agent 重新拆分控制条 */}
            <div className="rounded-lg border border-slate-200 bg-slate-50/80 px-3.5 py-2.5 flex flex-wrap items-center gap-3 text-xs">
              <div className="flex items-center gap-1.5 font-medium text-slate-700">
                <RotateCcw className="w-3.5 h-3.5 text-blue-600" />
                重新拆分导图与用例：
              </div>
              <select
                value={resplitAgentId}
                onChange={(e) => setResplitAgentId(e.target.value)}
                className="rounded-md border border-slate-200 bg-white px-2.5 py-1 text-xs"
              >
                <option value="">默认需求拆分 Agent</option>
                {prdAgents.map((a) => (
                  <option key={a.id} value={a.id}>
                    {a.name}
                  </option>
                ))}
              </select>
              <div className="flex flex-wrap items-center gap-1">
                {Object.entries(platformLabels).map(([k, v]) => {
                  const active = resplitPlatforms.includes(k);
                  return (
                    <button
                      key={k}
                      type="button"
                      onClick={() => togglePlatformInList(k, setResplitPlatforms)}
                      className={`rounded border px-2 py-0.5 text-[11px] transition ${
                        active
                          ? "border-blue-500 bg-blue-50 text-blue-700 font-medium"
                          : "border-slate-200 bg-white text-slate-500 hover:bg-slate-100"
                      }`}
                    >
                      {v}
                    </button>
                  );
                })}
              </div>
              <label className="inline-flex items-center gap-1 text-slate-600 cursor-pointer">
                <input
                  type="checkbox"
                  checked={resplitPublishMindmap}
                  onChange={(e) => setResplitPublishMindmap(e.target.checked)}
                />
                发布飞书白板
              </label>
              <button
                type="button"
                disabled={resplitting || isActiveReqResplitting}
                onClick={() => void handleResplit()}
                className="ml-auto inline-flex items-center gap-1 rounded-lg bg-slate-900 px-3 py-1.5 text-xs font-medium text-white hover:bg-slate-800 disabled:opacity-50"
              >
                {resplitting || isActiveReqResplitting ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin" />
                ) : (
                  <Sparkles className="w-3.5 h-3.5" />
                )}
                {resplitting
                  ? "提交任务中..."
                  : isActiveReqResplitting && activeReqJob
                    ? `后台拆分中 ${activeReqJob.progress_percent}%`
                    : "执行重新拆分"}
              </button>
            </div>

            {/* 后台重新拆分实时进度面板 */}
            {activeReqJob && (
              <div
                className={`rounded-xl border p-4 space-y-3 transition ${
                  activeReqJob.state === "failed"
                    ? "border-rose-200 bg-rose-50/70"
                    : activeReqJob.state === "succeeded"
                      ? "border-emerald-200 bg-emerald-50/70"
                      : "border-blue-200 bg-blue-50/60"
                }`}
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-2 text-xs">
                    {isImportActive(activeReqJob) ? (
                      <Loader2 className="w-4 h-4 text-blue-600 animate-spin shrink-0" />
                    ) : activeReqJob.state === "succeeded" ? (
                      <CheckCircle2 className="w-4 h-4 text-emerald-600 shrink-0" />
                    ) : (
                      <XCircle className="w-4 h-4 text-rose-600 shrink-0" />
                    )}
                    <span className="font-semibold text-slate-900">
                      {isImportActive(activeReqJob)
                        ? `正在后台重新拆分（目标版本 ${activeReqJob.revision}）`
                        : activeReqJob.state === "succeeded"
                          ? `后台重新拆分已完成（${activeReqJob.revision}）`
                          : `后台重新拆分失败（${activeReqJob.revision}）`}
                    </span>
                    <span
                      className={`rounded border px-1.5 py-0.5 text-[11px] font-medium ${badgeClass(
                        activeReqJob.state === "failed"
                          ? "rose"
                          : activeReqJob.state === "succeeded"
                            ? "emerald"
                            : "blue",
                      )}`}
                    >
                      {importStageLabels[activeReqJob.stage] ?? activeReqJob.stage}
                    </span>
                    {activeReqJob.progress_total > 0 && (
                      <span className="rounded bg-white/80 border border-slate-200 px-1.5 py-0.5 text-[11px] font-mono text-slate-700">
                        {activeReqJob.progress_current} / {activeReqJob.progress_total}
                      </span>
                    )}
                  </div>

                  <div className="flex items-center gap-2.5 text-xs">
                    {isImportActive(activeReqJob) && (
                      <span className="inline-flex items-center gap-1 text-slate-500 font-mono text-[11px]">
                        <Clock className="w-3 h-3" />
                        已耗时 {formatElapsedSec(activeReqJob.created_at, clockMs)}
                      </span>
                    )}
                    <span
                      className={`font-mono font-bold ${
                        activeReqJob.state === "failed"
                          ? "text-rose-700"
                          : activeReqJob.state === "succeeded"
                            ? "text-emerald-700"
                            : "text-blue-700"
                      }`}
                    >
                      {activeReqJob.progress_percent}%
                    </span>
                    {!isImportActive(activeReqJob) && (
                      <button
                        type="button"
                        onClick={() =>
                          setDismissedJobIds((prev) =>
                            prev.includes(activeReqJob.id) ? prev : [...prev, activeReqJob.id],
                          )
                        }
                        className="text-[11px] text-slate-500 hover:text-slate-800"
                      >
                        收起
                      </button>
                    )}
                  </div>
                </div>

                {/* 进度条 */}
                <div className="w-full h-2 rounded-full bg-white/80 border border-slate-200/70 overflow-hidden">
                  <div
                    className={`h-full rounded-full transition-all duration-300 ${
                      activeReqJob.state === "failed"
                        ? "bg-rose-500"
                        : activeReqJob.state === "succeeded"
                          ? "bg-emerald-500"
                          : "bg-blue-600"
                    }`}
                    style={{
                      width: `${Math.max(
                        activeReqJob.progress_percent,
                        isImportActive(activeReqJob) ? 4 : 0,
                      )}%`,
                    }}
                  />
                </div>

                {/* 实时细粒度进展说明 */}
                <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                  <span
                    className={
                      activeReqJob.state === "failed"
                        ? "text-rose-700"
                        : activeReqJob.state === "succeeded"
                          ? "text-emerald-800"
                          : "text-slate-700"
                    }
                  >
                    {activeReqJob.progress_message ||
                      importStageLabels[activeReqJob.stage] ||
                      "任务执行中..."}
                  </span>
                  {activeReqJob.state === "failed" && (
                    <button
                      type="button"
                      disabled={resplitting}
                      onClick={() => void handleResplit()}
                      className="inline-flex items-center gap-1 rounded-md border border-rose-300 bg-white px-2.5 py-1 text-[11px] font-medium text-rose-700 hover:bg-rose-50"
                    >
                      <RotateCcw className="w-3 h-3" />
                      重新发起拆分
                    </button>
                  )}
                </div>

                {/* 5 阶段流水线指示器 */}
                <div className="grid grid-cols-5 gap-1.5 pt-0.5">
                  {splitPipelineSteps.map((step, idx) => {
                    const currentIdx = splitStageStepIndex(activeReqJob.stage);
                    const stepNum = idx + 1;
                    const done =
                      activeReqJob.state === "succeeded" || currentIdx > stepNum;
                    const active =
                      isImportActive(activeReqJob) &&
                      (currentIdx === stepNum || (currentIdx === 0 && stepNum === 1));
                    return (
                      <div
                        key={step.key}
                        className={`rounded-md px-2 py-1 text-[11px] text-center border transition ${
                          done
                            ? "border-emerald-200 bg-emerald-100/70 text-emerald-800 font-medium"
                            : active
                              ? "border-blue-300 bg-white text-blue-700 font-semibold shadow-2xs"
                              : "border-slate-200/70 bg-white/50 text-slate-400"
                        }`}
                      >
                        {step.label}
                      </div>
                    );
                  })}
                </div>

                {activeReqJob.error_message &&
                  activeReqJob.error_message !== activeReqJob.progress_message && (
                    <div className="rounded-lg border border-rose-200 bg-white/80 px-3 py-2 text-xs text-rose-700 break-all">
                      错误详情：{activeReqJob.error_message}
                    </div>
                  )}
              </div>
            )}

            {/* 内嵌基线确认 & 飞书多维表格同步表单 */}
            {baselineOpen && (
              <form
                onSubmit={(e) => void handleApproveBaseline(e)}
                className="rounded-xl border border-indigo-200 bg-indigo-50/40 p-4 space-y-3"
              >
                <div className="flex items-center justify-between">
                  <div className="text-xs font-semibold text-indigo-950">
                    确认需求基线并同步未归档用例至飞书多维表格（多维表格 Token 留空时仅冻结本地基线）
                  </div>
                  <button
                    type="button"
                    onClick={() => setBaselineOpen(false)}
                    className="text-xs text-slate-500 hover:text-slate-800"
                  >
                    收起
                  </button>
                </div>
                <div className="grid grid-cols-1 md:grid-cols-4 gap-3">
                  <label className="block space-y-1">
                    <span className="text-[11px] font-medium text-slate-700">基线编号 *</span>
                    <input
                      required
                      value={baselineNo}
                      onChange={(e) => setBaselineNo(e.target.value)}
                      placeholder="BL-20260401"
                      className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs font-mono"
                    />
                  </label>
                  <label className="block space-y-1">
                    <span className="text-[11px] font-medium text-slate-700">
                      飞书多维表格 App Token（可选）
                    </span>
                    <input
                      value={baseAppToken}
                      onChange={(e) => setBaseAppToken(e.target.value)}
                      placeholder="bascnXXXXXXXX"
                      className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs font-mono"
                    />
                  </label>
                  <label className="block space-y-1">
                    <span className="text-[11px] font-medium text-slate-700">
                      数据表 Table ID（可选）
                    </span>
                    <input
                      value={baseTableId}
                      onChange={(e) => setBaseTableId(e.target.value)}
                      placeholder="tblXXXXXXXX"
                      className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs font-mono"
                    />
                  </label>
                  <label className="block space-y-1">
                    <span className="text-[11px] font-medium text-slate-700">飞书凭据</span>
                    <select
                      value={baselineBotId}
                      onChange={(e) => setBaselineBotId(e.target.value)}
                      className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs"
                    >
                      <option value="">自动选用已配置机器人</option>
                      {feishuBots.map((b) => (
                        <option key={b.id} value={b.id}>
                          {b.name}
                        </option>
                      ))}
                    </select>
                  </label>
                </div>
                <div className="flex items-center justify-between text-xs">
                  <span className="text-slate-600">
                    同步范围：
                    {selectedCaseIds.length > 0
                      ? `已勾选的 ${selectedCaseIds.length} 条未归档用例`
                      : `当前需求全部未归档用例（${activeReq.cases.filter((c) => !c.archived).length} 条）`}
                  </span>
                  <button
                    type="submit"
                    disabled={approvingBaseline}
                    className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white hover:bg-indigo-700 disabled:opacity-50"
                  >
                    {approvingBaseline && <Loader2 className="w-3.5 h-3.5 animate-spin" />}
                    确认基线并执行同步
                  </button>
                </div>
              </form>
            )}
          </div>

          {/* 5 个详情子页签（需求导图 -> 用例列表 -> 造测试数据与账本 -> 原文 -> 基线） */}
          <div className="rounded-xl border border-slate-200 bg-white overflow-hidden">
            <div className="px-5 pt-2 border-b border-slate-200 flex flex-wrap items-center gap-2">
              {(
                [
                  ["mindmap", "思维导图与覆盖溯源", GitBranch],
                  ["cases", `测试用例列表 (${activeReq.cases.length})`, ListChecks],
                  ["data_prep", "造测试数据与飞书账本", Database],
                  ["source", "需求原文预览", FileText],
                  ["sync", `基线与同步账本 (${activeBaselines.length}/${activeSyncOps.length})`, ShieldCheck],
                ] as const
              ).map(([key, label, Icon]) => {
                const active = detailTab === key;
                return (
                  <button
                    key={key}
                    type="button"
                    onClick={() => setDetailTab(key)}
                    className={`inline-flex items-center gap-1.5 px-3 py-2.5 text-xs font-medium border-b-2 transition ${
                      active
                        ? "border-blue-600 text-blue-700"
                        : "border-transparent text-slate-500 hover:text-slate-800"
                    }`}
                  >
                    <Icon className="w-3.5 h-3.5" />
                    {label}
                  </button>
                );
              })}
            </div>

            <div className="p-5">
              {/* Sub-tab 1: 思维导图视图 + 原文覆盖溯源 */}
              {detailTab === "mindmap" && activeMindmap && (
                <div className="space-y-4">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex items-center gap-2 text-xs text-slate-500">
                      <span>共 {activeMindmap.modules.length} 个功能模块</span>
                      {activeMindmap.source_coverage && (
                        <>
                          <span>·</span>
                          <span className="text-emerald-700 font-medium">
                            原文覆盖溯源：{activeMindmap.source_coverage.section_count} 段 /{" "}
                            {activeMindmap.source_coverage.points.length} 个验收覆盖点
                          </span>
                        </>
                      )}
                    </div>
                    <div className="flex flex-wrap items-center gap-2">
                      <button
                        type="button"
                        onClick={() => setCollapsedModules({})}
                        className="rounded-lg border border-slate-200 px-2.5 py-1 text-xs text-slate-600 hover:bg-slate-50"
                      >
                        全部展开
                      </button>
                      <button
                        type="button"
                        onClick={() => {
                          const next: Record<string, boolean> = {};
                          activeMindmap.modules.forEach((m, i) => {
                            next[`${i}:${m.title}`] = true;
                          });
                          setCollapsedModules(next);
                        }}
                        className="rounded-lg border border-slate-200 px-2.5 py-1 text-xs text-slate-600 hover:bg-slate-50"
                      >
                        全部收起
                      </button>
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => void handleExportMindmap(activeReq.title, activeMindmap, "mm")}
                        className="inline-flex items-center gap-1 rounded-lg border border-slate-200 px-2.5 py-1 text-xs text-slate-700 hover:bg-slate-50 disabled:opacity-50"
                      >
                        <Download className="w-3.5 h-3.5" />
                        导出 .mm
                      </button>
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() =>
                          void handleExportMindmap(activeReq.title, activeMindmap, "puml")
                        }
                        className="inline-flex items-center gap-1 rounded-lg border border-slate-200 px-2.5 py-1 text-xs text-slate-700 hover:bg-slate-50 disabled:opacity-50"
                      >
                        <FileCode2 className="w-3.5 h-3.5" />
                        导出 PlantUML (.puml)
                      </button>
                    </div>
                  </div>

                  {/* 阶段一 MCP & SKILL 调用审计面板 */}
                  {activeReq.split_mcp_audits && activeReq.split_mcp_audits.length > 0 && (
                    <div className="rounded-xl border border-indigo-200 bg-indigo-50/40 overflow-hidden">
                      <button
                        type="button"
                        onClick={() => setSplitAuditOpen((v) => !v)}
                        className="w-full px-4 py-2.5 flex items-center justify-between text-xs font-semibold text-indigo-950"
                      >
                        <div className="flex items-center gap-2">
                          {splitAuditOpen ? (
                            <ChevronDown className="w-4 h-4" />
                          ) : (
                            <ChevronRight className="w-4 h-4" />
                          )}
                          <Wrench className="w-3.5 h-3.5 text-indigo-600" />
                          <span>
                            阶段一需求拆解 MCP & SKILL 审计轨迹（共 {activeReq.split_mcp_audits.length} 条记录）
                          </span>
                        </div>
                        <span className="text-[11px] font-normal text-indigo-700">
                          {splitAuditOpen ? "收起明细" : "展开查看本次拆解真实调用的 MCP 工具与加载的 SKILL"}
                        </span>
                      </button>
                      {splitAuditOpen && (
                        <div className="border-t border-indigo-100 divide-y divide-indigo-100 max-h-60 overflow-y-auto bg-white/90">
                          {activeReq.split_mcp_audits.map((aud, idx) => (
                            <div
                              key={`${aud.tool_name}-${idx}`}
                              className="px-4 py-2 text-xs flex items-start gap-2"
                            >
                              {aud.ok ? (
                                <CheckCircle2 className="w-3.5 h-3.5 text-emerald-600 shrink-0 mt-0.5" />
                              ) : (
                                <XCircle className="w-3.5 h-3.5 text-rose-600 shrink-0 mt-0.5" />
                              )}
                              <div className="min-w-0 flex-1 space-y-0.5">
                                <div className="flex flex-wrap items-center gap-1.5">
                                  <span className="font-mono font-semibold text-slate-800">
                                    {aud.tool_name}
                                  </span>
                                  {aud.server_name && (
                                    <span className="rounded border border-indigo-200 bg-indigo-50 px-1.5 py-0.2 text-[10px] text-indigo-700">
                                      MCP: {aud.server_name}
                                    </span>
                                  )}
                                  {aud.duration_ms > 0 && (
                                    <span className="text-[11px] text-slate-400">
                                      {aud.duration_ms}ms
                                    </span>
                                  )}
                                </div>
                                <div className="text-slate-600 break-all">{aud.summary}</div>
                              </div>
                            </div>
                          ))}
                        </div>
                      )}
                    </div>
                  )}

                  {/* 交互式折叠树 */}
                  <div className="rounded-xl border border-slate-200 bg-slate-50/70 p-4 space-y-3">
                    <div className="inline-flex items-center gap-2 rounded-lg bg-blue-600 px-3 py-1.5 text-sm font-semibold text-white">
                      <GitBranch className="w-4 h-4" />
                      {activeMindmap.root}
                    </div>
                    <div className="pl-4 border-l-2 border-blue-200 space-y-2.5">
                      {activeMindmap.modules.map((mod, mi) => {
                        const modKey = `${mi}:${mod.title}`;
                        const collapsed = Boolean(collapsedModules[modKey]);
                        const leafCount = mod.scenarios.reduce((acc, s) => acc + s.cases.length, 0);
                        return (
                          <div
                            key={modKey}
                            className="rounded-lg border border-slate-200 bg-white overflow-hidden"
                          >
                            <button
                              type="button"
                              onClick={() =>
                                setCollapsedModules((prev) => ({
                                  ...prev,
                                  [modKey]: !prev[modKey],
                                }))
                              }
                              className="w-full px-3.5 py-2.5 flex items-center justify-between text-left hover:bg-slate-50"
                            >
                              <div className="flex items-center gap-2 font-semibold text-sm text-slate-900">
                                {collapsed ? (
                                  <ChevronRight className="w-4 h-4 text-slate-400" />
                                ) : (
                                  <ChevronDown className="w-4 h-4 text-slate-400" />
                                )}
                                <span>{mod.title}</span>
                              </div>
                              <span className="text-[11px] text-slate-500">
                                {mod.scenarios.length} 场景 · {leafCount} 用例
                              </span>
                            </button>
                            {!collapsed && (
                              <div className="px-4 pb-3 pt-1 space-y-2.5 border-t border-slate-100">
                                {mod.scenarios.map((sc, si) => (
                                  <div key={si} className="space-y-1">
                                    <div className="text-xs font-medium text-slate-700">
                                      🔹 {sc.title}
                                    </div>
                                    <ul className="pl-4 space-y-1">
                                      {sc.cases.map((leaf, ci) => {
                                        const matched = activeReq.cases.find(
                                          (tc) =>
                                            (leaf.test_case_id && tc.id === leaf.test_case_id) ||
                                            (tc.acceptance_id === leaf.acceptance_id &&
                                              tc.title === leaf.title),
                                        );
                                        return (
                                          <li key={ci}>
                                            <button
                                              type="button"
                                              onClick={() => {
                                                if (matched) setPreviewCase(matched);
                                              }}
                                              className="w-full text-xs text-slate-700 flex flex-wrap items-center gap-1.5 rounded-lg px-2 py-1.5 hover:bg-blue-50/60 transition text-left"
                                            >
                                              <CheckCircle2 className="w-3.5 h-3.5 text-emerald-600 shrink-0" />
                                              <span className="font-mono text-blue-700">
                                                [{leaf.acceptance_id}]
                                              </span>
                                              <span className="font-medium text-slate-800">
                                                {leaf.title}
                                              </span>
                                              <span className="rounded bg-slate-100 px-1.5 py-0.5 text-[10px] text-slate-600">
                                                {platformLabels[leaf.platform] ?? leaf.platform}
                                              </span>
                                              <span className="rounded bg-slate-100 px-1.5 py-0.5 text-[10px] text-slate-600">
                                                {leaf.priority}
                                              </span>
                                              {matched?.archived && (
                                                <span className="rounded bg-amber-100 px-1.5 py-0.5 text-[10px] text-amber-800">
                                                  已归档
                                                </span>
                                              )}
                                              {(leaf.base_record_id || matched?.base_record_id) && (
                                                <span className="rounded bg-emerald-50 border border-emerald-200 px-1.5 py-0.5 text-[10px] text-emerald-700">
                                                  已绑定飞书表格
                                                </span>
                                              )}
                                            </button>
                                          </li>
                                        );
                                      })}
                                    </ul>
                                  </div>
                                ))}
                              </div>
                            )}
                          </div>
                        );
                      })}
                    </div>
                  </div>

                  {/* 原文覆盖溯源面板 */}
                  {activeMindmap.source_coverage &&
                    activeMindmap.source_coverage.points.length > 0 && (
                      <div className="rounded-xl border border-emerald-200 bg-emerald-50/40 overflow-hidden">
                        <button
                          type="button"
                          onClick={() => setCoverageOpen((v) => !v)}
                          className="w-full px-4 py-2.5 flex items-center justify-between text-xs font-semibold text-emerald-950"
                        >
                          <div className="flex items-center gap-2">
                            {coverageOpen ? (
                              <ChevronDown className="w-4 h-4" />
                            ) : (
                              <ChevronRight className="w-4 h-4" />
                            )}
                            <span>
                              原文覆盖溯源清单（共 {activeMindmap.source_coverage.section_count} 段，
                              {activeMindmap.source_coverage.points.length} 个原文覆盖点）
                            </span>
                          </div>
                          <span className="text-[11px] font-normal text-emerald-700">
                            点击「需求原文预览」可按行高亮定位
                          </span>
                        </button>
                        {coverageOpen && (
                          <div className="border-t border-emerald-100 divide-y divide-emerald-100 max-h-60 overflow-y-auto bg-white/80">
                            {activeMindmap.source_coverage.points.map((pt, idx) => (
                              <div
                                key={`${pt.acceptance_id}-${idx}`}
                                className="px-4 py-2 text-xs flex flex-wrap items-baseline gap-2"
                              >
                                <span className={`rounded border px-1.5 py-0.5 text-[10px] font-mono ${badgeClass("blue")}`}>
                                  {pt.acceptance_id}
                                </span>
                                <span className="text-[11px] font-mono text-slate-500">
                                  分段 S{pt.source_section}
                                  {pt.source_line ? ` · 第 ${pt.source_line} 行` : ""}
                                </span>
                                <span className="text-slate-700 flex-1 min-w-[200px]">
                                  “{pt.source_excerpt}”
                                </span>
                              </div>
                            ))}
                          </div>
                        )}
                      </div>
                    )}
                </div>
              )}

              {/* Sub-tab 2: 测试用例列表 */}
              {detailTab === "cases" && (
                <div className="space-y-3">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex flex-wrap items-center gap-2">
                      <div className="relative">
                        <Search className="w-3.5 h-3.5 text-slate-400 absolute left-2.5 top-2" />
                        <input
                          value={caseSearch}
                          onChange={(e) => {
                            setCaseSearch(e.target.value);
                            setCasePage(1);
                          }}
                          placeholder="搜索标题 / AC / 模块 / 断言..."
                          className="rounded-lg border border-slate-200 bg-slate-50 pl-8 pr-3 py-1.5 text-xs outline-none focus:bg-white focus:border-blue-400 w-56"
                        />
                      </div>
                      <div className="flex flex-wrap items-center gap-1">
                        {[
                          "all",
                          ...Array.from(new Set(activeReq.cases.map((c) => c.platform))),
                        ].map((plat) => (
                          <button
                            key={plat}
                            type="button"
                            onClick={() => {
                              setCasePlatformFilter(plat);
                              setCasePage(1);
                            }}
                            className={`rounded-lg px-2.5 py-1 text-[11px] font-medium ${
                              casePlatformFilter === plat
                                ? "bg-blue-600 text-white"
                                : "bg-slate-100 text-slate-600 hover:bg-slate-200"
                            }`}
                          >
                            {plat === "all" ? "全部平台" : (platformLabels[plat] ?? plat)}
                          </button>
                        ))}
                      </div>
                      <label className="inline-flex items-center gap-1 text-xs text-slate-600 cursor-pointer">
                        <input
                          type="checkbox"
                          checked={showArchivedCases}
                          onChange={(e) => {
                            setShowArchivedCases(e.target.checked);
                            setCasePage(1);
                          }}
                        />
                        显示已归档
                      </label>
                    </div>

                    <div className="flex items-center gap-2">
                      <button
                        type="button"
                        onClick={() => {
                          const activeVisible = filteredActiveCases
                            .filter((c) => !c.archived)
                            .map((c) => c.id);
                          const allChecked =
                            activeVisible.length > 0 &&
                            activeVisible.every((id) => selectedCaseIds.includes(id));
                          setSelectedCaseIds(allChecked ? [] : activeVisible);
                        }}
                        className="text-xs text-blue-600 hover:underline"
                      >
                        {selectedCaseIds.length > 0 ? "清空勾选" : "全选活跃用例"}
                      </button>
                      <button
                        type="button"
                        onClick={() =>
                          setEditorState({
                            open: true,
                            editingCase: null,
                            defaultRequirementId: activeReq.id,
                            defaultAcceptanceId: `AC-${String(activeReq.cases.length + 1).padStart(
                              2,
                              "0",
                            )}`,
                          })
                        }
                        className="inline-flex items-center gap-1 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700"
                      >
                        <Plus className="w-3.5 h-3.5" />
                        新增用例
                      </button>
                    </div>
                  </div>

                  {pagedActiveCases.length === 0 ? (
                    <div className="py-10 text-center text-xs text-slate-400">
                      当前筛选条件下没有匹配的测试用例。
                    </div>
                  ) : (
                    <div className="space-y-2.5">
                      {pagedActiveCases.map((tc) => {
                        const checked = selectedCaseIds.includes(tc.id);
                        const stBadge = caseStatusBadge(tc);
                        return (
                          <div
                            key={tc.id}
                            className={`rounded-xl border p-4 space-y-2 transition ${
                              tc.archived
                                ? "border-amber-200 bg-amber-50/30 opacity-80"
                                : checked
                                  ? "border-blue-400 bg-blue-50/30"
                                  : "border-slate-200 hover:border-blue-200"
                            }`}
                          >
                            <div className="flex flex-wrap items-start justify-between gap-2">
                              <div className="flex items-center gap-2 flex-wrap">
                                <input
                                  type="checkbox"
                                  disabled={tc.archived}
                                  checked={checked && !tc.archived}
                                  onChange={() =>
                                    setSelectedCaseIds((prev) =>
                                      prev.includes(tc.id)
                                        ? prev.filter((x) => x !== tc.id)
                                        : [...prev, tc.id],
                                    )
                                  }
                                  aria-label={`勾选测试用例 ${tc.title}`}
                                />
                                <span
                                  className={`rounded border px-1.5 py-0.5 text-[11px] font-mono ${badgeClass("blue")}`}
                                >
                                  {tc.acceptance_id || "AC"}
                                </span>
                                <span
                                  className={`rounded border px-1.5 py-0.5 text-[11px] ${badgeClass(
                                    tc.priority === "P0" ? "rose" : "neutral",
                                  )}`}
                                >
                                  {tc.priority}
                                </span>
                                <span
                                  className={`rounded border px-1.5 py-0.5 text-[10px] font-mono ${badgeClass("neutral")}`}
                                >
                                  rev {tc.revision}
                                </span>
                                <span
                                  className={`rounded border px-1.5 py-0.5 text-[10px] ${badgeClass(stBadge.tone)}`}
                                >
                                  {stBadge.label}
                                </span>
                                <button
                                  type="button"
                                  onClick={() => setPreviewCase(tc)}
                                  className="text-sm font-semibold text-slate-900 hover:text-blue-700 text-left"
                                >
                                  {tc.title}
                                </button>
                              </div>

                              <div className="flex items-center gap-1">
                                {!tc.archived && (
                                  <button
                                    type="button"
                                    disabled={runningTarget !== null}
                                    onClick={() => runSingleCase(tc)}
                                    className="inline-flex items-center gap-1 rounded-lg bg-emerald-50 border border-emerald-200 px-2.5 py-1 text-xs font-medium text-emerald-700 hover:bg-emerald-100 disabled:opacity-40"
                                  >
                                    {runningTarget === `tc:${tc.id}` ? (
                                      <Loader2 className="w-3 h-3 animate-spin" />
                                    ) : (
                                      <Play className="w-3 h-3" />
                                    )}
                                    执行
                                  </button>
                                )}
                                <button
                                  type="button"
                                  onClick={() => setPreviewCase(tc)}
                                  title="详情与预检"
                                  className="rounded-lg p-1.5 text-slate-500 hover:bg-slate-100"
                                >
                                  <Eye className="w-3.5 h-3.5" />
                                </button>
                                <button
                                  type="button"
                                  onClick={() => setRevisionCase(tc)}
                                  title="修订历史"
                                  className="rounded-lg p-1.5 text-slate-500 hover:bg-slate-100"
                                >
                                  <History className="w-3.5 h-3.5" />
                                </button>
                                <button
                                  type="button"
                                  onClick={() =>
                                    setEditorState({
                                      open: true,
                                      editingCase: tc,
                                      defaultRequirementId: tc.requirement_id,
                                      defaultAcceptanceId: tc.acceptance_id,
                                    })
                                  }
                                  title="编辑用例（含预检）"
                                  className="rounded-lg p-1.5 text-slate-500 hover:bg-slate-100"
                                >
                                  <Pencil className="w-3.5 h-3.5" />
                                </button>
                                <button
                                  type="button"
                                  onClick={() =>
                                    setConfirmTarget({
                                      kind: "archive",
                                      item: tc,
                                      archived: !tc.archived,
                                    })
                                  }
                                  title={tc.archived ? "取消归档" : "归档用例"}
                                  className="rounded-lg p-1.5 text-slate-500 hover:bg-amber-50 hover:text-amber-700"
                                >
                                  {tc.archived ? (
                                    <ArchiveRestore className="w-3.5 h-3.5" />
                                  ) : (
                                    <Archive className="w-3.5 h-3.5" />
                                  )}
                                </button>
                                <button
                                  type="button"
                                  onClick={() => setConfirmTarget({ kind: "case", item: tc })}
                                  title="永久删除用例"
                                  className="rounded-lg p-1.5 text-slate-500 hover:bg-rose-50 hover:text-rose-600"
                                >
                                  <Trash2 className="w-3.5 h-3.5" />
                                </button>
                              </div>
                            </div>

                            <div className="flex flex-wrap items-center gap-3 text-xs text-slate-500">
                              <span>平台：{platformLabels[tc.platform] ?? tc.platform}</span>
                              {tc.module_path && <span>模块：{tc.module_path}</span>}
                              <span className="font-mono">断言：{tc.assertion_spec}</span>
                              {tc.target_url && (
                                <span className="font-mono text-blue-600 truncate max-w-xs">
                                  {tc.target_url}
                                </span>
                              )}
                              {tc.feishu_record_url && (
                                <button
                                  type="button"
                                  onClick={() =>
                                    void adapter.system.openExternalUrl(tc.feishu_record_url!)
                                  }
                                  className="inline-flex items-center gap-0.5 text-blue-600 hover:underline"
                                >
                                  <ExternalLink className="w-3 h-3" />
                                  飞书记录
                                </button>
                              )}
                            </div>

                            {tc.steps.length > 0 && (
                              <ol className="list-decimal list-inside text-xs text-slate-600 space-y-0.5 bg-slate-50 rounded-lg p-2.5">
                                {tc.steps.map((st, idx) => (
                                  <li key={idx}>
                                    {st.action}
                                    {st.expected ? (
                                      <span className="text-emerald-700">
                                        {" "}
                                        → 预期：{st.expected}
                                      </span>
                                    ) : null}
                                  </li>
                                ))}
                              </ol>
                            )}
                          </div>
                        );
                      })}
                    </div>
                  )}

                  {/* 分页器 */}
                  {caseTotalPages > 1 && (
                    <div className="flex items-center justify-between pt-2 text-xs text-slate-500">
                      <span>
                        共 {filteredActiveCases.length} 条，第 {Math.min(casePage, caseTotalPages)} /{" "}
                        {caseTotalPages} 页
                      </span>
                      <div className="flex items-center gap-1.5">
                        <button
                          type="button"
                          disabled={casePage <= 1}
                          onClick={() => setCasePage((p) => Math.max(1, p - 1))}
                          className="rounded-lg border border-slate-200 p-1.5 hover:bg-slate-50 disabled:opacity-40"
                        >
                          <ChevronLeft className="w-3.5 h-3.5" />
                        </button>
                        <button
                          type="button"
                          disabled={casePage >= caseTotalPages}
                          onClick={() => setCasePage((p) => Math.min(caseTotalPages, p + 1))}
                          className="rounded-lg border border-slate-200 p-1.5 hover:bg-slate-50 disabled:opacity-40"
                        >
                          <ChevronRight className="w-3.5 h-3.5" />
                        </button>
                      </div>
                    </div>
                  )}
                </div>
              )}

              {/* Sub-tab 2.5: 阶段二 跨系统测试数据构造与飞书账本 */}
              {detailTab === "data_prep" && (
                <TestDataPrepTab
                  requirement={activeReq}
                  agents={agents}
                  feishuBots={feishuBots}
                  credentials={credentials}
                  onRefreshCredentials={loadAuxData}
                  onLaunchAutoTestWithPlan={(planId) => {
                    const targetCases =
                      selectedCaseIds.length > 0
                        ? activeReq.cases.filter((c) => selectedCaseIds.includes(c.id))
                        : activeReq.cases.filter((c) => !c.archived);
                    setBatchModal({
                      requirementId: activeReq.id,
                      cases: targetCases,
                      initialDataPlanId: planId,
                    });
                  }}
                />
              )}

              {/* Sub-tab 3: 需求原文预览（含 AC 高亮与覆盖行标） */}
              {detailTab === "source" && (
                <div className="rounded-xl border border-slate-200 bg-slate-50 overflow-hidden">
                  <div className="px-4 py-2 border-b border-slate-200 bg-white flex items-center justify-between text-xs text-slate-500">
                    <span>原始需求 Markdown（行号对照 · 自动高亮 AC / 覆盖溯源行）</span>
                    <span>共 {activeReq.content_md.split("\n").length} 行</span>
                  </div>
                  <div className="max-h-[60vh] overflow-y-auto font-mono text-xs divide-y divide-slate-100">
                    {activeReq.content_md.split("\n").map((line, idx) => {
                      const lineNo = idx + 1;
                      const isAcLine = /\b(?:AC|REQ|TC)[-–—_]?\d+\b/i.test(line);
                      const coveredAcs = coverageLineMap.get(lineNo) ?? [];
                      return (
                        <div
                          key={lineNo}
                          className={`px-3 py-1 flex items-start gap-3 ${
                            isAcLine
                              ? "bg-amber-50/80"
                              : coveredAcs.length > 0
                                ? "bg-blue-50/40"
                                : "bg-white"
                          }`}
                        >
                          <span className="w-9 text-right text-[11px] text-slate-400 select-none shrink-0">
                            {lineNo}
                          </span>
                          <span className="flex-1 whitespace-pre-wrap break-words text-slate-800">
                            {line || " "}
                          </span>
                          {coveredAcs.length > 0 && (
                            <span className="shrink-0 flex flex-wrap gap-1">
                              {coveredAcs.map((ac) => (
                                <span
                                  key={ac}
                                  className={`rounded border px-1.5 py-0.2 text-[10px] ${badgeClass("blue")}`}
                                >
                                  {ac}
                                </span>
                              ))}
                            </span>
                          )}
                        </div>
                      );
                    })}
                  </div>
                </div>
              )}

              {/* Sub-tab 4: 基线与飞书多维表格同步账本 */}
              {detailTab === "sync" && (
                <div className="space-y-5">
                  <div className="space-y-2.5">
                    <div className="flex items-center justify-between">
                      <h4 className="text-sm font-semibold text-slate-900">需求基线记录</h4>
                      <button
                        type="button"
                        onClick={() => setBaselineOpen(true)}
                        className="text-xs text-blue-600 hover:underline font-medium"
                      >
                        + 确认新基线
                      </button>
                    </div>
                    {activeBaselines.length === 0 ? (
                      <div className="rounded-lg border border-dashed border-slate-200 p-6 text-center text-xs text-slate-400">
                        尚未确认任何需求基线，可点击上方「确认基线 / 同步飞书表格」冻结当前需求版本。
                      </div>
                    ) : (
                      <div className="space-y-2">
                        {activeBaselines.map((bl) => (
                          <div
                            key={bl.id}
                            className="rounded-xl border border-slate-200 bg-slate-50/60 p-3.5 space-y-2"
                          >
                            <div className="flex flex-wrap items-center justify-between gap-2">
                              <div className="flex items-center gap-2">
                                <span className="font-mono text-xs font-semibold text-slate-900">
                                  {bl.baseline_no}
                                </span>
                                <span
                                  className={`rounded border px-1.5 py-0.5 text-[10px] ${badgeClass(
                                    bl.status === "approved" ? "emerald" : "amber",
                                  )}`}
                                >
                                  {bl.status === "approved" ? "已生效" : "已撤回"}
                                </span>
                                <span className="text-[11px] font-mono text-slate-500">
                                  {bl.source_revision}
                                </span>
                              </div>
                              <div className="flex items-center gap-2">
                                <span className="text-[11px] text-slate-400">
                                  {formatDateTime(bl.approved_at)}
                                </span>
                                {bl.status === "approved" && (
                                  <button
                                    type="button"
                                    onClick={() => setWithdrawTargetId(bl.id)}
                                    className="rounded-md border border-amber-200 bg-amber-50 px-2 py-0.5 text-[11px] text-amber-800 hover:bg-amber-100"
                                  >
                                    撤回基线
                                  </button>
                                )}
                              </div>
                            </div>
                            {(bl.base_app_token || bl.base_table_id) && (
                              <div className="text-[11px] font-mono text-slate-500">
                                飞书多维表格：{bl.base_app_token} / {bl.base_table_id}
                              </div>
                            )}
                            {bl.withdraw_reason && (
                              <div className="text-xs text-amber-800">
                                撤回原因：{bl.withdraw_reason}
                              </div>
                            )}
                            {withdrawTargetId === bl.id && (
                              <div className="flex items-center gap-2 pt-1">
                                <input
                                  value={withdrawReason}
                                  onChange={(e) => setWithdrawReason(e.target.value)}
                                  placeholder="输入撤回原因（如：需求范围变更需重新评审）"
                                  className="flex-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1 text-xs"
                                />
                                <button
                                  type="button"
                                  disabled={busy}
                                  onClick={() => void handleWithdrawBaseline(bl.id)}
                                  className="rounded-lg bg-amber-600 px-3 py-1 text-xs font-medium text-white"
                                >
                                  确认撤回
                                </button>
                                <button
                                  type="button"
                                  onClick={() => {
                                    setWithdrawTargetId(null);
                                    setWithdrawReason("");
                                  }}
                                  className="text-xs text-slate-500"
                                >
                                  取消
                                </button>
                              </div>
                            )}
                          </div>
                        ))}
                      </div>
                    )}
                  </div>

                  <div className="space-y-2.5">
                    <h4 className="text-sm font-semibold text-slate-900">
                      飞书多维表格同步账本（支持失败一键重试）
                    </h4>
                    {activeSyncOps.length === 0 ? (
                      <div className="rounded-lg border border-dashed border-slate-200 p-6 text-center text-xs text-slate-400">
                        暂无飞书多维表格同步记录。
                      </div>
                    ) : (
                      <div className="divide-y divide-slate-100 rounded-xl border border-slate-200 overflow-hidden">
                        {activeSyncOps.map((op) => {
                          const sm = syncStateMeta[op.state] ?? {
                            label: op.state,
                            tone: "neutral" as const,
                          };
                          return (
                            <div
                              key={op.operation_key}
                              className="p-3.5 bg-white flex flex-wrap items-center justify-between gap-2 text-xs"
                            >
                              <div className="space-y-0.5">
                                <div className="flex items-center gap-2">
                                  <span className="font-mono text-slate-700">
                                    {op.operation_key}
                                  </span>
                                  <span
                                    className={`rounded border px-1.5 py-0.5 text-[10px] ${badgeClass(sm.tone)}`}
                                  >
                                    {sm.label}
                                  </span>
                                  <span className="text-[11px] text-slate-400">
                                    尝试 {op.attempts} 次
                                  </span>
                                </div>
                                <div className="text-slate-600">{op.detail}</div>
                              </div>
                              <div className="flex items-center gap-2">
                                <span className="text-[11px] text-slate-400">
                                  {formatDateTime(op.updated_at)}
                                </span>
                                {op.state !== "succeeded" && (
                                  <button
                                    type="button"
                                    disabled={busy}
                                    onClick={() => void handleRetrySync(op.operation_key)}
                                    className="inline-flex items-center gap-1 rounded-lg border border-blue-200 bg-blue-50 px-2.5 py-1 text-xs font-medium text-blue-700 hover:bg-blue-100 disabled:opacity-50"
                                  >
                                    <RotateCcw className="w-3 h-3" />
                                    重试同步
                                  </button>
                                )}
                              </div>
                            </div>
                          );
                        })}
                      </div>
                    )}
                  </div>
                </div>
              )}
            </div>
          </div>
        </div>
      ) : (
        /* ================================================================== */
        /* Level-1：四标签顶层工作台（需求列表 / 导入任务 / 跨端用例库 / 加密账号库） */
        /* ================================================================== */
        <div className="space-y-4">
          <div className="flex flex-wrap items-center gap-2 border-b border-slate-200">
            {(
              [
                ["prds", `需求列表 (${requirements.length})`, FileText],
                [
                  "imports",
                  `拆分与导入任务 (${importJobs.length})${activeImportCount > 0 ? ` · ${activeImportCount} 进行中` : ""}`,
                  Clock,
                ],
                ["cases", `跨端自动化用例库 (${allCases.length})`, ListChecks],
                ["credentials", `加密测试账号库 (${credentials.length})`, KeyRound],
              ] as const
            ).map(([key, label, Icon]) => {
              const active = topTab === key;
              return (
                <button
                  key={key}
                  type="button"
                  onClick={() => setTopTab(key)}
                  className={`inline-flex items-center gap-1.5 px-3.5 py-2.5 text-sm font-medium border-b-2 transition ${
                    active
                      ? "border-blue-600 text-blue-700"
                      : "border-transparent text-slate-500 hover:text-slate-800"
                  }`}
                >
                  <Icon className="w-4 h-4" />
                  {label}
                </button>
              );
            })}
          </div>

          {/* Tab 1: 需求列表 */}
          {topTab === "prds" && (
            <div className="space-y-4">
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div className="flex flex-wrap items-center gap-2">
                  <div className="relative">
                    <Search className="w-3.5 h-3.5 text-slate-400 absolute left-3 top-2.5" />
                    <input
                      value={reqSearch}
                      onChange={(e) => {
                        setReqSearch(e.target.value);
                        setReqPage(1);
                      }}
                      placeholder="搜索需求标题、Agent 或 AC 编号..."
                      className="rounded-lg border border-slate-200 bg-white pl-8 pr-3 py-1.5 text-xs outline-none focus:border-blue-400 w-64"
                    />
                  </div>
                  {(
                    [
                      ["all", "全部"],
                      ["approved", "已确认基线"],
                      ["draft", "草稿待审"],
                    ] as const
                  ).map(([val, label]) => (
                    <button
                      key={val}
                      type="button"
                      onClick={() => {
                        setReqStatusFilter(val);
                        setReqPage(1);
                      }}
                      className={`rounded-lg px-2.5 py-1.5 text-xs font-medium ${
                        reqStatusFilter === val
                          ? "bg-blue-600 text-white"
                          : "bg-white border border-slate-200 text-slate-600 hover:bg-slate-50"
                      }`}
                    >
                      {label}
                    </button>
                  ))}
                </div>
                <span className="text-xs text-slate-400">
                  显示 {pagedReqs.length} / {filteredReqs.length} 份需求
                </span>
              </div>

              {pagedReqs.length === 0 ? (
                <div className="rounded-xl border border-dashed border-slate-200 bg-white p-12 text-center space-y-2">
                  <FileText className="w-8 h-8 text-slate-300 mx-auto" />
                  <div className="text-sm font-medium text-slate-700">
                    {requirements.length === 0
                      ? "暂无需求文档"
                      : "当前筛选条件下没有匹配的需求文档"}
                  </div>
                  <p className="text-xs text-slate-500">
                    点击右上角「拆分 / 导入需求」粘贴 Markdown 或输入飞书文档链接，也可直接在全局 Agent 对话中发送需求。
                  </p>
                </div>
              ) : (
                <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                  {pagedReqs.map((req) => {
                    const activeCases = req.cases.filter((c) => !c.archived);
                    const platforms = Array.from(new Set(activeCases.map((c) => c.platform)));
                    const moduleCount = req.mindmap?.modules.length ?? 0;
                    const coverageCount = req.mindmap?.source_coverage?.points.length ?? 0;
                    const cardRunningJob = activeJobByReqId.get(req.id);
                    return (
                      <div
                        key={req.id}
                        onClick={() => enterRequirement(req)}
                        className="rounded-xl border border-slate-200 bg-white p-4 space-y-3 cursor-pointer hover:border-blue-300 hover:shadow-xs transition flex flex-col justify-between"
                      >
                        <div className="space-y-2">
                          {cardRunningJob && (
                            <div className="rounded-lg border border-blue-200 bg-blue-50/80 px-2.5 py-2 space-y-1.5">
                              <div className="flex items-center justify-between gap-2 text-[11px]">
                                <span className="inline-flex items-center gap-1 font-medium text-blue-800 truncate">
                                  <Loader2 className="w-3 h-3 animate-spin shrink-0" />
                                  {importStageLabels[cardRunningJob.stage] ?? cardRunningJob.stage}
                                </span>
                                <span className="font-mono font-semibold text-blue-700 shrink-0">
                                  {cardRunningJob.progress_percent}%
                                </span>
                              </div>
                              <div className="w-full h-1.5 rounded-full bg-white overflow-hidden">
                                <div
                                  className="h-full rounded-full bg-blue-600 transition-all duration-300"
                                  style={{ width: `${Math.max(cardRunningJob.progress_percent, 4)}%` }}
                                />
                              </div>
                              {cardRunningJob.progress_message && (
                                <div className="text-[11px] text-blue-700/90 truncate">
                                  {cardRunningJob.progress_message}
                                </div>
                              )}
                            </div>
                          )}
                          <div className="flex items-start justify-between gap-2">
                            <div className="space-y-1">
                              <div className="flex flex-wrap items-center gap-1.5">
                                <span
                                  className={`rounded border px-1.5 py-0.5 text-[10px] font-medium ${badgeClass(
                                    req.status === "approved" ? "emerald" : "blue",
                                  )}`}
                                >
                                  {req.status === "approved" ? "已确认基线" : "草稿待审"}
                                </span>
                                <span
                                  className={`rounded border px-1.5 py-0.5 text-[10px] font-mono ${badgeClass("neutral")}`}
                                >
                                  {req.source_revision}
                                </span>
                                <span className="text-[11px] text-slate-400">
                                  {sourceTypeLabel(req.source_type)}
                                </span>
                              </div>
                              <h3 className="text-sm font-semibold text-slate-900 line-clamp-2">
                                {req.title}
                              </h3>
                            </div>
                            <button
                              type="button"
                              onClick={(e) => {
                                e.stopPropagation();
                                setConfirmTarget({ kind: "req", item: req });
                              }}
                              title="删除需求"
                              className="rounded-lg p-1.5 text-slate-400 hover:bg-rose-50 hover:text-rose-600 shrink-0"
                            >
                              <Trash2 className="w-3.5 h-3.5" />
                            </button>
                          </div>

                          <div className="flex flex-wrap items-center gap-1.5 text-[11px]">
                            <span className={`rounded border px-1.5 py-0.5 ${badgeClass("blue")}`}>
                              {activeCases.length} 条用例
                            </span>
                            {moduleCount > 0 && (
                              <span className="rounded bg-slate-100 px-1.5 py-0.5 text-slate-600">
                                {moduleCount} 模块
                              </span>
                            )}
                            {coverageCount > 0 && (
                              <span className="rounded bg-emerald-50 text-emerald-700 border border-emerald-200 px-1.5 py-0.5">
                                {coverageCount} 原文溯源点
                              </span>
                            )}
                            {req.mindmap_feishu_url && (
                              <span className="rounded bg-indigo-50 text-indigo-700 border border-indigo-200 px-1.5 py-0.5">
                                已同步飞书导图
                              </span>
                            )}
                            {platforms.map((p) => (
                              <span
                                key={p}
                                className="rounded bg-slate-100 px-1.5 py-0.5 text-slate-600"
                              >
                                {platformLabels[p] ?? p}
                              </span>
                            ))}
                          </div>
                        </div>

                        <div className="pt-2 border-t border-slate-100 flex items-center justify-between text-[11px] text-slate-500">
                          <span className="inline-flex items-center gap-1 truncate max-w-[60%]">
                            <Bot className="w-3 h-3 text-slate-400 shrink-0" />
                            {req.split_agent_name ?? "本地拆分引擎"}
                          </span>
                          <span>{formatDateTime(req.updated_at)}</span>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}

              {reqTotalPages > 1 && (
                <div className="flex items-center justify-between text-xs text-slate-500">
                  <span>
                    第 {Math.min(reqPage, reqTotalPages)} / {reqTotalPages} 页
                  </span>
                  <div className="flex items-center gap-1.5">
                    <button
                      type="button"
                      disabled={reqPage <= 1}
                      onClick={() => setReqPage((p) => Math.max(1, p - 1))}
                      className="rounded-lg border border-slate-200 bg-white p-1.5 hover:bg-slate-50 disabled:opacity-40"
                    >
                      <ChevronLeft className="w-3.5 h-3.5" />
                    </button>
                    <button
                      type="button"
                      disabled={reqPage >= reqTotalPages}
                      onClick={() => setReqPage((p) => Math.min(reqTotalPages, p + 1))}
                      className="rounded-lg border border-slate-200 bg-white p-1.5 hover:bg-slate-50 disabled:opacity-40"
                    >
                      <ChevronRight className="w-3.5 h-3.5" />
                    </button>
                  </div>
                </div>
              )}
            </div>
          )}

          {/* Tab 2: 后台拆分与飞书导入任务队列 */}
          {topTab === "imports" && (
            <div className="rounded-xl border border-slate-200 bg-white overflow-hidden">
              <div className="px-4 py-3 border-b border-slate-100 flex items-center justify-between">
                <span className="text-sm font-semibold text-slate-900">
                  需求重新拆分与飞书文档异步导入任务
                </span>
                <span className="text-xs text-slate-400">
                  {activeImportCount > 0
                    ? `有 ${activeImportCount} 项进行中（实时推送 + 1.5 秒自动同步）`
                    : `共 ${importJobs.length} 条记录`}
                </span>
              </div>
              {importJobs.length === 0 ? (
                <div className="p-10 text-center text-xs text-slate-400 space-y-2">
                  <Clock className="w-7 h-7 text-slate-300 mx-auto" />
                  <div>
                    暂无后台拆分或导入任务。可在需求详情页点击「执行重新拆分」，或点击「拆分 / 导入需求」提交飞书异步导入任务。
                  </div>
                </div>
              ) : (
                <div className="divide-y divide-slate-100">
                  {importJobs.map((job) => {
                    const sm = importStateMeta[job.state] ?? {
                      label: job.state,
                      tone: "neutral" as const,
                    };
                    const kindMeta = jobSourceMeta(job.source_type);
                    const active = isImportActive(job);
                    return (
                      <div
                        key={job.id}
                        className="p-4 flex flex-wrap items-center justify-between gap-3"
                      >
                        <div className="space-y-1.5 min-w-0 flex-1">
                          <div className="flex flex-wrap items-center gap-2">
                            <span
                              className={`inline-flex items-center gap-1 rounded border px-1.5 py-0.5 text-[11px] font-medium ${badgeClass(sm.tone)}`}
                            >
                              {active && <Loader2 className="w-3 h-3 animate-spin" />}
                              {sm.label}
                            </span>
                            <span
                              className={`rounded border px-1.5 py-0.5 text-[10px] font-medium ${badgeClass(kindMeta.tone)}`}
                            >
                              {kindMeta.label}
                            </span>
                            <span className="text-xs font-medium text-slate-800">
                              {importStageLabels[job.stage] ?? job.stage}
                            </span>
                            <span className="text-[11px] font-mono text-slate-400">
                              {job.revision}
                            </span>
                            <span className="text-[11px] font-mono font-semibold text-blue-700">
                              {job.progress_percent}%
                            </span>
                            {job.progress_total > 0 && (
                              <span className="text-[11px] font-mono text-slate-500">
                                ({job.progress_current}/{job.progress_total})
                              </span>
                            )}
                            {job.platforms.map((p) => (
                              <span
                                key={p}
                                className="rounded bg-slate-100 px-1.5 py-0.5 text-[10px] text-slate-600"
                              >
                                {platformLabels[p] ?? p}
                              </span>
                            ))}
                          </div>
                          <div className="text-xs font-medium text-slate-700 truncate">
                            {job.source_ref}
                          </div>
                          {/* 进度条 */}
                          <div className="w-full max-w-xl h-1.5 rounded-full bg-slate-100 overflow-hidden">
                            <div
                              className={`h-full rounded-full transition-all duration-300 ${
                                job.state === "failed"
                                  ? "bg-rose-500"
                                  : job.state === "succeeded"
                                    ? "bg-emerald-500"
                                    : "bg-blue-600"
                              }`}
                              style={{
                                width: `${Math.max(job.progress_percent, active ? 4 : 0)}%`,
                              }}
                            />
                          </div>
                          {job.progress_message && (
                            <div className="text-xs text-slate-600">{job.progress_message}</div>
                          )}
                          {job.error_message && job.error_message !== job.progress_message && (
                            <div className="text-xs text-rose-600">{job.error_message}</div>
                          )}
                        </div>
                        <div className="flex items-center gap-2 shrink-0">
                          <span className="text-[11px] text-slate-400">
                            {active
                              ? `已耗时 ${formatElapsedSec(job.created_at, clockMs)}`
                              : formatDateTime(job.updated_at)}
                          </span>
                          {job.requirement_id ? (
                            <button
                              type="button"
                              onClick={() => void handleOpenImportJobResult(job.requirement_id!)}
                              className="rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700"
                            >
                              {active ? "查看实时进度" : "打开需求与用例"}
                            </button>
                          ) : null}
                          {job.state === "failed" && job.source_type !== "resplit" && (
                            <button
                              type="button"
                              onClick={() => {
                                setSplitMode("feishu");
                                setFeishuAsyncMode(true);
                                setFeishuDocUrl(job.source_ref);
                                setFeishuRevision(job.revision || "rev-1");
                                setSelectedPlatforms(
                                  job.platforms.length > 0 ? job.platforms : ["web"],
                                );
                                setDefaultTargetUrl(job.default_target_url ?? "");
                                setSelectedBotId(job.feishu_bot_id ?? "");
                                setSelectedAgentId(job.agent_id ?? "");
                                setRetryingJobId(job.id);
                                setSplitOpen(true);
                                window.scrollTo({ top: 0, behavior: "smooth" });
                              }}
                              className="inline-flex items-center gap-1 rounded-lg border border-blue-200 bg-blue-50 px-3 py-1.5 text-xs font-medium text-blue-700 hover:bg-blue-100"
                            >
                              <RotateCcw className="w-3.5 h-3.5" />
                              编辑并重试
                            </button>
                          )}
                          {!active && job.state === "failed" && (
                            <button
                              type="button"
                              onClick={() => setConfirmTarget({ kind: "import_job", item: job })}
                              className="inline-flex items-center gap-1 rounded-lg border border-rose-200 bg-white px-2.5 py-1.5 text-xs font-medium text-rose-600 hover:bg-rose-50"
                              title="删除失败的任务记录"
                            >
                              <Trash2 className="w-3.5 h-3.5" />
                              删除
                            </button>
                          )}
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          )}

          {/* Tab 3: 跨端自动化用例库 */}
          {topTab === "cases" && (
            <div className="rounded-xl border border-slate-200 bg-white overflow-hidden">
              <div className="p-4 border-b border-slate-100 flex flex-wrap items-center justify-between gap-2">
                <div className="flex flex-wrap items-center gap-2">
                  <div className="relative">
                    <Search className="w-3.5 h-3.5 text-slate-400 absolute left-2.5 top-2" />
                    <input
                      value={libSearch}
                      onChange={(e) => {
                        setLibSearch(e.target.value);
                        setLibPage(1);
                      }}
                      placeholder="搜索用例标题 / AC / 模块..."
                      className="rounded-lg border border-slate-200 bg-slate-50 pl-8 pr-3 py-1.5 text-xs outline-none focus:bg-white focus:border-blue-400 w-56"
                    />
                  </div>
                  <div className="flex items-center rounded-lg border border-slate-200 p-0.5 bg-slate-50 text-xs">
                    <button
                      type="button"
                      onClick={() => {
                        setLibScope("all");
                        setLibPage(1);
                      }}
                      className={`rounded-md px-2.5 py-1 ${
                        libScope === "all"
                          ? "bg-white text-slate-900 font-medium shadow-2xs"
                          : "text-slate-500"
                      }`}
                    >
                      全部用例
                    </button>
                    <button
                      type="button"
                      onClick={() => {
                        setLibScope("standalone");
                        setLibPage(1);
                      }}
                      className={`rounded-md px-2.5 py-1 ${
                        libScope === "standalone"
                          ? "bg-white text-slate-900 font-medium shadow-2xs"
                          : "text-slate-500"
                      }`}
                    >
                      仅独立用例
                    </button>
                  </div>
                  <select
                    value={libPlatformFilter}
                    onChange={(e) => {
                      setLibPlatformFilter(e.target.value);
                      setLibPage(1);
                    }}
                    className="rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs"
                  >
                    <option value="all">全部平台</option>
                    {Object.entries(platformLabels).map(([k, v]) => (
                      <option key={k} value={k}>
                        {v}
                      </option>
                    ))}
                  </select>
                  <label className="inline-flex items-center gap-1 text-xs text-slate-600 cursor-pointer">
                    <input
                      type="checkbox"
                      checked={libShowArchived}
                      onChange={(e) => {
                        setLibShowArchived(e.target.checked);
                        setLibPage(1);
                      }}
                    />
                    含已归档
                  </label>
                </div>

                <div className="flex items-center gap-2">
                  <button
                    type="button"
                    disabled={selectedLibCaseIds.length === 0}
                    onClick={() => {
                      const picked = allCases.filter(
                        (c) => selectedLibCaseIds.includes(c.id) && !c.archived,
                      );
                      if (picked.length > 0) {
                        setBatchModal({ requirementId: null, cases: picked });
                      }
                    }}
                    className="inline-flex items-center gap-1 rounded-lg bg-emerald-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-emerald-700 disabled:opacity-40"
                  >
                    <Layers className="w-3.5 h-3.5" />
                    批量执行 ({selectedLibCaseIds.length})
                  </button>
                  <button
                    type="button"
                    onClick={() =>
                      setEditorState({
                        open: true,
                        editingCase: null,
                        defaultRequirementId: null,
                        defaultAcceptanceId: `TC-${String(allCases.length + 1).padStart(2, "0")}`,
                      })
                    }
                    className="inline-flex items-center gap-1 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700"
                  >
                    <Plus className="w-3.5 h-3.5" />
                    新建独立用例
                  </button>
                </div>
              </div>

              {pagedLibCases.length === 0 ? (
                <div className="p-10 text-center text-xs text-slate-400">
                  暂无符合条件的跨端测试用例，可点击「新建独立用例」创建不依附特定需求文档的回归用例。
                </div>
              ) : (
                <div className="divide-y divide-slate-100">
                  {pagedLibCases.map((tc) => {
                    const checked = selectedLibCaseIds.includes(tc.id);
                    const stBadge = caseStatusBadge(tc);
                    return (
                      <div
                        key={tc.id}
                        className="p-3.5 flex flex-wrap items-center justify-between gap-2 hover:bg-slate-50/70"
                      >
                        <div className="flex items-start gap-2.5 min-w-0 flex-1">
                          <input
                            type="checkbox"
                            disabled={tc.archived}
                            checked={checked && !tc.archived}
                            onChange={() =>
                              setSelectedLibCaseIds((prev) =>
                                prev.includes(tc.id)
                                  ? prev.filter((x) => x !== tc.id)
                                  : [...prev, tc.id],
                              )
                            }
                            className="mt-1"
                          />
                          <div className="min-w-0 space-y-0.5">
                            <div className="flex flex-wrap items-center gap-1.5">
                              <span className={`rounded border px-1.5 py-0.5 text-[10px] font-mono ${badgeClass("blue")}`}>
                                {tc.acceptance_id || "TC"}
                              </span>
                              <span className="rounded bg-slate-100 px-1.5 py-0.5 text-[10px] text-slate-700">
                                {platformLabels[tc.platform] ?? tc.platform}
                              </span>
                              <span className={`rounded border px-1.5 py-0.5 text-[10px] font-mono ${badgeClass("neutral")}`}>
                                rev {tc.revision}
                              </span>
                              <span className={`rounded border px-1.5 py-0.5 text-[10px] ${badgeClass(stBadge.tone)}`}>
                                {stBadge.label}
                              </span>
                              <button
                                type="button"
                                onClick={() => setPreviewCase(tc)}
                                className="text-xs font-semibold text-slate-900 hover:text-blue-700 text-left"
                              >
                                {tc.title}
                              </button>
                            </div>
                            <div className="text-[11px] text-slate-500 flex flex-wrap gap-2">
                              <span>
                                {tc.requirement_id
                                  ? `来源需求：${reqTitleById.get(tc.requirement_id) ?? tc.requirement_id}`
                                  : "独立跨端用例"}
                              </span>
                              <span className="font-mono">断言：{tc.assertion_spec}</span>
                            </div>
                          </div>
                        </div>

                        <div className="flex items-center gap-1 shrink-0">
                          {!tc.archived && (
                            <button
                              type="button"
                              onClick={() => runSingleCase(tc)}
                              className="inline-flex items-center gap-1 rounded-lg bg-emerald-50 border border-emerald-200 px-2 py-1 text-xs font-medium text-emerald-700 hover:bg-emerald-100"
                            >
                              <Play className="w-3 h-3" />
                              执行
                            </button>
                          )}
                          <button
                            type="button"
                            onClick={() => setPreviewCase(tc)}
                            title="预览与预检"
                            className="rounded-lg p-1.5 text-slate-500 hover:bg-slate-100"
                          >
                            <Eye className="w-3.5 h-3.5" />
                          </button>
                          <button
                            type="button"
                            onClick={() => setRevisionCase(tc)}
                            title="修订历史"
                            className="rounded-lg p-1.5 text-slate-500 hover:bg-slate-100"
                          >
                            <History className="w-3.5 h-3.5" />
                          </button>
                          <button
                            type="button"
                            onClick={() =>
                              setEditorState({
                                open: true,
                                editingCase: tc,
                                defaultRequirementId: tc.requirement_id,
                                defaultAcceptanceId: tc.acceptance_id,
                              })
                            }
                            title="编辑"
                            className="rounded-lg p-1.5 text-slate-500 hover:bg-slate-100"
                          >
                            <Pencil className="w-3.5 h-3.5" />
                          </button>
                          <button
                            type="button"
                            onClick={() =>
                              setConfirmTarget({
                                kind: "archive",
                                item: tc,
                                archived: !tc.archived,
                              })
                            }
                            title={tc.archived ? "取消归档" : "归档"}
                            className="rounded-lg p-1.5 text-slate-500 hover:bg-amber-50 hover:text-amber-700"
                          >
                            {tc.archived ? (
                              <ArchiveRestore className="w-3.5 h-3.5" />
                            ) : (
                              <Archive className="w-3.5 h-3.5" />
                            )}
                          </button>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}

              {libTotalPages > 1 && (
                <div className="px-4 py-3 border-t border-slate-100 flex items-center justify-between text-xs text-slate-500">
                  <span>
                    共 {filteredLibCases.length} 条，第 {Math.min(libPage, libTotalPages)} /{" "}
                    {libTotalPages} 页
                  </span>
                  <div className="flex items-center gap-1.5">
                    <button
                      type="button"
                      disabled={libPage <= 1}
                      onClick={() => setLibPage((p) => Math.max(1, p - 1))}
                      className="rounded-lg border border-slate-200 p-1.5 hover:bg-slate-50 disabled:opacity-40"
                    >
                      <ChevronLeft className="w-3.5 h-3.5" />
                    </button>
                    <button
                      type="button"
                      disabled={libPage >= libTotalPages}
                      onClick={() => setLibPage((p) => Math.min(libTotalPages, p + 1))}
                      className="rounded-lg border border-slate-200 p-1.5 hover:bg-slate-50 disabled:opacity-40"
                    >
                      <ChevronRight className="w-3.5 h-3.5" />
                    </button>
                  </div>
                </div>
              )}
            </div>
          )}

          {/* Tab 4: 加密测试账号库 */}
          {topTab === "credentials" && (
            <CredentialsTab credentials={credentials} onRefresh={loadAuxData} />
          )}
        </div>
      )}

      {/* ==================================================================== */}
      {/* 抽屉与弹窗 */}
      {/* ==================================================================== */}
      <CasePreviewDrawer
        testCase={previewCase}
        requirementTitle={
          previewCase?.requirement_id
            ? reqTitleById.get(previewCase.requirement_id)
            : undefined
        }
        onClose={() => setPreviewCase(null)}
        onEdit={(tc) => {
          setPreviewCase(null);
          setEditorState({
            open: true,
            editingCase: tc,
            defaultRequirementId: tc.requirement_id,
            defaultAcceptanceId: tc.acceptance_id,
          });
        }}
        onOpenRevisions={(tc) => {
          setPreviewCase(null);
          setRevisionCase(tc);
        }}
        onRun={(tc) => {
          setPreviewCase(null);
          runSingleCase(tc);
        }}
      />

      <CaseEditorDrawer
        open={editorState.open}
        editingCase={editorState.editingCase}
        defaultRequirementId={editorState.defaultRequirementId}
        defaultAcceptanceId={editorState.defaultAcceptanceId}
        onClose={() => setEditorState((prev) => ({ ...prev, open: false }))}
        onSaved={async (saved, isNew) => {
          const msg = isNew
            ? `已创建测试用例「${saved.title}」（rev ${saved.revision}）。`
            : `已更新测试用例「${saved.title}」为 rev ${saved.revision}。`;
          setFeedback({ kind: "ok", text: msg });
          pushToast("success", msg);
          await refreshEverything();
        }}
      />

      <CaseRevisionsDrawer testCase={revisionCase} onClose={() => setRevisionCase(null)} />

      {activeReq && (
        <CaseEditDrawer
          open={caseEditOpen}
          requirement={activeReq}
          selectedCaseIds={selectedCaseIds}
          agents={agents}
          onClose={() => setCaseEditOpen(false)}
          onApplied={async (summaryMsg) => {
            setFeedback({ kind: "ok", text: summaryMsg });
            pushToast("success", summaryMsg);
            await refreshEverything();
          }}
        />
      )}

      <ConfirmDialog
        open={confirmTarget !== null}
        title={
          confirmTarget?.kind === "req"
            ? `删除需求「${confirmTarget.item.title}」？`
            : confirmTarget?.kind === "case"
              ? `永久删除测试用例「${confirmTarget.item.title}」？`
              : confirmTarget?.kind === "archive"
                ? confirmTarget.archived
                  ? `归档测试用例「${confirmTarget.item.title}」？`
                  : `恢复测试用例「${confirmTarget.item.title}」？`
                : confirmTarget?.kind === "import_job"
                  ? "删除失败的拆分/导入任务记录？"
                  : ""
        }
        description={
          confirmTarget?.kind === "req"
            ? "删除后将一并移除该需求下关联的全部测试用例、基线与同步账本，此操作不可撤销。"
            : confirmTarget?.kind === "case"
              ? "永久删除后将丢失该用例及其修订历史；若需保留审计追溯，建议使用「归档」。"
              : confirmTarget?.kind === "archive"
                ? confirmTarget.archived
                  ? "归档后保留全部修订历史，但不会进入后续自动化测试与飞书基线同步。"
                  : "取消归档后该用例将重新参与自动化测试执行与基线同步。"
                : confirmTarget?.kind === "import_job"
                  ? `将移除任务记录「${confirmTarget.item.source_ref}」（不影响已导入成功的其他需求）。`
                  : ""
        }
        busy={busy}
        onCancel={() => setConfirmTarget(null)}
        onConfirm={() => void handleConfirmAction()}
      />

      {batchModal && (
        <AgentBatchRunModal
          requirementId={batchModal.requirementId}
          requirementTitle={
            batchModal.requirementId ? reqTitleById.get(batchModal.requirementId) ?? null : null
          }
          initialDataPlanId={batchModal.initialDataPlanId ?? null}
          cases={batchModal.cases}
          agents={agents}
          onClose={() => setBatchModal(null)}
          onBatchStarted={(batch) => {
            pushToast(
              batch.errors.length === 0 ? "success" : "info",
              `已启动后台批量自动化测试「${batch.name}」（共 ${batch.total_items} 项），可实时查看进度与截图`,
            );
            setBatchModal(null);
            onOpenTestRun?.("");
          }}
        />
      )}
    </div>
  );
}
