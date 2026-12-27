import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import {
  FileText,
  Plus,
  RefreshCw,
  CheckCircle2,
  RotateCcw,
  ExternalLink,
  Eye,
  X,
  Copy,
  Check,
  ListChecks,
  Bot,
  GitBranch,
  ChevronRight,
  ChevronLeft,
  ChevronDown,
  ArrowLeft,
  Play,
  KeyRound,
  Trash2,
  Download,
  Search,
  Sparkles,
} from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import { badgeClass, formatDateTime, formatSyncState } from "../../lib/labels";
import type {
  AgentItem,
  DeviceTestCaseItem,
  DraftCaseSummary,
  MyPermissions,
  PrdDocumentSummary,
  PrdMindmapTree,
  RequirementBaselineSummary,
  RequirementImportJob,
  SyncOperation,
  TestCredentialItem,
} from "../../lib/types";
import { AgentBatchRunModal, type BatchCaseOption } from "./AgentBatchRunModal";

interface RequirementsFeatureProps {
  api: WorkbenchApiClient;
  projectId: string;
  permissions: MyPermissions | null;
}

type TopViewTab = "prds" | "imports" | "cases" | "credentials";
type PrdDetailTab = "mindmap" | "cases" | "source" | "sync";

const importStates: Record<RequirementImportJob["state"], string> = {
  queued: "排队中",
  running: "处理中",
  succeeded: "已完成",
  failed: "失败",
  needs_reconciliation: "待核对",
};
const importStages: Record<RequirementImportJob["stage"], string> = {
  queued: "等待后台执行",
  reading: "1/4 读取飞书文档",
  drafting: "2/4 Agent 拆分需求",
  publishing: "3/4 生成飞书思维导图",
  saving: "4/4 保存工作台草稿",
  done: "已保存工作台草稿",
};
const isImportActive = (job: RequirementImportJob) =>
  job.state === "queued" || job.state === "running";

function buildFeishuDocLink(prd: PrdDocumentSummary): string | null {
  if (prd.feishu_doc_url && prd.feishu_doc_url.startsWith("http")) {
    return prd.feishu_doc_url;
  }
  if (prd.source_uri?.startsWith("feishu://docx/")) {
    const token = prd.source_uri.slice("feishu://docx/".length).split("?")[0];
    if (token) return `https://feishu.cn/docx/${token}`;
  }
  return null;
}

function buildFeishuBaseLink(c: DraftCaseSummary): string | null {
  if (c.feishu_record_url && c.feishu_record_url.startsWith("http")) {
    return c.feishu_record_url;
  }
  if (c.base_app_token && c.base_record_id) {
    const params = new URLSearchParams();
    if (c.base_table_id) params.set("table", c.base_table_id);
    params.set("record", c.base_record_id);
    return `https://feishu.cn/base/${c.base_app_token}?${params.toString()}`;
  }
  return null;
}

function summarizeSteps(stepsSpec: unknown): string[] {
  if (!stepsSpec) return [];
  if (Array.isArray(stepsSpec)) {
    return stepsSpec.map((item, idx) => {
      if (typeof item === "string") return `${idx + 1}. ${item}`;
      if (item && typeof item === "object") {
        const rec = item as Record<string, unknown>;
        const action = String(rec.detail ?? rec.action ?? rec.step ?? `步骤 ${idx + 1}`);
        const assertion = rec.assertion ?? rec.expected;
        return assertion
          ? `${idx + 1}. ${action} → 预期：${String(assertion)}`
          : `${idx + 1}. ${action}`;
      }
      return `${idx + 1}. ${String(item)}`;
    });
  }
  if (typeof stepsSpec === "object") {
    const rec = stepsSpec as Record<string, unknown>;
    if (Array.isArray(rec.steps)) return summarizeSteps(rec.steps);
    if (typeof rec.assertion === "string") return [`1. 断言：${rec.assertion}`];
    return [JSON.stringify(stepsSpec, null, 2)];
  }
  return [String(stepsSpec)];
}

function fallbackMindmapFromPrd(prd: PrdDocumentSummary): PrdMindmapTree {
  if (prd.mindmap_json && Array.isArray(prd.mindmap_json.modules) && prd.mindmap_json.modules.length > 0) {
    return prd.mindmap_json;
  }
  const byMod = new Map<string, DraftCaseSummary[]>();
  for (const c of prd.cases) {
    const mod = (c.module_path || "核心验收模块").split("/")[0].trim() || "核心验收模块";
    const list = byMod.get(mod) ?? [];
    list.push(c);
    byMod.set(mod, list);
  }
  return {
    root: prd.title,
    modules: Array.from(byMod.entries()).map(([modTitle, cases]) => ({
      title: modTitle,
      scenarios: [
        {
          title: "已关联飞书测试用例",
          cases: cases.map((c) => ({
            acceptance_id: c.acceptance_id || "AC",
            title: c.title,
            platform: c.platform || "web",
            priority: "P1",
            test_case_id: c.test_case_id,
            base_record_id: c.base_record_id,
          })),
        },
      ],
    })),
  };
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
    for (const s of m.scenarios) {
      lines.push(`      <node TEXT="${esc(s.title)}">`);
      for (const c of s.cases) {
        lines.push(
          `        <node TEXT="${esc(`[${c.acceptance_id}] ${c.title} (${c.platform || "web"})`)}" />`,
        );
      }
      lines.push(`      </node>`);
    }
    lines.push(`    </node>`);
  }
  lines.push(`  </node>`, `</map>`);
  return lines.join("\n");
}

function downloadTextFile(filename: string, content: string, mime = "application/xml") {
  const blob = new Blob([content], { type: mime });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  a.click();
  URL.revokeObjectURL(url);
}

export function RequirementsFeature({ api, projectId, permissions }: RequirementsFeatureProps) {
  const canEdit = permissions?.permissions.includes("requirements.edit") ?? false;
  const canRead = permissions?.permissions.includes("requirements.read") ?? false;

  const [topTab, setTopTab] = useState<TopViewTab>("prds");
  const [prds, setPrds] = useState<PrdDocumentSummary[]>([]);
  const [deviceCases, setDeviceCases] = useState<DeviceTestCaseItem[]>([]);
  const [baselines, setBaselines] = useState<RequirementBaselineSummary[]>([]);
  const [syncOps, setSyncOps] = useState<SyncOperation[]>([]);
  const [agents, setAgents] = useState<AgentItem[]>([]);
  const [credentials, setCredentials] = useState<TestCredentialItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  // Level-1 PRD list filters & pagination
  const [prdSearch, setPrdSearch] = useState("");
  const [prdStatusFilter, setPrdStatusFilter] = useState<"all" | "draft" | "approved">("all");
  const [prdPage, setPrdPage] = useState(1);
  const [prdPageSize, setPrdPageSize] = useState(6);

  // Level-2 PRD Drill-down state
  const [activePrdId, setActivePrdId] = useState<string | null>(null);
  const [detailTab, setDetailTab] = useState<PrdDetailTab>("mindmap");
  const [collapsedModules, setCollapsedModules] = useState<Record<string, boolean>>({});
  const [caseSearch, setCaseSearch] = useState("");
  const [casePage, setCasePage] = useState(1);
  const [casePageSize, setCasePageSize] = useState(5);
  const [selectedCaseIds, setSelectedCaseIds] = useState<string[]>([]);
  const [resplitAgentId, setResplitAgentId] = useState("");
  const [resplitting, setResplitting] = useState(false);

  // Standalone cross-platform test case library pagination & selection
  const [libSearch, setLibSearch] = useState("");
  const [libPage, setLibPage] = useState(1);
  const libPageSize = 6;
  const [selectedLibCaseIds, setSelectedLibCaseIds] = useState<string[]>([]);

  // Import Feishu Docx form (with Agent selection)
  const [showImport, setShowImport] = useState(false);
  const [docToken, setDocToken] = useState("");
  const [revision, setRevision] = useState("rev-1");
  const [importAgentId, setImportAgentId] = useState("");
  const [importing, setImporting] = useState(false);
  const [importJobs, setImportJobs] = useState<RequirementImportJob[]>([]);
  const [importJobsLoaded, setImportJobsLoaded] = useState(false);
  const [importJobsError, setImportJobsError] = useState<string | null>(null);
  const [importRefresh, setImportRefresh] = useState(0);
  const submitImport = useRef<AbortController | null>(null);
  const openImportResult = useRef<AbortController | null>(null);

  useEffect(() => () => {
    submitImport.current?.abort();
    openImportResult.current?.abort();
  }, []);

  // Baseline approval modal state
  const [approvingPrd, setApprovingPrd] = useState<PrdDocumentSummary | null>(null);
  const [baselineNo, setBaselineNo] = useState("");
  const [baseAppToken, setBaseAppToken] = useState("");
  const [baseTableId, setBaseTableId] = useState("");
  const [approving, setApproving] = useState(false);

  // Case preview drawer & Batch Agent Execution Modal
  const [previewCase, setPreviewCase] = useState<{
    title: string;
    acceptanceId?: string | null;
    platform?: string;
    modulePath?: string | null;
    preconditions?: string | null;
    stepsSpec: unknown;
    feishuUrl?: string | null;
    prdTitle?: string;
  } | null>(null);
  const [batchModal, setBatchModal] = useState<{
    prdDocumentId?: string | null;
    cases: BatchCaseOption[];
  } | null>(null);

  // Credential tab create form
  const [credLabel, setCredLabel] = useState("");
  const [credTarget, setCredTarget] = useState("");
  const [credUser, setCredUser] = useState("");
  const [credPass, setCredPass] = useState("");
  const [credNotes, setCredNotes] = useState("");
  const [credScope, setCredScope] = useState<"private" | "project">("private");
  const [savingCred, setSavingCred] = useState(false);

  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const loadAll = useCallback(
    async (signal?: AbortSignal) => {
      setLoading(true);
      setErrorMsg(null);
      try {
        const [prdData, baseData, opsData, devCaseData, agentData, credData] = await Promise.all([
          api.listPrdDocuments(projectId, signal),
          api.listBaselines(projectId, signal),
          api.listSyncOperations(projectId, signal),
          api.listDeviceTestCases(projectId, signal).catch(() => [] as DeviceTestCaseItem[]),
          api.listAgents(projectId, signal).catch(() => [] as AgentItem[]),
          api.listTestCredentials(projectId, signal).catch(() => [] as TestCredentialItem[]),
        ]);
        if (!signal?.aborted) {
          setPrds(prdData);
          setBaselines(baseData);
          setSyncOps(opsData);
          setDeviceCases(devCaseData);
          const enabledAgents = agentData.filter((a) => a.enabled);
          setAgents(enabledAgents);
          setCredentials(credData);
          const defaultSplitAgent =
            enabledAgents.find((a) => a.id === "agt_builtin_feishu_prd_mindmap") ??
            enabledAgents.find((a) => a.category === "prd") ??
            enabledAgents[0];
          if (defaultSplitAgent) {
            setImportAgentId((prev) => prev || defaultSplitAgent.id);
            setResplitAgentId((prev) => prev || defaultSplitAgent.id);
          }
        }
      } catch (err) {
        if (!signal?.aborted) {
          setErrorMsg(err instanceof ApiClientError ? err.message : "加载飞书需求与用例失败");
        }
      } finally {
        if (!signal?.aborted) setLoading(false);
      }
    },
    [api, projectId],
  );

  useEffect(() => {
    const controller = new AbortController();
    void loadAll(controller.signal);
    return () => controller.abort();
  }, [loadAll]);

  useEffect(() => {
    if (!canRead) {
      setImportJobs([]);
      setImportJobsLoaded(false);
      setImportJobsError(null);
      return;
    }
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    let completed = new Set<string>();
    async function poll() {
      let delay = 10000;
      try {
        const jobs = await api.listFeishuImports(projectId, controller.signal);
        if (controller.signal.aborted) return;
        setImportJobs(jobs);
        setImportJobsLoaded(true);
        setImportJobsError(null);
        if (jobs.some(isImportActive)) delay = 2000;
        const succeeded = new Set(jobs.filter((job) => job.state === "succeeded").map((job) => job.id));
        if ([...succeeded].some((id) => !completed.has(id))) {
          // Also refresh the drafts when a job finished while the user was on another tab.
          const documents = await api.listPrdDocuments(projectId, controller.signal).catch(() => null);
          if (!controller.signal.aborted && documents) {
            setPrds(documents);
            completed = succeeded;
          }
        }
      } catch (err) {
        if (controller.signal.aborted) return;
        if (err instanceof ApiClientError && [401, 403, 404].includes(err.status)) {
          setImportJobs([]);
        }
        setImportJobsError(err instanceof ApiClientError ? err.message : "暂时无法刷新导入任务，稍后自动重试。");
      }
      if (!controller.signal.aborted) timer = setTimeout(() => void poll(), delay);
    }
    void poll();
    return () => {
      controller.abort();
      clearTimeout(timer);
    };
  }, [api, canRead, projectId, importRefresh]);

  const activePrd = useMemo(
    () => prds.find((p) => p.prd_document_id === activePrdId) ?? null,
    [prds, activePrdId],
  );

  // Level-1 filtered + paginated PRDs
  const filteredPrds = useMemo(() => {
    const q = prdSearch.trim().toLowerCase();
    return prds.filter((p) => {
      if (prdStatusFilter === "approved" && p.status !== "approved") return false;
      if (prdStatusFilter === "draft" && p.status === "approved") return false;
      if (q && !p.title.toLowerCase().includes(q) && !p.prd_document_id.toLowerCase().includes(q)) {
        return false;
      }
      return true;
    });
  }, [prds, prdSearch, prdStatusFilter]);

  const prdTotalPages = Math.max(1, Math.ceil(filteredPrds.length / prdPageSize));
  const pagedPrds = useMemo(() => {
    const safePage = Math.min(prdPage, prdTotalPages);
    const start = (safePage - 1) * prdPageSize;
    return filteredPrds.slice(start, start + prdPageSize);
  }, [filteredPrds, prdPage, prdPageSize, prdTotalPages]);

  // Level-2 filtered + paginated cases inside activePrd
  const filteredActiveCases = useMemo(() => {
    if (!activePrd) return [];
    const q = caseSearch.trim().toLowerCase();
    return activePrd.cases.filter((c) => {
      if (!q) return true;
      return (
        c.title.toLowerCase().includes(q) ||
        (c.acceptance_id ?? "").toLowerCase().includes(q) ||
        (c.module_path ?? "").toLowerCase().includes(q)
      );
    });
  }, [activePrd, caseSearch]);

  const caseTotalPages = Math.max(1, Math.ceil(filteredActiveCases.length / casePageSize));
  const pagedActiveCases = useMemo(() => {
    const safePage = Math.min(casePage, caseTotalPages);
    const start = (safePage - 1) * casePageSize;
    return filteredActiveCases.slice(start, start + casePageSize);
  }, [filteredActiveCases, casePage, casePageSize, caseTotalPages]);

  // Standalone case library filtered + paginated
  const standaloneDeviceCases = useMemo(() => {
    const prdCaseIds = new Set(prds.flatMap((p) => p.cases.map((c) => c.test_case_id)));
    const q = libSearch.trim().toLowerCase();
    return deviceCases.filter((c) => {
      if (prdCaseIds.has(c.id)) return false;
      if (!q) return true;
      return (
        c.title.toLowerCase().includes(q) ||
        c.platform.toLowerCase().includes(q) ||
        (c.preconditions ?? "").toLowerCase().includes(q)
      );
    });
  }, [deviceCases, prds, libSearch]);

  const libTotalPages = Math.max(1, Math.ceil(standaloneDeviceCases.length / libPageSize));
  const pagedLibCases = useMemo(() => {
    const safePage = Math.min(libPage, libTotalPages);
    const start = (safePage - 1) * libPageSize;
    return standaloneDeviceCases.slice(start, start + libPageSize);
  }, [standaloneDeviceCases, libPage, libPageSize, libTotalPages]);

  function enterPrdDetail(prd: PrdDocumentSummary) {
    setActivePrdId(prd.prd_document_id);
    setDetailTab("mindmap");
    setCaseSearch("");
    setCasePage(1);
    setSelectedCaseIds(prd.cases.map((c) => c.test_case_id));
    setCollapsedModules({});
  }

  async function handleCopy(key: string, text: string) {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedKey(key);
      setTimeout(() => setCopiedKey((prev) => (prev === key ? null : prev)), 1500);
    } catch {
      // ignore clipboard errors
    }
  }

  async function handleImport(e: FormEvent) {
    e.preventDefault();
    if (submitImport.current) return;
    const controller = new AbortController();
    submitImport.current = controller;
    setImporting(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      const job = await api.queueFeishuImport(
        projectId, docToken.trim(), revision.trim(), importAgentId || null, controller.signal,
      );
      if (controller.signal.aborted) return;
      setImportJobs((prev) => [job, ...prev.filter((item) => item.id !== job.id)]);
      setShowImport(false);
      setDocToken("");
      setActivePrdId(null);
      setTopTab("imports");
      setImportRefresh((value) => value + 1);
      setNotice(isImportActive(job) ? "导入任务已受理。可以离开页面，后台会继续处理。" : null);
    } catch (err) {
      if (!controller.signal.aborted) {
        setErrorMsg(err instanceof ApiClientError ? err.message : "提交飞书导入任务失败");
      }
    } finally {
      if (submitImport.current === controller) submitImport.current = null;
      if (!controller.signal.aborted) setImporting(false);
    }
  }

  async function handleOpenImportResult(prdId: string) {
    openImportResult.current?.abort();
    const controller = new AbortController();
    openImportResult.current = controller;
    setErrorMsg(null);
    try {
      const documents = await api.listPrdDocuments(projectId, controller.signal);
      if (controller.signal.aborted) return;
      setPrds(documents);
      const prd = documents.find((item) => item.prd_document_id === prdId);
      if (prd) {
        setTopTab("prds");
        enterPrdDetail(prd);
      } else {
        setErrorMsg("该需求草稿已不可访问。");
      }
    } catch (err) {
      if (!controller.signal.aborted) {
        setErrorMsg(err instanceof ApiClientError ? err.message : "无法打开需求草稿");
      }
    }
  }

  async function handleResplit(prd: PrdDocumentSummary) {
    setResplitting(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      const updated = await api.resplitFeishuPrd(
        projectId,
        prd.prd_document_id,
        resplitAgentId || null,
      );
      setNotice(
        `已由 Agent「${updated.split_agent_name ?? "需求拆分 Agent"}」重新拆解出思维导图与 ${updated.cases.length} 条用例${
          updated.mindmap_feishu_url ? "，并已同步生成飞书原生白板思维导图" : ""
        }。`,
      );
      setSelectedCaseIds(updated.cases.map((c) => c.test_case_id));
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "Agent 拆分需求失败");
    } finally {
      setResplitting(false);
    }
  }

  async function handleApproveBaseline(e: FormEvent) {
    e.preventDefault();
    if (!approvingPrd) return;
    setApproving(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      await api.approveBaseline(projectId, {
        prd_document_id: approvingPrd.prd_document_id,
        baseline_no: baselineNo.trim() || `BL-${Date.now()}`,
        case_ids: approvingPrd.cases.map((c) => c.test_case_id),
        base_app_token: baseAppToken.trim(),
        base_table_id: baseTableId.trim(),
      });
      setApprovingPrd(null);
      setNotice("基线已确认，思维导图叶子用例已同步映射至飞书多维表格。");
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "同步飞书多维表格失败");
    } finally {
      setApproving(false);
    }
  }

  async function handleRetrySync(opKey: string) {
    try {
      await api.retrySyncOperation(projectId, opKey);
      setNotice(`已触发同步操作 ${opKey} 重试对账。`);
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "重试同步失败");
    }
  }

  async function handleCreateCredential(e: FormEvent) {
    e.preventDefault();
    setSavingCred(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      await api.createTestCredential(projectId, {
        label: credLabel,
        target_scope: credTarget,
        username: credUser,
        password: credPass,
        notes: credNotes,
        visibility_scope: credScope,
      });
      setCredLabel("");
      setCredTarget("");
      setCredUser("");
      setCredPass("");
      setCredNotes("");
      setNotice("加密测试账号已保存（AES-256-GCM 密文存储，Agent 执行时可安全勾选代填）。");
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "保存测试账号失败");
    } finally {
      setSavingCred(false);
    }
  }

  async function handleDeleteCredential(id: string) {
    try {
      await api.deleteTestCredential(projectId, id);
      setNotice("已删除测试账号凭据。");
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "删除测试账号失败");
    }
  }

  return (
    <div className="space-y-5">
      {/* 顶部标题与全局操作 */}
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div>
          <h2 className="text-xl font-semibold text-slate-900">飞书需求与思维导图用例中心</h2>
          <p className="text-sm text-slate-500 mt-1">
            由 Agent 管理中的专属智能体将飞书需求拆解为「飞书思维导图 + 飞书多维表格映射」，层级进入单需求后可一键选设备、挂加密测试账号发起自动化测试。
          </p>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => { void loadAll(); setImportRefresh((value) => value + 1); }}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-2 text-sm text-slate-700 hover:bg-slate-50"
          >
            <RefreshCw className="w-4 h-4" />
            刷新
          </button>
          {canEdit && (
            <button
              type="button"
              onClick={() => setShowImport((v) => !v)}
              className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-2 text-sm font-medium text-white hover:bg-blue-700"
            >
              <Plus className="w-4 h-4" />
              导入飞书需求（Agent 拆分）
            </button>
          )}
        </div>
      </div>

      {/* 顶层视图标签 */}
      {!activePrd && (
        <div className="flex flex-wrap items-center gap-2 border-b border-slate-200">
          {(
            [
              ["prds", `飞书需求列表 (${prds.length})`],
              ["imports", `导入任务${importJobs.some(isImportActive) ? ` (${importJobs.filter(isImportActive).length} 进行中)` : ""}`],
              ["cases", `跨端自动化用例库 (${standaloneDeviceCases.length})`],
              ["credentials", `加密测试账号库 (${credentials.length})`],
            ] as const
          ).map(([id, label]) => (
            <button
              key={id}
              type="button"
              onClick={() => setTopTab(id)}
              className={`px-4 py-2.5 text-sm font-medium border-b-2 -mb-px transition ${
                topTab === id
                  ? "border-blue-600 text-blue-700"
                  : "border-transparent text-slate-600 hover:text-slate-900"
              }`}
            >
              {label}
            </button>
          ))}
        </div>
      )}

      {notice && (
        <div className="rounded-lg border border-emerald-200 bg-emerald-50 px-4 py-3 text-sm text-emerald-800">
          {notice}
        </div>
      )}
      {errorMsg && (
        <div
          role="alert"
          className="rounded-lg border border-rose-200 bg-rose-50 px-4 py-3 text-sm text-rose-700"
        >
          {errorMsg}
        </div>
      )}

      {/* 导入飞书需求表单（支持选择拆分 Agent） */}
      {showImport && (
        <form
          onSubmit={handleImport}
          className="rounded-xl border border-blue-200 bg-blue-50/40 p-5 space-y-4"
        >
          <div className="flex items-center justify-between">
            <div>
              <h3 className="text-sm font-semibold text-slate-900">
                导入飞书文档并由 Agent 拆分为思维导图与用例
              </h3>
              <p className="text-xs text-slate-500 mt-0.5">
                提交后由后台读取飞书文档、拆分需求并保存用例草稿。你可以在「导入任务」中查看进度。
              </p>
            </div>
            <button
              type="button"
              onClick={() => setShowImport(false)}
              className="text-xs text-slate-500 hover:text-slate-800"
            >
              关闭
            </button>
          </div>
          <div className="grid grid-cols-1 sm:grid-cols-3 gap-3 text-xs">
            <label className="space-y-1">
              <span className="font-medium text-slate-700">飞书文档 Token / URL</span>
              <input
                required
                value={docToken}
                onChange={(e) => setDocToken(e.target.value)}
                placeholder="如 WSbvdo6zcobQ2Ex7I6jcK1WhnXf"
                className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
              />
            </label>
            <label className="space-y-1">
              <span className="font-medium text-slate-700">修订版本号</span>
              <input
                required
                value={revision}
                onChange={(e) => setRevision(e.target.value)}
                className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
              />
            </label>
            <label className="space-y-1">
              <span className="font-medium text-slate-700">执行拆分的智能体（Agent 管理）</span>
              <select
                value={importAgentId}
                onChange={(e) => setImportAgentId(e.target.value)}
                className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
              >
                {agents.map((a) => (
                  <option key={a.id} value={a.id}>
                    {a.name}
                  </option>
                ))}
              </select>
            </label>
          </div>
          <div className="flex justify-end gap-2">
            <button
              type="button"
              onClick={() => setShowImport(false)}
              className="rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-sm text-slate-700"
            >
              取消
            </button>
            <button
              type="submit"
              disabled={importing}
              className="rounded-lg bg-blue-600 px-4 py-1.5 text-sm font-medium text-white hover:bg-blue-700 disabled:opacity-50"
            >
              {importing ? "正在提交…" : "提交导入任务"}
            </button>
          </div>
        </form>
      )}

      {/* ===================== LEVEL 2: 单个需求详情（层级进入） ===================== */}
      {activePrd ? (
        (() => {
          const docUrl = buildFeishuDocLink(activePrd);
          const mindmapTree = fallbackMindmapFromPrd(activePrd);
          const prdBaselines = baselines.filter(
            (b) => b.prd_document_id === activePrd.prd_document_id,
          );
          const selectedCasesForRun: BatchCaseOption[] = activePrd.cases
            .filter((c) => selectedCaseIds.includes(c.test_case_id))
            .map((c) => ({ id: c.test_case_id, title: c.title, platform: c.platform }));

          return (
            <div className="space-y-4">
              {/* 面包屑与顶部快捷动作 */}
              <div className="rounded-xl border border-slate-200 bg-white p-5 space-y-4">
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <div className="flex items-center gap-2 text-xs text-slate-500">
                    <button
                      type="button"
                      onClick={() => setActivePrdId(null)}
                      className="inline-flex items-center gap-1 rounded-md border border-slate-200 bg-slate-50 px-2.5 py-1 font-medium text-slate-700 hover:bg-slate-100"
                    >
                      <ArrowLeft className="w-3.5 h-3.5" />
                      返回需求列表
                    </button>
                    <ChevronRight className="w-3.5 h-3.5 text-slate-400" />
                    <span className="font-medium text-slate-900">{activePrd.title}</span>
                  </div>
                  <div className="flex flex-wrap items-center gap-2">
                    {docUrl && (
                      <a
                        href={docUrl}
                        target="_blank"
                        rel="noreferrer"
                        className="inline-flex items-center gap-1 rounded-lg border border-blue-200 bg-blue-50 px-3 py-1.5 text-xs font-medium text-blue-700 hover:bg-blue-100"
                      >
                        <ExternalLink className="w-3.5 h-3.5" />
                        飞书需求文档
                      </a>
                    )}
                    {activePrd.mindmap_feishu_url && (
                      <a
                        href={activePrd.mindmap_feishu_url}
                        target="_blank"
                        rel="noreferrer"
                        className="inline-flex items-center gap-1 rounded-lg border border-purple-200 bg-purple-50 px-3 py-1.5 text-xs font-medium text-purple-700 hover:bg-purple-100"
                      >
                        <GitBranch className="w-3.5 h-3.5" />
                        打开飞书思维导图
                        <ExternalLink className="w-3 h-3" />
                      </a>
                    )}
                    {canEdit && (
                      <button
                        type="button"
                        onClick={() => {
                          setApprovingPrd(activePrd);
                          setBaselineNo(`BL-${new Date().toISOString().slice(0, 10).replace(/-/g, "")}-01`);
                        }}
                        className="inline-flex items-center gap-1 rounded-lg border border-emerald-200 bg-emerald-50 px-3 py-1.5 text-xs font-medium text-emerald-700 hover:bg-emerald-100"
                      >
                        <CheckCircle2 className="w-3.5 h-3.5" />
                        同步飞书多维表格
                      </button>
                    )}
                    <button
                      type="button"
                      disabled={activePrd.cases.length === 0}
                      onClick={() =>
                        setBatchModal({
                          prdDocumentId: activePrd.prd_document_id,
                          cases:
                            selectedCasesForRun.length > 0
                              ? selectedCasesForRun
                              : activePrd.cases.map((c) => ({
                                  id: c.test_case_id,
                                  title: c.title,
                                  platform: c.platform,
                                })),
                        })
                      }
                      className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
                    >
                      <Play className="w-3.5 h-3.5" />
                      发起 Agent 多设备测试
                    </button>
                  </div>
                </div>

                {/* 需求元数据 + Agent 重新拆分条 */}
                <div className="flex flex-wrap items-center justify-between gap-3 pt-2 border-t border-slate-100">
                  <div className="space-y-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <h3 className="text-lg font-semibold text-slate-900">{activePrd.title}</h3>
                      <span
                        className={`rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(
                          activePrd.status === "approved" ? "emerald" : "amber",
                        )}`}
                      >
                        {activePrd.status === "approved" ? "已确认基线" : "草稿待审"}
                      </span>
                      <span className="inline-flex items-center gap-1 rounded-full border border-indigo-200 bg-indigo-50 px-2.5 py-0.5 text-[11px] text-indigo-800">
                        <Bot className="w-3 h-3" />
                        拆分 Agent：{activePrd.split_agent_name ?? "飞书需求拆分与思维导图用例 Agent"}
                      </span>
                    </div>
                    <div className="text-xs text-slate-500">
                      修订：{activePrd.source_revision} · 模块分支：{mindmapTree.modules.length} 个 · 映射用例：
                      {activePrd.cases.length} 条 · 最近更新：{formatDateTime(activePrd.updated_at)}
                    </div>
                  </div>

                  {canEdit && (
                    <div className="flex flex-wrap items-center gap-2">
                      <select
                        aria-label="选择拆分需求的 Agent"
                        value={resplitAgentId}
                        onChange={(e) => setResplitAgentId(e.target.value)}
                        className="rounded-lg border border-slate-200 bg-slate-50 px-2.5 py-1.5 text-xs text-slate-700"
                      >
                        {agents.map((a) => (
                          <option key={a.id} value={a.id}>
                            拆分 Agent：{a.name}
                          </option>
                        ))}
                      </select>
                      <button
                        type="button"
                        disabled={resplitting}
                        onClick={() => void handleResplit(activePrd)}
                        className="inline-flex items-center gap-1.5 rounded-lg border border-purple-200 bg-purple-50 px-3 py-1.5 text-xs font-medium text-purple-800 hover:bg-purple-100 disabled:opacity-50"
                      >
                        <Sparkles className="w-3.5 h-3.5" />
                        {resplitting ? "Agent 拆分中..." : "用 Agent 重新拆分导图"}
                      </button>
                    </div>
                  )}
                </div>

                {/* 确认基线同步多维表格弹条 */}
                {approvingPrd && approvingPrd.prd_document_id === activePrd.prd_document_id && (
                  <form
                    onSubmit={handleApproveBaseline}
                    className="rounded-xl border border-emerald-200 bg-emerald-50/50 p-4 space-y-3 text-xs"
                  >
                    <div className="font-semibold text-emerald-900">
                      将思维导图叶子用例（{activePrd.cases.length} 条）确认基线并映射同步至飞书多维表格
                    </div>
                    <div className="grid grid-cols-1 sm:grid-cols-3 gap-2.5">
                      <input
                        required
                        value={baselineNo}
                        onChange={(e) => setBaselineNo(e.target.value)}
                        placeholder="基线编号如 BL-20261226-02"
                        className="rounded-lg border border-slate-300 bg-white px-2.5 py-1.5"
                      />
                      <input
                        required
                        value={baseAppToken}
                        onChange={(e) => setBaseAppToken(e.target.value)}
                        placeholder="飞书多维表格 App Token"
                        className="rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 font-mono"
                      />
                      <input
                        required
                        value={baseTableId}
                        onChange={(e) => setBaseTableId(e.target.value)}
                        placeholder="数据表 Table ID"
                        className="rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 font-mono"
                      />
                    </div>
                    <div className="flex justify-end gap-2">
                      <button
                        type="button"
                        onClick={() => setApprovingPrd(null)}
                        className="rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-slate-700"
                      >
                        取消
                      </button>
                      <button
                        type="submit"
                        disabled={approving}
                        className="rounded-lg bg-emerald-600 px-3.5 py-1.5 font-medium text-white hover:bg-emerald-700 disabled:opacity-50"
                      >
                        {approving ? "同步中..." : "确认基线并写入多维表格"}
                      </button>
                    </div>
                  </form>
                )}

                {/* 需求详情子页签 */}
                <div className="flex flex-wrap items-center gap-1 border-b border-slate-200 pt-1">
                  {(
                    [
                      ["mindmap", `思维导图视图 (${mindmapTree.modules.length} 模块)`],
                      ["cases", `测试用例列表 (${activePrd.cases.length})`],
                      ["source", "需求原文预览"],
                      ["sync", `基线与同步 (${prdBaselines.length})`],
                    ] as const
                  ).map(([id, label]) => (
                    <button
                      key={id}
                      type="button"
                      onClick={() => setDetailTab(id)}
                      className={`px-3.5 py-2 text-xs font-medium border-b-2 -mb-px transition ${
                        detailTab === id
                          ? "border-blue-600 text-blue-700"
                          : "border-transparent text-slate-600 hover:text-slate-900"
                      }`}
                    >
                      {label}
                    </button>
                  ))}
                </div>

                {/* SUB-TAB 1: 交互式思维导图视图 + 飞书白板思维导图 + 多维表格映射 */}
                {detailTab === "mindmap" && (
                  <div className="space-y-4">
                    <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-purple-100 bg-purple-50/40 px-4 py-2.5 text-xs">
                      <div className="flex flex-wrap items-center gap-2 text-purple-900">
                        <GitBranch className="w-4 h-4 text-purple-600" />
                        <span className="font-semibold">飞书思维导图 ↔ 多维表格映射视图</span>
                        {activePrd.mindmap_feishu_url ? (
                          <a
                            href={activePrd.mindmap_feishu_url}
                            target="_blank"
                            rel="noreferrer"
                            className="inline-flex items-center gap-1 font-mono text-purple-700 hover:underline"
                          >
                            {activePrd.mindmap_feishu_url}
                            <ExternalLink className="w-3 h-3" />
                          </a>
                        ) : (
                          <span className="text-purple-700/80">
                            点击上方「用 Agent 重新拆分导图」可同步在飞书云文档中生成原生白板思维导图
                          </span>
                        )}
                      </div>
                      <div className="flex items-center gap-2">
                        <button
                          type="button"
                          onClick={() =>
                            downloadTextFile(
                              `${activePrd.title}-测试用例思维导图.mm`,
                              exportFreemindXml(mindmapTree),
                            )
                          }
                          className="inline-flex items-center gap-1 rounded-md border border-purple-200 bg-white px-2.5 py-1 text-[11px] font-medium text-purple-800 hover:bg-purple-50"
                        >
                          <Download className="w-3 h-3" />
                          导出 .mm（XMind / 飞书导图导入）
                        </button>
                      </div>
                    </div>

                    {/* 层级思维导图可视化树 */}
                    <div className="rounded-xl border border-slate-200 bg-slate-50/70 p-5 overflow-x-auto">
                      <div className="flex flex-col lg:flex-row items-start gap-6 min-w-[720px]">
                        {/* 中心主题节点 */}
                        <div className="shrink-0 rounded-xl bg-blue-600 text-white px-4 py-3 shadow-sm max-w-[230px]">
                          <div className="text-[10px] uppercase tracking-wider text-blue-100">
                            中心主题 · PRD
                          </div>
                          <div className="text-sm font-semibold mt-0.5">{mindmapTree.root}</div>
                          <div className="text-[11px] text-blue-100 mt-1">
                            {mindmapTree.modules.length} 个模块 · {activePrd.cases.length} 条用例
                          </div>
                        </div>

                        {/* 分支树 */}
                        <div className="flex-1 space-y-4 border-l-2 border-blue-200 pl-5">
                          {mindmapTree.modules.map((mod, mi) => {
                            const modKey = `${mi}-${mod.title}`;
                            const collapsed = !!collapsedModules[modKey];
                            return (
                              <div key={modKey} className="space-y-2.5">
                                <button
                                  type="button"
                                  onClick={() =>
                                    setCollapsedModules((prev) => ({
                                      ...prev,
                                      [modKey]: !prev[modKey],
                                    }))
                                  }
                                  className="inline-flex items-center gap-2 rounded-lg border border-indigo-200 bg-indigo-50 px-3 py-1.5 text-xs font-semibold text-indigo-900 hover:bg-indigo-100"
                                >
                                  {collapsed ? (
                                    <ChevronRight className="w-3.5 h-3.5" />
                                  ) : (
                                    <ChevronDown className="w-3.5 h-3.5" />
                                  )}
                                  <span>{mod.title}</span>
                                  <span className="rounded bg-white px-1.5 py-0.5 text-[10px] text-indigo-700">
                                    {mod.scenarios.reduce((acc, s) => acc + s.cases.length, 0)} 用例
                                  </span>
                                </button>

                                {!collapsed && (
                                  <div className="ml-4 border-l-2 border-indigo-200 pl-4 space-y-3">
                                    {mod.scenarios.map((scen, si) => (
                                      <div key={`${modKey}-${si}`} className="space-y-2">
                                        <div className="inline-flex items-center gap-1.5 rounded-md border border-slate-200 bg-white px-2.5 py-1 text-xs font-medium text-slate-700">
                                          <span className="w-1.5 h-1.5 rounded-full bg-purple-500" />
                                          {scen.title}
                                        </div>
                                        <div className="ml-4 border-l border-dashed border-slate-300 pl-3 grid grid-cols-1 xl:grid-cols-2 gap-2">
                                          {scen.cases.map((leaf, ci) => {
                                            const matched = activePrd.cases.find(
                                              (c) =>
                                                c.test_case_id === leaf.test_case_id ||
                                                c.acceptance_id === leaf.acceptance_id ||
                                                c.title === leaf.title,
                                            );
                                            const baseLink = matched
                                              ? buildFeishuBaseLink(matched)
                                              : null;
                                            return (
                                              <div
                                                key={`${modKey}-${si}-${ci}`}
                                                className="rounded-lg border border-slate-200 bg-white p-2.5 text-xs flex items-start justify-between gap-2 hover:border-blue-300 transition"
                                              >
                                                <div className="min-w-0 space-y-1">
                                                  <div className="flex flex-wrap items-center gap-1.5">
                                                    <span className="rounded bg-amber-50 border border-amber-200 px-1.5 py-0.2 font-mono text-[10px] text-amber-800">
                                                      {leaf.acceptance_id}
                                                    </span>
                                                    <span className="rounded bg-slate-100 px-1.5 py-0.2 text-[10px] text-slate-600">
                                                      {leaf.platform || matched?.platform || "web"}
                                                    </span>
                                                    {leaf.priority && (
                                                      <span className="rounded bg-blue-50 px-1.5 py-0.2 text-[10px] text-blue-700">
                                                        {leaf.priority}
                                                      </span>
                                                    )}
                                                  </div>
                                                  <div className="font-medium text-slate-900">
                                                    {leaf.title}
                                                  </div>
                                                  {baseLink && (
                                                    <a
                                                      href={baseLink}
                                                      target="_blank"
                                                      rel="noreferrer"
                                                      className="inline-flex items-center gap-1 text-[11px] text-blue-600 hover:underline font-mono"
                                                    >
                                                      多维表格映射：{matched?.base_record_id}
                                                      <ExternalLink className="w-2.5 h-2.5" />
                                                    </a>
                                                  )}
                                                </div>
                                                {matched && (
                                                  <button
                                                    type="button"
                                                    onClick={() =>
                                                      setPreviewCase({
                                                        title: matched.title,
                                                        acceptanceId: matched.acceptance_id,
                                                        platform: matched.platform,
                                                        modulePath: matched.module_path,
                                                        preconditions: matched.preconditions,
                                                        stepsSpec: matched.steps_spec,
                                                        feishuUrl: baseLink,
                                                        prdTitle: activePrd.title,
                                                      })
                                                    }
                                                    className="shrink-0 rounded border border-slate-200 px-2 py-1 text-[11px] text-slate-600 hover:bg-slate-50"
                                                  >
                                                    详情
                                                  </button>
                                                )}
                                              </div>
                                            );
                                          })}
                                        </div>
                                      </div>
                                    ))}
                                  </div>
                                )}
                              </div>
                            );
                          })}
                        </div>
                      </div>
                    </div>
                  </div>
                )}

                {/* SUB-TAB 2: 用例列表（带分页 + 多选一键启动 Agent 测试） */}
                {detailTab === "cases" && (
                  <div className="space-y-3">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="relative w-72">
                        <Search className="w-3.5 h-3.5 text-slate-400 absolute left-3 top-1/2 -translate-y-1/2" />
                        <input
                          value={caseSearch}
                          onChange={(e) => {
                            setCaseSearch(e.target.value);
                            setCasePage(1);
                          }}
                          placeholder="搜索用例标题、AC 编号或模块..."
                          className="w-full rounded-lg border border-slate-200 bg-slate-50 pl-8 pr-3 py-1.5 text-xs focus:bg-white"
                        />
                      </div>
                      <div className="flex items-center gap-2">
                        <span className="text-xs text-slate-500">
                          已选 {selectedCasesForRun.length} / {activePrd.cases.length} 条
                        </span>
                        <button
                          type="button"
                          disabled={selectedCasesForRun.length === 0}
                          onClick={() =>
                            setBatchModal({
                              prdDocumentId: activePrd.prd_document_id,
                              cases: selectedCasesForRun,
                            })
                          }
                          className="inline-flex items-center gap-1 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-40"
                        >
                          <Play className="w-3.5 h-3.5" />
                          用已选用例启动 Agent 测试
                        </button>
                      </div>
                    </div>

                    <div className="overflow-x-auto rounded-lg border border-slate-200">
                      <table className="w-full text-xs text-left">
                        <thead className="bg-slate-50 text-slate-500 border-b border-slate-200">
                          <tr>
                            <th className="px-3 py-2.5 w-8">
                              <input
                                type="checkbox"
                                checked={
                                  activePrd.cases.length > 0 &&
                                  selectedCaseIds.length === activePrd.cases.length
                                }
                                onChange={(e) =>
                                  setSelectedCaseIds(
                                    e.target.checked
                                      ? activePrd.cases.map((c) => c.test_case_id)
                                      : [],
                                  )
                                }
                              />
                            </th>
                            <th className="px-3 py-2.5 font-medium">验收项 / 模块</th>
                            <th className="px-3 py-2.5 font-medium">用例标题与步骤预览</th>
                            <th className="px-3 py-2.5 font-medium">平台</th>
                            <th className="px-3 py-2.5 font-medium">飞书多维表格映射</th>
                            <th className="px-3 py-2.5 font-medium text-right">操作</th>
                          </tr>
                        </thead>
                        <tbody className="divide-y divide-slate-100">
                          {pagedActiveCases.map((c) => {
                            const baseUrl = buildFeishuBaseLink(c);
                            const stepLines = summarizeSteps(c.steps_spec);
                            const checked = selectedCaseIds.includes(c.test_case_id);
                            return (
                              <tr key={c.test_case_id} className="hover:bg-slate-50/70">
                                <td className="px-3 py-2.5 align-top">
                                  <input
                                    type="checkbox"
                                    checked={checked}
                                    onChange={(e) =>
                                      setSelectedCaseIds((prev) =>
                                        e.target.checked
                                          ? [...prev, c.test_case_id]
                                          : prev.filter((id) => id !== c.test_case_id),
                                      )
                                    }
                                  />
                                </td>
                                <td className="px-3 py-2.5 align-top">
                                  <div className="font-mono text-slate-800">
                                    {c.acceptance_id ?? "—"}
                                  </div>
                                  {c.module_path && (
                                    <div className="text-[11px] text-purple-700 mt-0.5">
                                      {c.module_path}
                                    </div>
                                  )}
                                </td>
                                <td className="px-3 py-2.5 align-top">
                                  <div className="font-medium text-slate-900">{c.title}</div>
                                  {stepLines.length > 0 && (
                                    <div className="text-[11px] text-slate-500 mt-0.5 line-clamp-2">
                                      {stepLines.slice(0, 2).join("；")}
                                    </div>
                                  )}
                                </td>
                                <td className="px-3 py-2.5 align-top">
                                  <span className="rounded bg-slate-100 px-1.5 py-0.5 text-[11px] text-slate-700">
                                    {c.platform ?? "web"}
                                  </span>
                                </td>
                                <td className="px-3 py-2.5 align-top">
                                  {baseUrl ? (
                                    <a
                                      href={baseUrl}
                                      target="_blank"
                                      rel="noreferrer"
                                      className="inline-flex items-center gap-1 font-mono text-blue-600 hover:underline"
                                    >
                                      {c.base_record_id ?? "打开多维表格"}
                                      <ExternalLink className="w-3 h-3" />
                                    </a>
                                  ) : (
                                    <span className="text-slate-400">待确认基线同步</span>
                                  )}
                                </td>
                                <td className="px-3 py-2.5 align-top text-right space-x-1.5 whitespace-nowrap">
                                  <button
                                    type="button"
                                    onClick={() =>
                                      setPreviewCase({
                                        title: c.title,
                                        acceptanceId: c.acceptance_id,
                                        platform: c.platform,
                                        modulePath: c.module_path,
                                        preconditions: c.preconditions,
                                        stepsSpec: c.steps_spec,
                                        feishuUrl: baseUrl,
                                        prdTitle: activePrd.title,
                                      })
                                    }
                                    className="inline-flex items-center gap-1 rounded border border-slate-200 bg-white px-2 py-1 text-[11px] text-slate-700 hover:bg-slate-50"
                                  >
                                    <Eye className="w-3 h-3" />
                                    预览
                                  </button>
                                  <button
                                    type="button"
                                    onClick={() =>
                                      setBatchModal({
                                        prdDocumentId: activePrd.prd_document_id,
                                        cases: [
                                          {
                                            id: c.test_case_id,
                                            title: c.title,
                                            platform: c.platform,
                                          },
                                        ],
                                      })
                                    }
                                    className="inline-flex items-center gap-1 rounded border border-blue-200 bg-blue-50 px-2 py-1 text-[11px] text-blue-700 hover:bg-blue-100"
                                  >
                                    <Play className="w-3 h-3" />
                                    运行
                                  </button>
                                </td>
                              </tr>
                            );
                          })}
                        </tbody>
                      </table>
                    </div>

                    {/* 用例分页栏 */}
                    <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-slate-600 pt-1">
                      <div>
                        共 {filteredActiveCases.length} 条用例 · 第 {Math.min(casePage, caseTotalPages)}{" "}
                        / {caseTotalPages} 页
                      </div>
                      <div className="flex items-center gap-2">
                        <select
                          value={casePageSize}
                          onChange={(e) => {
                            setCasePageSize(Number(e.target.value));
                            setCasePage(1);
                          }}
                          className="rounded border border-slate-200 bg-white px-2 py-1 text-xs"
                        >
                          <option value={5}>5 条/页</option>
                          <option value={10}>10 条/页</option>
                          <option value={20}>20 条/页</option>
                        </select>
                        <button
                          type="button"
                          disabled={casePage <= 1}
                          onClick={() => setCasePage((p) => Math.max(1, p - 1))}
                          className="inline-flex items-center gap-1 rounded border border-slate-200 px-2.5 py-1 disabled:opacity-40 hover:bg-slate-50"
                        >
                          <ChevronLeft className="w-3.5 h-3.5" />
                          上一页
                        </button>
                        <button
                          type="button"
                          disabled={casePage >= caseTotalPages}
                          onClick={() => setCasePage((p) => Math.min(caseTotalPages, p + 1))}
                          className="inline-flex items-center gap-1 rounded border border-slate-200 px-2.5 py-1 disabled:opacity-40 hover:bg-slate-50"
                        >
                          下一页
                          <ChevronRight className="w-3.5 h-3.5" />
                        </button>
                      </div>
                    </div>
                  </div>
                )}

                {/* SUB-TAB 3: 飞书需求原文预览 */}
                {detailTab === "source" && (
                  <div className="rounded-xl border border-slate-200 bg-slate-50 p-4 space-y-2 text-xs leading-relaxed">
                    {(activePrd.raw_content || "").trim() ? (
                      (activePrd.raw_content || "").split("\n").map((line, i) => {
                        const t = line.trim();
                        if (t.startsWith("#")) {
                          return (
                            <div key={i} className="font-semibold text-sm text-slate-900 pt-2">
                              {t.replace(/^#+\s*/, "")}
                            </div>
                          );
                        }
                        if (/AC-[A-Z0-9_-]+/i.test(t)) {
                          return (
                            <div
                              key={i}
                              className="rounded bg-amber-50 border border-amber-200 px-2.5 py-1.5 text-amber-950 font-medium"
                            >
                              {line}
                            </div>
                          );
                        }
                        return (
                          <div key={i} className="text-slate-700 whitespace-pre-wrap">
                            {line || "\u00A0"}
                          </div>
                        );
                      })
                    ) : (
                      <div className="text-slate-400">暂无需求原文内容。</div>
                    )}
                  </div>
                )}

                {/* SUB-TAB 4: 基线与多维表格同步记录 */}
                {detailTab === "sync" && (
                  <div className="space-y-3 text-xs">
                    {prdBaselines.length > 0 && (
                      <div className="space-y-2">
                        <div className="font-semibold text-slate-800">已确认基线</div>
                        {prdBaselines.map((b) => (
                          <div
                            key={b.id}
                            className="rounded-lg border border-slate-200 bg-slate-50 px-3.5 py-2.5 flex items-center justify-between"
                          >
                            <div>
                              <span className="font-semibold text-slate-900">{b.baseline_no}</span>
                              <span className="ml-2 text-slate-500">
                                修订 {b.source_revision} · {formatDateTime(b.approved_at)}
                              </span>
                            </div>
                            <span
                              className={`rounded-full border px-2 py-0.5 text-[11px] ${badgeClass(
                                b.status === "approved" ? "emerald" : "rose",
                              )}`}
                            >
                              {b.status === "approved" ? "已确认生效" : "已撤回"}
                            </span>
                          </div>
                        ))}
                      </div>
                    )}
                    <div className="space-y-2">
                      <div className="font-semibold text-slate-800">飞书同步账本（{syncOps.length}）</div>
                      {syncOps.slice(0, 12).map((op) => {
                        const st = formatSyncState(op.state);
                        return (
                          <div
                            key={`${op.connector_id}-${op.operation_key}`}
                            className="rounded-lg border border-slate-200 px-3 py-2 flex items-center justify-between gap-2"
                          >
                            <div className="min-w-0">
                              <div className="font-mono text-slate-800 truncate">
                                {op.operation_key}
                              </div>
                              <div className="text-[11px] text-slate-500">
                                {op.connector_id} · {op.direction} · 尝试 {op.attempts} 次 ·{" "}
                                {formatDateTime(op.updated_at)}
                              </div>
                            </div>
                            <div className="flex items-center gap-2 shrink-0">
                              <span
                                className={`rounded-full border px-2 py-0.5 text-[11px] ${badgeClass(st.tone)}`}
                              >
                                {st.label}
                              </span>
                              {op.state !== "succeeded" && canEdit && (
                                <button
                                  type="button"
                                  onClick={() => void handleRetrySync(op.operation_key)}
                                  className="inline-flex items-center gap-1 rounded border border-slate-200 px-2 py-1 text-[11px] text-slate-700 hover:bg-slate-50"
                                >
                                  <RotateCcw className="w-3 h-3" />
                                  重试
                                </button>
                              )}
                            </div>
                          </div>
                        );
                      })}
                    </div>
                  </div>
                )}
              </div>
            </div>
          );
        })()
      ) : topTab === "imports" ? (
        <section className="space-y-3" aria-label="飞书需求导入任务">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <p className="text-sm text-slate-500">显示当前项目中你提交的最近 50 条任务，进行中的任务优先显示。</p>
            <button type="button" className="text-sm text-blue-700 hover:underline"
              onClick={() => setImportRefresh((value) => value + 1)}>刷新进度</button>
          </div>
          <div className="text-sm text-slate-500" role="status">
            {importJobsError ?? (!importJobsLoaded && importJobs.length === 0 ? "正在读取导入任务…" :
              importJobs.length === 0 ? "暂无导入任务。" : "")}
          </div>
          <ul className="space-y-2">
            {canRead && importJobs.map((job) => (
              <li key={job.id} className="rounded-xl border border-slate-200 bg-white p-4">
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <div className="min-w-0 flex-1">
                    <p className="break-all text-sm font-medium text-slate-900">{job.source_ref}</p>
                    <p className="mt-1 text-xs text-slate-500">修订 {job.revision} · 更新于 {formatDateTime(job.updated_at)}</p>
                  </div>
                  <span className="rounded-md bg-slate-100 px-2 py-1 text-xs font-medium text-slate-700">
                    {importStates[job.state]}
                  </span>
                </div>
                <div className="mt-3 flex flex-wrap items-center justify-between gap-2 text-sm">
                  <p className="text-slate-700">{importStages[job.stage]}</p>
                  {job.state === "succeeded" && job.prd_document_id && (
                    <button type="button" className="font-medium text-blue-700 hover:underline"
                      onClick={() => { if (job.prd_document_id) void handleOpenImportResult(job.prd_document_id); }}>
                      打开需求与用例
                    </button>
                  )}
                  {job.state === "failed" && canEdit && (
                    <button type="button" className="font-medium text-blue-700 hover:underline"
                      onClick={() => { setDocToken(job.source_ref); setRevision(job.revision); setShowImport(true); }}>
                      重新填写导入
                    </button>
                  )}
                </div>
                {job.error_message && <p className="mt-2 text-sm text-rose-700">{job.error_message}</p>}
              </li>
            ))}
          </ul>
        </section>
      ) : topTab === "prds" ? (
        /* ===================== LEVEL 1: 飞书需求分页列表 ===================== */
        <div className="rounded-xl border border-slate-200 bg-white overflow-hidden">
          <div className="p-4 border-b border-slate-100 flex flex-wrap items-center justify-between gap-3">
            <div className="flex items-center gap-2">
              {(["all", "approved", "draft"] as const).map((st) => (
                <button
                  key={st}
                  type="button"
                  onClick={() => {
                    setPrdStatusFilter(st);
                    setPrdPage(1);
                  }}
                  className={`rounded-md px-2.5 py-1 text-xs font-medium ${
                    prdStatusFilter === st
                      ? "bg-blue-50 text-blue-700 border border-blue-200"
                      : "text-slate-600 hover:bg-slate-100 border border-transparent"
                  }`}
                >
                  {st === "all" ? "全部需求" : st === "approved" ? "已确认基线" : "草稿待审"}
                </button>
              ))}
            </div>
            <div className="relative w-64">
              <Search className="w-3.5 h-3.5 text-slate-400 absolute left-3 top-1/2 -translate-y-1/2" />
              <input
                value={prdSearch}
                onChange={(e) => {
                  setPrdSearch(e.target.value);
                  setPrdPage(1);
                }}
                placeholder="搜索飞书需求标题..."
                className="w-full rounded-lg border border-slate-200 bg-slate-50 pl-8 pr-3 py-1.5 text-xs focus:bg-white"
              />
            </div>
          </div>

          {loading ? (
            <div className="p-10 text-center text-xs text-slate-500">正在加载飞书需求列表...</div>
          ) : pagedPrds.length === 0 ? (
            <div className="p-10 text-center text-xs text-slate-500">
              当前暂无匹配的飞书需求文档，请点击右上角「导入飞书需求（Agent 拆分）」。
            </div>
          ) : (
            <div className="divide-y divide-slate-100">
              {pagedPrds.map((prd) => {
                const docUrl = buildFeishuDocLink(prd);
                const modCount = prd.mindmap_json?.modules?.length ?? 0;
                return (
                  <div
                    key={prd.prd_document_id}
                    onClick={() => enterPrdDetail(prd)}
                    className="p-4 hover:bg-blue-50/40 cursor-pointer transition flex flex-wrap items-center justify-between gap-4"
                  >
                    <div className="space-y-1.5 min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <FileText className="w-4 h-4 text-blue-600 shrink-0" />
                        <span className="font-semibold text-sm text-slate-900">{prd.title}</span>
                        <span
                          className={`rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(
                            prd.status === "approved" ? "emerald" : "amber",
                          )}`}
                        >
                          {prd.status === "approved" ? "已确认基线" : "草稿待审"}
                        </span>
                        <span className="inline-flex items-center gap-1 rounded-full border border-indigo-200 bg-indigo-50 px-2 py-0.5 text-[11px] text-indigo-700">
                          <Bot className="w-3 h-3" />
                          {prd.split_agent_name ?? "飞书需求拆分 Agent"}
                        </span>
                        {prd.mindmap_feishu_url && (
                          <span className="inline-flex items-center gap-1 rounded-full border border-purple-200 bg-purple-50 px-2 py-0.5 text-[11px] text-purple-700">
                            <GitBranch className="w-3 h-3" />
                            已生成飞书思维导图
                          </span>
                        )}
                      </div>

                      <div
                        className="flex flex-wrap items-center gap-3 text-xs text-slate-500"
                        onClick={(e) => e.stopPropagation()}
                      >
                        {docUrl && (
                          <span className="inline-flex items-center gap-1">
                            <a
                              href={docUrl}
                              target="_blank"
                              rel="noreferrer"
                              className="text-blue-600 hover:underline font-mono inline-flex items-center gap-1"
                            >
                              飞书需求原文
                              <ExternalLink className="w-3 h-3" />
                            </a>
                            <button
                              type="button"
                              onClick={() => void handleCopy(prd.prd_document_id, docUrl)}
                              className="rounded border border-slate-200 px-1 py-0.5 text-[10px] text-slate-500 hover:bg-slate-100"
                            >
                              {copiedKey === prd.prd_document_id ? (
                                <Check className="w-2.5 h-2.5 text-emerald-600" />
                              ) : (
                                <Copy className="w-2.5 h-2.5" />
                              )}
                            </button>
                          </span>
                        )}
                        {prd.mindmap_feishu_url && (
                          <a
                            href={prd.mindmap_feishu_url}
                            target="_blank"
                            rel="noreferrer"
                            className="text-purple-700 hover:underline font-mono inline-flex items-center gap-1"
                          >
                            飞书思维导图
                            <ExternalLink className="w-3 h-3" />
                          </a>
                        )}
                        <span>
                          思维导图：{modCount > 0 ? `${modCount} 模块` : "待拆分"} · 用例{" "}
                          {prd.cases.length} 条
                        </span>
                        <span>更新：{formatDateTime(prd.updated_at)}</span>
                      </div>
                    </div>

                    <div className="shrink-0 flex items-center gap-2">
                      <button
                        type="button"
                        onClick={(e) => {
                          e.stopPropagation();
                          enterPrdDetail(prd);
                        }}
                        className="inline-flex items-center gap-1 rounded-lg border border-blue-200 bg-blue-50 px-3 py-1.5 text-xs font-medium text-blue-700 hover:bg-blue-100"
                      >
                        进入思维导图与用例
                        <ChevronRight className="w-3.5 h-3.5" />
                      </button>
                    </div>
                  </div>
                );
              })}
            </div>
          )}

          {/* Level-1 分页栏 */}
          <div className="px-4 py-3 border-t border-slate-100 bg-slate-50/50 flex flex-wrap items-center justify-between gap-2 text-xs text-slate-600">
            <div>
              共 {filteredPrds.length} 份飞书需求 · 第 {Math.min(prdPage, prdTotalPages)} /{" "}
              {prdTotalPages} 页
            </div>
            <div className="flex items-center gap-2">
              <select
                value={prdPageSize}
                onChange={(e) => {
                  setPrdPageSize(Number(e.target.value));
                  setPrdPage(1);
                }}
                className="rounded border border-slate-200 bg-white px-2 py-1 text-xs"
              >
                <option value={6}>6 条/页</option>
                <option value={10}>10 条/页</option>
                <option value={20}>20 条/页</option>
              </select>
              <button
                type="button"
                disabled={prdPage <= 1}
                onClick={() => setPrdPage((p) => Math.max(1, p - 1))}
                className="inline-flex items-center gap-1 rounded border border-slate-200 bg-white px-2.5 py-1 disabled:opacity-40"
              >
                <ChevronLeft className="w-3.5 h-3.5" />
                上一页
              </button>
              <button
                type="button"
                disabled={prdPage >= prdTotalPages}
                onClick={() => setPrdPage((p) => Math.min(prdTotalPages, p + 1))}
                className="inline-flex items-center gap-1 rounded border border-slate-200 bg-white px-2.5 py-1 disabled:opacity-40"
              >
                下一页
                <ChevronRight className="w-3.5 h-3.5" />
              </button>
            </div>
          </div>
        </div>
      ) : topTab === "cases" ? (
        /* ===================== TOP TAB 2: 跨端自动化用例库（带分页 + 多选执行） ===================== */
        <div className="rounded-xl border border-slate-200 bg-white overflow-hidden">
          <div className="p-4 border-b border-slate-100 flex flex-wrap items-center justify-between gap-3">
            <div className="relative w-72">
              <Search className="w-3.5 h-3.5 text-slate-400 absolute left-3 top-1/2 -translate-y-1/2" />
              <input
                value={libSearch}
                onChange={(e) => {
                  setLibSearch(e.target.value);
                  setLibPage(1);
                }}
                placeholder="搜索跨端用例标题或平台..."
                className="w-full rounded-lg border border-slate-200 bg-slate-50 pl-8 pr-3 py-1.5 text-xs focus:bg-white"
              />
            </div>
            <button
              type="button"
              disabled={selectedLibCaseIds.length === 0}
              onClick={() =>
                setBatchModal({
                  cases: standaloneDeviceCases
                    .filter((c) => selectedLibCaseIds.includes(c.id))
                    .map((c) => ({ id: c.id, title: c.title, platform: c.platform })),
                })
              }
              className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-40"
            >
              <Play className="w-3.5 h-3.5" />
              用已选 {selectedLibCaseIds.length} 条用例启动 Agent 多设备测试
            </button>
          </div>
          <div className="divide-y divide-slate-100">
            {pagedLibCases.map((tc) => {
              const checked = selectedLibCaseIds.includes(tc.id);
              const steps = summarizeSteps(tc.steps_spec);
              return (
                <div
                  key={tc.id}
                  className="p-4 flex flex-wrap items-center justify-between gap-3 hover:bg-slate-50/70"
                >
                  <label className="flex items-start gap-3 min-w-0 flex-1 cursor-pointer">
                    <input
                      type="checkbox"
                      checked={checked}
                      onChange={(e) =>
                        setSelectedLibCaseIds((prev) =>
                          e.target.checked ? [...prev, tc.id] : prev.filter((id) => id !== tc.id),
                        )
                      }
                      className="mt-1"
                    />
                    <div className="min-w-0 space-y-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <ListChecks className="w-4 h-4 text-indigo-600 shrink-0" />
                        <span className="text-sm font-semibold text-slate-900">{tc.title}</span>
                        <span className="rounded-full border border-blue-200 bg-blue-50 px-2 py-0.5 text-[11px] text-blue-700">
                          {tc.platform}
                        </span>
                        <span className="text-[11px] text-slate-400">
                          共 {steps.length} 步 · 更新于 {formatDateTime(tc.updated_at)}
                        </span>
                      </div>
                      {tc.preconditions && (
                        <div className="text-xs text-slate-500 line-clamp-1">
                          前置条件：{tc.preconditions}
                        </div>
                      )}
                    </div>
                  </label>
                  <div className="flex items-center gap-2 shrink-0">
                    <button
                      type="button"
                      onClick={() =>
                        setPreviewCase({
                          title: tc.title,
                          platform: tc.platform,
                          preconditions: tc.preconditions,
                          stepsSpec: tc.steps_spec,
                        })
                      }
                      className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
                    >
                      <Eye className="w-3.5 h-3.5" />
                      预览步骤
                    </button>
                    <button
                      type="button"
                      onClick={() =>
                        setBatchModal({
                          cases: [{ id: tc.id, title: tc.title, platform: tc.platform }],
                        })
                      }
                      className="inline-flex items-center gap-1 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700"
                    >
                      <Play className="w-3.5 h-3.5" />
                      选设备运行
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
          <div className="px-4 py-3 border-t border-slate-100 bg-slate-50/50 flex items-center justify-between text-xs text-slate-600">
            <div>
              共 {standaloneDeviceCases.length} 条用例 · 第 {Math.min(libPage, libTotalPages)} /{" "}
              {libTotalPages} 页
            </div>
            <div className="flex items-center gap-2">
              <button
                type="button"
                disabled={libPage <= 1}
                onClick={() => setLibPage((p) => Math.max(1, p - 1))}
                className="rounded border border-slate-200 bg-white px-2.5 py-1 disabled:opacity-40"
              >
                上一页
              </button>
              <button
                type="button"
                disabled={libPage >= libTotalPages}
                onClick={() => setLibPage((p) => Math.min(libTotalPages, p + 1))}
                className="rounded border border-slate-200 bg-white px-2.5 py-1 disabled:opacity-40"
              >
                下一页
              </button>
            </div>
          </div>
        </div>
      ) : (
        /* ===================== TOP TAB 3: 项目加密测试账号凭据库 ===================== */
        <div className="grid grid-cols-1 lg:grid-cols-12 gap-5">
          <form
            onSubmit={handleCreateCredential}
            className="lg:col-span-5 rounded-xl border border-indigo-200 bg-white p-5 space-y-3.5 text-xs"
          >
            <div>
              <h3 className="text-sm font-semibold text-slate-900 flex items-center gap-1.5">
                <KeyRound className="w-4 h-4 text-indigo-600" />
                新增加密测试账号凭据
              </h3>
              <p className="text-[11px] text-slate-500 mt-1">
                用于告知自动化测试 Agent 被测系统所需的测试账号与密码。密码采用 AES-256-GCM 加密存库，绝不进入大模型提示词、日志或前端态。
              </p>
            </div>
            <label className="block space-y-1">
              <span className="font-medium text-slate-700">账号标签</span>
              <input
                required
                value={credLabel}
                onChange={(e) => setCredLabel(e.target.value)}
                placeholder="例如：哔哩哔哩测试号 / 订单风控普通用户"
                className="w-full rounded-lg border border-slate-300 px-3 py-2"
              />
            </label>
            <label className="block space-y-1">
              <span className="font-medium text-slate-700">适用目标应用 / 域名</span>
              <input
                value={credTarget}
                onChange={(e) => setCredTarget(e.target.value)}
                placeholder="例如：https://staging.example.com"
                className="w-full rounded-lg border border-slate-300 px-3 py-2"
              />
            </label>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
              <label className="block space-y-1">
                <span className="font-medium text-slate-700">用户名 / 手机号 / 邮箱</span>
                <input
                  required
                  value={credUser}
                  onChange={(e) => setCredUser(e.target.value)}
                  className="w-full rounded-lg border border-slate-300 px-3 py-2"
                />
              </label>
              <label className="block space-y-1">
                <span className="font-medium text-slate-700">密码（仅密文存储）</span>
                <input
                  required
                  type="password"
                  value={credPass}
                  onChange={(e) => setCredPass(e.target.value)}
                  className="w-full rounded-lg border border-slate-300 px-3 py-2"
                />
              </label>
            </div>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
              <label className="block space-y-1">
                <span className="font-medium text-slate-700">可见范围</span>
                <select
                  value={credScope}
                  onChange={(e) => setCredScope(e.target.value as "private" | "project")}
                  className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2"
                >
                  <option value="private">仅本人可用</option>
                  <option value="project">项目内成员共享</option>
                </select>
              </label>
              <label className="block space-y-1">
                <span className="font-medium text-slate-700">用途备注</span>
                <input
                  value={credNotes}
                  onChange={(e) => setCredNotes(e.target.value)}
                  placeholder="如：风控低风险账号"
                  className="w-full rounded-lg border border-slate-300 px-3 py-2"
                />
              </label>
            </div>
            <button
              type="submit"
              disabled={savingCred}
              className="w-full rounded-lg bg-indigo-600 px-4 py-2 text-xs font-medium text-white hover:bg-indigo-700 disabled:opacity-50"
            >
              {savingCred ? "加密保存中..." : "保存加密测试账号"}
            </button>
          </form>

          <div className="lg:col-span-7 rounded-xl border border-slate-200 bg-white overflow-hidden">
            <div className="px-4 py-3 border-b border-slate-100 text-xs font-semibold text-slate-700">
              已保存的加密测试账号（{credentials.length}）
            </div>
            {credentials.length === 0 ? (
              <div className="p-8 text-center text-xs text-slate-500">
                暂无测试账号凭据。新增后，在「发起 Agent 多设备测试」弹窗中勾选即可安全代填。
              </div>
            ) : (
              <div className="divide-y divide-slate-100">
                {credentials.map((c) => (
                  <div
                    key={c.id}
                    className="p-4 flex items-center justify-between gap-3 text-xs"
                  >
                    <div className="space-y-1 min-w-0">
                      <div className="flex items-center gap-2">
                        <span className="font-semibold text-slate-900">{c.label}</span>
                        <span
                          className={`rounded-full border px-2 py-0.5 text-[10px] ${badgeClass(
                            c.visibility_scope === "project" ? "blue" : "neutral",
                          )}`}
                        >
                          {c.visibility_scope === "project" ? "项目共享" : "仅本人"}
                        </span>
                      </div>
                      <div className="text-slate-600">
                        用户名：<span className="font-mono">{c.username}</span> · 密码：
                        <span className="font-mono">{c.masked_password}</span>
                        {c.target_scope ? ` · 适用：${c.target_scope}` : ""}
                      </div>
                      <div className="text-[11px] text-slate-400">
                        云端安全占位符：
                        <code className="rounded bg-slate-100 px-1 text-slate-600">
                          {`{{CRED:${c.id}:username}}`}
                        </code>{" "}
                        /{" "}
                        <code className="rounded bg-slate-100 px-1 text-slate-600">
                          {`{{CRED:${c.id}:password}}`}
                        </code>
                      </div>
                    </div>
                    <button
                      type="button"
                      onClick={() => void handleDeleteCredential(c.id)}
                      className="rounded-lg border border-rose-200 bg-rose-50 p-1.5 text-rose-700 hover:bg-rose-100"
                      title="删除凭据"
                    >
                      <Trash2 className="w-3.5 h-3.5" />
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>
        </div>
      )}

      {/* 用例步骤预览侧滑抽屉 */}
      {previewCase && (
        <div
          className="fixed inset-0 z-50 bg-slate-900/40 flex justify-end"
          onClick={() => setPreviewCase(null)}
        >
          <div
            className="w-full max-w-xl bg-white h-full shadow-2xl border-l border-slate-200 flex flex-col"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="px-6 py-4 border-b border-slate-100 flex items-start justify-between gap-3">
              <div>
                <div className="text-xs font-medium text-blue-600">测试用例详情与飞书映射预览</div>
                <h3 className="text-base font-semibold text-slate-900 mt-0.5">
                  {previewCase.title}
                </h3>
              </div>
              <button
                type="button"
                onClick={() => setPreviewCase(null)}
                className="rounded-lg border border-slate-200 p-1.5 text-slate-500 hover:bg-slate-50"
              >
                <X className="w-4 h-4" />
              </button>
            </div>
            <div className="flex-1 overflow-y-auto p-6 space-y-4 text-xs">
              <div className="flex flex-wrap items-center gap-2">
                {previewCase.platform && (
                  <span className="rounded-full border border-blue-200 bg-blue-50 px-2.5 py-0.5 text-blue-700">
                    平台：{previewCase.platform}
                  </span>
                )}
                {previewCase.acceptanceId && (
                  <span className="rounded-full border border-amber-200 bg-amber-50 px-2.5 py-0.5 font-mono text-amber-800">
                    {previewCase.acceptanceId}
                  </span>
                )}
                {previewCase.modulePath && (
                  <span className="rounded-full border border-purple-200 bg-purple-50 px-2.5 py-0.5 text-purple-800">
                    模块：{previewCase.modulePath}
                  </span>
                )}
              </div>
              {previewCase.feishuUrl && (
                <div className="rounded-lg border border-blue-200 bg-blue-50/50 p-3 space-y-1">
                  <div className="font-medium text-slate-700">飞书多维表格记录链接</div>
                  <a
                    href={previewCase.feishuUrl}
                    target="_blank"
                    rel="noreferrer"
                    className="inline-flex items-center gap-1 font-mono text-blue-600 hover:underline break-all"
                  >
                    {previewCase.feishuUrl}
                    <ExternalLink className="w-3 h-3 shrink-0" />
                  </a>
                </div>
              )}
              {previewCase.preconditions && (
                <div className="rounded-lg border border-slate-200 bg-slate-50 p-3 space-y-1">
                  <div className="font-semibold text-slate-800">前置条件</div>
                  <p className="text-slate-700 leading-relaxed">{previewCase.preconditions}</p>
                </div>
              )}
              <div className="space-y-2">
                <div className="font-semibold text-slate-800">详细操作步骤与断言标准</div>
                {summarizeSteps(previewCase.stepsSpec).map((line, idx) => (
                  <div
                    key={idx}
                    className="rounded-lg border border-slate-200 bg-white px-3.5 py-2.5 text-slate-800"
                  >
                    {line}
                  </div>
                ))}
              </div>
            </div>
          </div>
        </div>
      )}

      {/* 多设备 Agent 批量执行 */}
      {batchModal && (
        <AgentBatchRunModal
          api={api}
          projectId={projectId}
          prdDocumentId={batchModal.prdDocumentId}
          cases={batchModal.cases}
          onClose={() => setBatchModal(null)}
          onDispatched={(res) => {
            setNotice(
              `已提交 ${res.started.length} 个云端 Agent 设备测试任务，请前往「测试运行与报告」查看排队、执行进度与实拍证据。`,
            );
          }}
        />
      )}
    </div>
  );
}
