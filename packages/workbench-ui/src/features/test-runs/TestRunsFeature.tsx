import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import {
  Play,
  Pause,
  Square,
  RefreshCw,
  Plus,
  Image as ImageIcon,
  Lock,
  Users,
  Wifi,
  WifiOff,
  AlertTriangle,
  CheckCircle2,
  XCircle,
  Bot,
  FileCheck2,
  FileText,
  ZoomIn,
  X,
  Globe,
  Search,
  ChevronRight,
  ChevronLeft,
  ArrowLeft,
  ExternalLink,
  Layers,
  ListChecks,
  Clock,
  FolderOpen,
  Download,
  UserCheck,
  KeyRound,
  Code2,
  Cpu,
  Bell,
} from "lucide-react";
import { ApiClientError, generateIdempotencyKey, type WorkbenchApiClient } from "../../lib/apiClient";
import {
  badgeClass,
  formatDateTime,
  formatReasonCode,
  formatRunStatus,
} from "../../lib/labels";
import { subscribeRunProgressStream } from "../../lib/sseClient";
import type {
  ActiveStep,
  DeviceAgentRun,
  DeviceTestCaseItem,
  FrozenItemReport,
  MyPermissions,
  PrdDocumentSummary,
  ReviewedCaseListItem,
  RunReport,
  RunSummary,
} from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";
import { DeviceDiagnosisPanel } from "./DeviceDiagnosisPanel";
import { WasmAssertionPanel } from "./WasmAssertionPanel";

interface TestRunsFeatureProps {
  api: WorkbenchApiClient;
  projectId: string;
  permissions: MyPermissions | null;
  currentUserId: string;
}

type StreamState = "idle" | "connected" | "reconnecting" | "revoked";
type TopViewMode = "hierarchy" | "web";
type ItemFilter = "all" | "passed" | "failed";
type ReqOutcomeFilter = "all" | "passed" | "failed" | "untested";
type CaseOutcomeFilter = "all" | "passed" | "failed" | "untested";

const STANDALONE_REQ_ID = "__standalone_cases__";

interface HierarchyCaseNode {
  caseKey: string;
  testCaseId: string | null;
  title: string;
  acceptanceId: string | null;
  platform: string;
  modulePath: string | null;
  reviewStatus: string | null;
  feishuRecordUrl: string | null;
  preconditions: string | null;
  stepsSpec: unknown;
  runs: DeviceAgentRun[];
  latestRun: DeviceAgentRun | null;
  passedCount: number;
  partialCount: number;
  failedCount: number;
  runningCount: number;
}

interface HierarchyRequirementNode {
  id: string;
  isStandalone: boolean;
  title: string;
  status: string;
  sourceRevision: string | null;
  feishuDocUrl: string | null;
  updatedAt: string;
  cases: HierarchyCaseNode[];
  totalCases: number;
  testedCases: number;
  totalRuns: number;
  passedRuns: number;
  partialRuns: number;
  failedRuns: number;
  runningRuns: number;
  latestRunAt: string | null;
}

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
    if (typeof rec.goal === "string") return [rec.goal];
  }
  return [];
}

function describeFrozenSteps(steps: unknown): {
  targetUrl?: string;
  assertion?: string;
  lines: string[];
} {
  if (!steps) return { lines: [] };
  if (typeof steps === "object" && !Array.isArray(steps)) {
    const rec = steps as Record<string, unknown>;
    const targetUrl = typeof rec.target_url === "string" ? rec.target_url : undefined;
    const assertion = typeof rec.assertion === "string" ? rec.assertion : undefined;
    const lines: string[] = [];
    if (Array.isArray(rec.steps)) {
      for (const s of rec.steps) {
        lines.push(typeof s === "string" ? s : JSON.stringify(s));
      }
    }
    return { targetUrl, assertion, lines };
  }
  if (Array.isArray(steps)) {
    return {
      lines: steps.map((s) => (typeof s === "string" ? s : JSON.stringify(s))),
    };
  }
  return { lines: [String(steps)] };
}

function outcomeBadge(item: FrozenItemReport): {
  label: string;
  tone: "emerald" | "rose" | "amber" | "neutral";
} {
  const st = item.latest_outcome ?? item.state;
  if (st === "passed") return { label: "通过", tone: "emerald" };
  if (st === "failed") return { label: "失败", tone: "rose" };
  if (st === "unknown") return { label: "待核对", tone: "amber" };
  if (st === "running") return { label: "执行中", tone: "amber" };
  return { label: st || "未执行", tone: "neutral" };
}

function failureCategoryLabel(category?: string | null): string | null {
  switch (category) {
    case "script_issue":
      return "用例脚本问题";
    case "product_defect":
      return "产品缺陷";
    case "environment_failure":
      return "环境故障";
    case "unknown":
      return "待判定";
    default:
      return null;
  }
}

function classifyAgentRunOutcome(run: DeviceAgentRun): {
  kind: "passed" | "partial" | "running" | "failed";
  label: string;
  detailLabel: string;
  tone: "emerald" | "amber" | "blue" | "rose";
} {
  if (run.status === "running") {
    return { kind: "running", label: "运行中", detailLabel: "执行中", tone: "blue" };
  }
  if (run.status === "queued") {
    return { kind: "running", label: "排队中", detailLabel: "等待设备空闲及洗消", tone: "blue" };
  }
  if (run.status === "needs_reconciliation") {
    return { kind: "partial", label: "待核对", detailLabel: "动作结果未知，未自动重试", tone: "amber" };
  }
  if (run.status === "failed" || run.status === "circuit_broken") {
    return { kind: "failed", label: "执行失败", detailLabel: "运行失败，未形成验收结论", tone: "rose" };
  }
  if (run.status === "cancelled") {
    return { kind: "partial", label: "已取消", detailLabel: "运行已取消", tone: "amber" };
  }
  if (run.acceptance_outcome === "failed") {
    return { kind: "failed", label: "未通过", detailLabel: "验收未通过", tone: "rose" };
  }
  if (run.acceptance_outcome !== "passed" || run.status !== "completed") {
    return {
      kind: "partial",
      label: "未判定",
      detailLabel: "缺少可核验的终态结论或证据",
      tone: "amber",
    };
  }
  return { kind: "passed", label: "通过", detailLabel: "验收通过", tone: "emerald" };
}

function formatPlatformLabel(platform: string): string {
  switch (platform) {
    case "android":
      return "Android 真机";
    case "harmony":
      return "HarmonyOS 真机";
    case "ios":
      return "iOS 真机";
    case "desktop_macos":
      return "macOS 宿主机";
    case "desktop_windows":
      return "Windows 宿主机";
    case "web":
      return "Web 浏览器";
    default:
      return platform || "跨端";
  }
}

function buildCaseNodeFromRuns(
  meta: {
    caseKey: string;
    testCaseId: string | null;
    title: string;
    acceptanceId: string | null;
    platform: string;
    modulePath: string | null;
    reviewStatus: string | null;
    feishuRecordUrl: string | null;
    preconditions: string | null;
    stepsSpec: unknown;
  },
  runs: DeviceAgentRun[],
): HierarchyCaseNode {
  const sorted = [...runs].sort(
    (a, b) => new Date(b.started_at).getTime() - new Date(a.started_at).getTime(),
  );
  let passedCount = 0;
  let partialCount = 0;
  let failedCount = 0;
  let runningCount = 0;
  for (const r of sorted) {
    const k = classifyAgentRunOutcome(r).kind;
    if (k === "passed") passedCount += 1;
    else if (k === "partial") partialCount += 1;
    else if (k === "running") runningCount += 1;
    else failedCount += 1;
  }
  return {
    ...meta,
    runs: sorted,
    latestRun: sorted[0] ?? null,
    passedCount,
    partialCount,
    failedCount,
    runningCount,
  };
}

function finalizeRequirementNode(
  base: {
    id: string;
    isStandalone: boolean;
    title: string;
    status: string;
    sourceRevision: string | null;
    feishuDocUrl: string | null;
    updatedAt: string;
  },
  cases: HierarchyCaseNode[],
): HierarchyRequirementNode {
  let totalRuns = 0;
  let passedRuns = 0;
  let partialRuns = 0;
  let failedRuns = 0;
  let runningRuns = 0;
  let testedCases = 0;
  let latestRunAt: string | null = null;

  for (const c of cases) {
    if (c.runs.length > 0) testedCases += 1;
    totalRuns += c.runs.length;
    passedRuns += c.passedCount;
    partialRuns += c.partialCount;
    failedRuns += c.failedCount;
    runningRuns += c.runningCount;
    if (c.latestRun) {
      if (
        !latestRunAt ||
        new Date(c.latestRun.started_at).getTime() > new Date(latestRunAt).getTime()
      ) {
        latestRunAt = c.latestRun.started_at;
      }
    }
  }

  return {
    ...base,
    cases,
    totalCases: cases.length,
    testedCases,
    totalRuns,
    passedRuns,
    partialRuns,
    failedRuns,
    runningRuns,
    latestRunAt,
  };
}

export function TestRunsFeature({ api, projectId, permissions, currentUserId }: TestRunsFeatureProps) {
  const adapter = usePlatformAdapter();
  const [topView, setTopView] = useState<TopViewMode>("hierarchy");

  // --- Hierarchy Data Sources: Requirements -> Cases -> Agent Runs ---
  const [prds, setPrds] = useState<PrdDocumentSummary[]>([]);
  const [deviceCases, setDeviceCases] = useState<DeviceTestCaseItem[]>([]);
  const [agentRuns, setAgentRuns] = useState<DeviceAgentRun[]>([]);
  const [loadingHierarchy, setLoadingHierarchy] = useState(true);

  // Level-1: Requirements list search, filter & pagination
  const [reqSearch, setReqSearch] = useState("");
  const [reqFilter, setReqFilter] = useState<ReqOutcomeFilter>("all");
  const [reqPage, setReqPage] = useState(1);
  const [reqPageSize, setReqPageSize] = useState(6);

  // Level-2: Selected requirement -> Cases list search, filter & pagination
  const [selectedReqId, setSelectedReqId] = useState<string | null>(null);
  const [caseSearch, setCaseSearch] = useState("");
  const [caseFilter, setCaseFilter] = useState<CaseOutcomeFilter>("all");
  const [casePage, setCasePage] = useState(1);
  const [casePageSize, setCasePageSize] = useState(8);

  // Level-3: Selected case -> Reports list & active report detail
  const [selectedCaseKey, setSelectedCaseKey] = useState<string | null>(null);
  const [selectedAgentRunId, setSelectedAgentRunId] = useState<string | null>(null);
  const [agentRunDetail, setAgentRunDetail] = useState<DeviceAgentRun | null>(null);
  const [loadingAgentDetail, setLoadingAgentDetail] = useState(false);
  const [agentStepFilter, setAgentStepFilter] = useState<ItemFilter>("all");
  const [agentArtUrls, setAgentArtUrls] = useState<Record<string, string>>({});
  const agentArtUrlsRef = useRef<Record<string, string>>({});
  const [downloadingProof, setDownloadingProof] = useState<string | null>(null);
  const [expandedIoSteps, setExpandedIoSteps] = useState<Record<string, boolean>>({});
  const [showAllStepIo, setShowAllStepIo] = useState(false);

  function triggerBlobDownload(blob: Blob, fileName: string) {
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = fileName;
    document.body.appendChild(a);
    a.click();
    a.remove();
    window.setTimeout(() => URL.revokeObjectURL(url), 5000);
  }

  async function handleExportEvidence(runId: string, format: "json" | "md") {
    const key = `export:${format}`;
    setDownloadingProof(key);
    try {
      const { blob, fileName } = await api.downloadDeviceAgentEvidenceExport(
        projectId,
        runId,
        format,
      );
      triggerBlobDownload(blob, fileName);
    } catch (err) {
      setListError(err instanceof ApiClientError ? err.message : "导出证明文件失败");
    } finally {
      setDownloadingProof(null);
    }
  }

  async function handleDownloadProofFile(runId: string, artifactId: string, fileName: string) {
    setDownloadingProof(artifactId);
    try {
      const blob = await api.downloadDeviceAgentArtifactBlob(projectId, runId, artifactId);
      triggerBlobDownload(blob, fileName || `${artifactId}.json`);
    } catch (err) {
      setListError(err instanceof ApiClientError ? err.message : "下载归档证明文件失败");
    } finally {
      setDownloadingProof(null);
    }
  }

  // --- Deterministic Web Regression Runs ---
  const [runs, setRuns] = useState<RunSummary[]>([]);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [selectedRunId, setSelectedRunId] = useState<string | null>(null);
  const [loadingList, setLoadingList] = useState(true);
  const [listError, setListError] = useState<string | null>(null);
  const [webItemFilter, setWebItemFilter] = useState<ItemFilter>("all");

  const [detailRun, setDetailRun] = useState<RunSummary | null>(null);
  const [detailEtag, setDetailEtag] = useState<string | null>(null);
  const [activeSteps, setActiveSteps] = useState<ActiveStep[]>([]);
  const [report, setReport] = useState<RunReport | null>(null);
  const [streamState, setStreamState] = useState<StreamState>("idle");
  const [detailError, setDetailError] = useState<string | null>(null);
  const [controlBusy, setControlBusy] = useState(false);

  const [evidenceUrls, setEvidenceUrls] = useState<Record<string, string>>({});
  const evidenceUrlsRef = useRef<Record<string, string>>({});

  // Lightbox image preview
  const [lightboxImg, setLightboxImg] = useState<{ src: string; caption: string } | null>(null);

  // Create Web run modal
  const [showCreate, setShowCreate] = useState(false);
  const [reviewedCases, setReviewedCases] = useState<ReviewedCaseListItem[]>([]);
  const [selectedCaseIds, setSelectedCaseIds] = useState<string[]>([]);
  const [runName, setRunName] = useState("Web 试点回归测试");
  const [envVersion, setEnvVersion] = useState("test-v1");
  const [maxDuration, setMaxDuration] = useState(3600);
  const [creating, setCreating] = useState(false);

  const canRun = permissions?.permissions.includes("test.run") ?? false;
  const canDownloadEvidence = permissions?.permissions.includes("test.evidence.download") ?? false;

  const clearEvidenceUrls = useCallback(() => {
    for (const url of Object.values(evidenceUrlsRef.current)) {
      URL.revokeObjectURL(url);
    }
    evidenceUrlsRef.current = {};
    setEvidenceUrls({});
  }, []);

  const clearAgentArtUrls = useCallback(() => {
    for (const url of Object.values(agentArtUrlsRef.current)) {
      URL.revokeObjectURL(url);
    }
    agentArtUrlsRef.current = {};
    setAgentArtUrls({});
  }, []);

  const loadHierarchySources = useCallback(
    async (signal?: AbortSignal) => {
      setLoadingHierarchy(true);
      try {
        const [prdList, caseList, runList] = await Promise.all([
          api.listPrdDocuments(projectId, signal).catch(() => [] as PrdDocumentSummary[]),
          api.listDeviceTestCases(projectId, signal).catch(() => [] as DeviceTestCaseItem[]),
          api.listDeviceAgentRuns(projectId, signal).catch(() => [] as DeviceAgentRun[]),
        ]);
        if (!signal?.aborted) {
          setPrds(prdList);
          setDeviceCases(caseList);
          setAgentRuns(runList);
        }
      } finally {
        if (!signal?.aborted) setLoadingHierarchy(false);
      }
    },
    [api, projectId],
  );

  const loadRuns = useCallback(
    async (cursor?: string | null, append = false, signal?: AbortSignal) => {
      setLoadingList(true);
      setListError(null);
      try {
        const res = await api.listTestRuns(projectId, cursor, 25, signal);
        if (!signal?.aborted) {
          setRuns((prev) => (append ? [...prev, ...res.items] : res.items));
          setNextCursor(res.next_cursor);
          if (!append) {
            setSelectedRunId((prev) =>
              prev && res.items.some((r) => r.test_run_id === prev)
                ? prev
                : (res.items[0]?.test_run_id ?? null),
            );
          }
        }
      } catch (err) {
        if (!signal?.aborted) {
          if (err instanceof ApiClientError && err.code === "CURSOR_STALE") {
            setListError("权限版本已变更，已为您重置列表游标，请重新加载。");
            setNextCursor(null);
          } else if (err instanceof ApiClientError && err.status === 404) {
            setListError("找不到或无权查看当前项目的测试运行");
          } else {
            setListError(err instanceof Error ? err.message : "加载测试列表失败");
          }
        }
      } finally {
        if (!signal?.aborted) {
          setLoadingList(false);
        }
      }
    },
    [api, projectId],
  );

  useEffect(() => {
    const controller = new AbortController();
    setPrds([]);
    setDeviceCases([]);
    setAgentRuns([]);
    setRuns([]);
    setSelectedReqId(null);
    setSelectedCaseKey(null);
    setSelectedAgentRunId(null);
    setAgentRunDetail(null);
    setSelectedRunId(null);
    setDetailRun(null);
    setReport(null);
    setReqPage(1);
    setCasePage(1);
    clearEvidenceUrls();
    clearAgentArtUrls();

    void Promise.all([
      loadHierarchySources(controller.signal),
      loadRuns(null, false, controller.signal),
    ]);
    return () => {
      controller.abort();
      clearEvidenceUrls();
      clearAgentArtUrls();
    };
  }, [projectId, loadHierarchySources, loadRuns, clearEvidenceUrls, clearAgentArtUrls]);

  // Build canonical 3-level tree: Requirement -> Test Cases -> Reports
  const requirementNodes = useMemo<HierarchyRequirementNode[]>(() => {
    const caseToPrdId = new Map<string, string>();
    for (const prd of prds) {
      for (const c of prd.cases) {
        caseToPrdId.set(c.test_case_id, prd.prd_document_id);
      }
    }
    for (const dc of deviceCases) {
      if (dc.prd_id) {
        caseToPrdId.set(dc.id, dc.prd_id);
      }
    }

    const runsByCaseId = new Map<string, DeviceAgentRun[]>();
    const prdOrphanRuns = new Map<string, DeviceAgentRun[]>();
    const adHocRuns: DeviceAgentRun[] = [];

    for (const run of agentRuns) {
      const cid = run.test_case_id ?? null;
      const inferredPrdId = run.prd_document_id ?? (cid ? (caseToPrdId.get(cid) ?? null) : null);

      if (cid) {
        const list = runsByCaseId.get(cid) ?? [];
        list.push(run);
        runsByCaseId.set(cid, list);
      } else if (inferredPrdId) {
        const list = prdOrphanRuns.get(inferredPrdId) ?? [];
        list.push(run);
        prdOrphanRuns.set(inferredPrdId, list);
      } else {
        adHocRuns.push(run);
      }
    }

    const deviceCaseMap = new Map<string, DeviceTestCaseItem>();
    for (const dc of deviceCases) {
      deviceCaseMap.set(dc.id, dc);
    }

    const claimedCaseIds = new Set<string>();
    const nodes: HierarchyRequirementNode[] = [];

    // 1) Each visible PRD requirement
    for (const prd of prds) {
      const caseNodes: HierarchyCaseNode[] = [];
      const seenInPrd = new Set<string>();

      for (const c of prd.cases) {
        seenInPrd.add(c.test_case_id);
        claimedCaseIds.add(c.test_case_id);
        const dc = deviceCaseMap.get(c.test_case_id);
        const matchedRuns = runsByCaseId.get(c.test_case_id) ?? [];
        caseNodes.push(
          buildCaseNodeFromRuns(
            {
              caseKey: `case:${c.test_case_id}`,
              testCaseId: c.test_case_id,
              title: c.title,
              acceptanceId: c.acceptance_id ?? null,
              platform: c.platform ?? dc?.platform ?? "web",
              modulePath: c.module_path ?? null,
              reviewStatus: c.review_status,
              feishuRecordUrl: c.feishu_record_url ?? null,
              preconditions: c.preconditions ?? dc?.preconditions ?? null,
              stepsSpec: c.steps_spec ?? dc?.steps_spec ?? null,
            },
            matchedRuns,
          ),
        );
      }

      // Include historical runs whose prd_document_id matches this PRD but test_case_id was replaced on re-split
      const legacyCaseBuckets = new Map<string, { title: string; runs: DeviceAgentRun[] }>();
      for (const run of agentRuns) {
        if (run.prd_document_id !== prd.prd_document_id) continue;
        if (run.test_case_id && seenInPrd.has(run.test_case_id)) continue;
        if (run.test_case_id) {
          claimedCaseIds.add(run.test_case_id);
          const prev = legacyCaseBuckets.get(run.test_case_id) ?? {
            title: run.test_case_title ?? `历史用例 ${run.test_case_id}`,
            runs: [],
          };
          prev.runs.push(run);
          legacyCaseBuckets.set(run.test_case_id, prev);
        }
      }
      for (const [legacyId, bucket] of legacyCaseBuckets.entries()) {
        caseNodes.push(
          buildCaseNodeFromRuns(
            {
              caseKey: `legacy:${prd.prd_document_id}:${legacyId}`,
              testCaseId: legacyId,
              title: `${bucket.title}（历史修订）`,
              acceptanceId: null,
              platform: "web",
              modulePath: "历史拆分修订",
              reviewStatus: "archived",
              feishuRecordUrl: null,
              preconditions: null,
              stepsSpec: null,
            },
            bucket.runs,
          ),
        );
      }

      const orphans = prdOrphanRuns.get(prd.prd_document_id) ?? [];
      if (orphans.length > 0) {
        caseNodes.push(
          buildCaseNodeFromRuns(
            {
              caseKey: `prd_adhoc:${prd.prd_document_id}`,
              testCaseId: null,
              title: "需求级自由实测记录（未绑定单条用例）",
              acceptanceId: null,
              platform: "web",
              modulePath: null,
              reviewStatus: null,
              feishuRecordUrl: null,
              preconditions: null,
              stepsSpec: null,
            },
            orphans,
          ),
        );
      }

      // Sort cases: ones with reports first, then by acceptance_id/title
      caseNodes.sort((a, b) => {
        if (b.runs.length !== a.runs.length) return b.runs.length - a.runs.length;
        return (a.acceptanceId ?? a.title).localeCompare(b.acceptanceId ?? b.title, "zh-CN");
      });

      nodes.push(
        finalizeRequirementNode(
          {
            id: prd.prd_document_id,
            isStandalone: false,
            title: prd.title,
            status: prd.status,
            sourceRevision: prd.source_revision,
            feishuDocUrl: buildFeishuDocLink(prd),
            updatedAt: prd.updated_at,
          },
          caseNodes,
        ),
      );
    }

    // 2) Standalone test cases (not linked to any PRD) + ad-hoc runs
    const standaloneCases: HierarchyCaseNode[] = [];
    for (const dc of deviceCases) {
      if (claimedCaseIds.has(dc.id) || dc.prd_id) continue;
      claimedCaseIds.add(dc.id);
      standaloneCases.push(
        buildCaseNodeFromRuns(
          {
            caseKey: `case:${dc.id}`,
            testCaseId: dc.id,
            title: dc.title,
            acceptanceId: null,
            platform: dc.platform,
            modulePath: dc.tags.length > 0 ? dc.tags.join(" / ") : "独立测试用例",
            reviewStatus: "active",
            feishuRecordUrl: null,
            preconditions: dc.preconditions,
            stepsSpec: dc.steps_spec,
          },
          runsByCaseId.get(dc.id) ?? [],
        ),
      );
    }

    // Runs referencing a test_case_id that wasn't in prds or deviceCases
    for (const [cid, rlist] of runsByCaseId.entries()) {
      if (claimedCaseIds.has(cid)) continue;
      const sample = rlist[0];
      standaloneCases.push(
        buildCaseNodeFromRuns(
          {
            caseKey: `case:${cid}`,
            testCaseId: cid,
            title: sample?.test_case_title ?? `用例 ${cid}`,
            acceptanceId: null,
            platform: "android",
            modulePath: "专项用例",
            reviewStatus: null,
            feishuRecordUrl: null,
            preconditions: null,
            stepsSpec: null,
          },
          rlist,
        ),
      );
    }

    if (adHocRuns.length > 0) {
      standaloneCases.push(
        buildCaseNodeFromRuns(
          {
            caseKey: "adhoc:direct",
            testCaseId: null,
            title: "云端 Agent 自由探索与专项验证（未关联用例）",
            acceptanceId: null,
            platform: "desktop_macos",
            modulePath: "自由实测",
            reviewStatus: null,
            feishuRecordUrl: null,
            preconditions: null,
            stepsSpec: null,
          },
          adHocRuns,
        ),
      );
    }

    standaloneCases.sort((a, b) => {
      const ta = a.latestRun ? new Date(a.latestRun.started_at).getTime() : 0;
      const tb = b.latestRun ? new Date(b.latestRun.started_at).getTime() : 0;
      if (tb !== ta) return tb - ta;
      return b.runs.length - a.runs.length;
    });

    if (standaloneCases.length > 0) {
      nodes.push(
        finalizeRequirementNode(
          {
            id: STANDALONE_REQ_ID,
            isStandalone: true,
            title: "独立测试用例与专项实测（未绑定需求）",
            status: "standalone",
            sourceRevision: null,
            feishuDocUrl: null,
            updatedAt: standaloneCases[0]?.latestRun?.started_at ?? new Date().toISOString(),
          },
          standaloneCases,
        ),
      );
    }

    return nodes;
  }, [prds, deviceCases, agentRuns]);

  // Level-1 filtering & pagination
  const filteredReqNodes = useMemo(() => {
    const kw = reqSearch.trim().toLowerCase();
    return requirementNodes.filter((req) => {
      if (reqFilter === "passed" && req.passedRuns === 0) return false;
      if (reqFilter === "failed" && req.failedRuns + req.partialRuns === 0) return false;
      if (reqFilter === "untested" && req.totalRuns > 0) return false;
      if (!kw) return true;
      if (req.title.toLowerCase().includes(kw)) return true;
      return req.cases.some(
        (c) =>
          c.title.toLowerCase().includes(kw) ||
          (c.acceptanceId ?? "").toLowerCase().includes(kw),
      );
    });
  }, [requirementNodes, reqSearch, reqFilter]);

  const reqTotalPages = Math.max(1, Math.ceil(filteredReqNodes.length / reqPageSize));
  const safeReqPage = Math.min(reqPage, reqTotalPages);
  const pagedReqNodes = useMemo(() => {
    const start = (safeReqPage - 1) * reqPageSize;
    return filteredReqNodes.slice(start, start + reqPageSize);
  }, [filteredReqNodes, safeReqPage, reqPageSize]);

  const activeReqNode = useMemo(
    () => (selectedReqId ? (requirementNodes.find((r) => r.id === selectedReqId) ?? null) : null),
    [requirementNodes, selectedReqId],
  );

  // Level-2 filtering & pagination
  const filteredCaseNodes = useMemo(() => {
    if (!activeReqNode) return [];
    const kw = caseSearch.trim().toLowerCase();
    return activeReqNode.cases.filter((c) => {
      if (caseFilter === "passed" && c.passedCount === 0) return false;
      if (caseFilter === "failed" && c.failedCount + c.partialCount === 0) return false;
      if (caseFilter === "untested" && c.runs.length > 0) return false;
      if (!kw) return true;
      return (
        c.title.toLowerCase().includes(kw) ||
        (c.acceptanceId ?? "").toLowerCase().includes(kw) ||
        (c.modulePath ?? "").toLowerCase().includes(kw) ||
        c.platform.toLowerCase().includes(kw)
      );
    });
  }, [activeReqNode, caseSearch, caseFilter]);

  const caseTotalPages = Math.max(1, Math.ceil(filteredCaseNodes.length / casePageSize));
  const safeCasePage = Math.min(casePage, caseTotalPages);
  const pagedCaseNodes = useMemo(() => {
    const start = (safeCasePage - 1) * casePageSize;
    return filteredCaseNodes.slice(start, start + casePageSize);
  }, [filteredCaseNodes, safeCasePage, casePageSize]);

  const activeCaseNode = useMemo(
    () =>
      activeReqNode && selectedCaseKey
        ? (activeReqNode.cases.find((c) => c.caseKey === selectedCaseKey) ?? null)
        : null,
    [activeReqNode, selectedCaseKey],
  );

  // Auto-select latest report when entering Level 3
  useEffect(() => {
    if (!activeCaseNode) {
      setSelectedAgentRunId(null);
      return;
    }
    setSelectedAgentRunId((prev) =>
      prev && activeCaseNode.runs.some((r) => r.id === prev)
        ? prev
        : (activeCaseNode.runs[0]?.id ?? null),
    );
    setAgentStepFilter("all");
  }, [activeCaseNode]);

  // Load selected Cloud Agent Run detail + auto-fetch its proof screenshots
  useEffect(() => {
    if (!selectedAgentRunId) {
      setAgentRunDetail(null);
      setLoadingAgentDetail(false);
      return;
    }
    const controller = new AbortController();
    let timer: number | undefined;
    clearAgentArtUrls();
    setLoadingAgentDetail(true);
    let keepPolling = true;
    async function refreshDetail(runId: string) {
      try {
        const detail = await api.getDeviceAgentRun(projectId, runId, controller.signal);
        if (controller.signal.aborted) return;
        setAgentRunDetail(detail);
        setLoadingAgentDetail(false);
        keepPolling = detail.status === "queued" || detail.status === "running";
        setAgentRuns((runs) => runs.map((run) =>
          run.id === detail.id && run.status !== detail.status ? detail : run,
        ));

        const artIds = new Set<string>();
        for (const st of detail.steps ?? []) {
          if (st.before_artifact_id) artIds.add(st.before_artifact_id);
          if (st.after_artifact_id) artIds.add(st.after_artifact_id);
        }
        await Promise.all(
          Array.from(artIds).filter((aid) => !agentArtUrlsRef.current[aid]).map(async (aid) => {
            try {
              const url = await api.fetchDeviceAgentArtifactBlobUrl(projectId, detail.id, aid);
              if (!controller.signal.aborted) {
                agentArtUrlsRef.current[aid] = url;
                setAgentArtUrls({ ...agentArtUrlsRef.current });
              } else {
                URL.revokeObjectURL(url);
              }
            } catch {
              // skip unavailable artifact
            }
          }),
        );
      } catch (error) {
        if (!controller.signal.aborted) {
          setLoadingAgentDetail(false);
          if (error instanceof ApiClientError && [401, 403, 404].includes(error.status)) {
            keepPolling = false;
            setAgentRunDetail(null);
          }
        }
      } finally {
        if (keepPolling && !controller.signal.aborted) {
          timer = window.setTimeout(() => void refreshDetail(runId), 1500);
        }
      }
    }
    void refreshDetail(selectedAgentRunId);
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [api, projectId, selectedAgentRunId, clearAgentArtUrls]);

  const [resyncNonce, setResyncNonce] = useState(0);

  const loadEvidenceBlobs = useCallback(
    (rep: RunReport, signal: AbortSignal) => {
      if (!canDownloadEvidence) return;
      const imgIds = new Set<string>();
      for (const ev of rep.evidence) {
        if (ev.content_type.startsWith("image/")) imgIds.add(ev.artifact_id);
      }
      for (const it of rep.items ?? []) {
        if (it.artifact_id) imgIds.add(it.artifact_id);
      }
      for (const aid of imgIds) {
        if (evidenceUrlsRef.current[aid]) continue;
        void api
          .fetchAuthorizedArtifactBlobUrl(projectId, aid, signal)
          .then((blobUrl) => {
            if (!signal.aborted) {
              evidenceUrlsRef.current[aid] = blobUrl;
              setEvidenceUrls({ ...evidenceUrlsRef.current });
            } else {
              URL.revokeObjectURL(blobUrl);
            }
          })
          .catch(() => undefined);
      }
    },
    [api, canDownloadEvidence, projectId],
  );

  useEffect(() => {
    if (topView !== "web" || !selectedRunId) {
      setDetailRun(null);
      setDetailEtag(null);
      setActiveSteps([]);
      setReport(null);
      setStreamState("idle");
      return;
    }

    const controller = new AbortController();
    let unsubscribeStream: (() => void) | null = null;
    clearEvidenceUrls();
    setDetailError(null);

    void (async () => {
      try {
        const [{ data: matrix, etag }, rep] = await Promise.all([
          api.getLiveMatrix(projectId, selectedRunId, controller.signal),
          api.getTestRunReport(projectId, selectedRunId, controller.signal),
        ]);
        if (controller.signal.aborted) return;
        setDetailRun(matrix.run);
        setDetailEtag(etag);
        setActiveSteps(matrix.active_steps);
        setReport(rep);

        loadEvidenceBlobs(rep, controller.signal);

        unsubscribeStream = subscribeRunProgressStream(
          adapter,
          projectId,
          selectedRunId,
          matrix.stream_cursor,
          {
            onConnected: () => setStreamState("connected"),
            onProgress: (frame) => {
              setDetailRun((prev) =>
                prev && frame.run.projection_version <= prev.projection_version
                  ? prev
                  : frame.run,
              );
              setActiveSteps(frame.active_steps);
              setRuns((prev) =>
                prev.map((r) => (r.test_run_id === frame.run.test_run_id ? frame.run : r)),
              );
              if (["completed", "failed", "cancelled", "timed_out"].includes(frame.run.status)) {
                void api
                  .getTestRunReport(projectId, frame.run.test_run_id, controller.signal)
                  .then((updatedReport) => {
                    if (!controller.signal.aborted) {
                      setReport(updatedReport);
                      loadEvidenceBlobs(updatedReport, controller.signal);
                    }
                  })
                  .catch(() => undefined);
              }
            },
            onResyncRequired: () => {
              setStreamState("reconnecting");
              setResyncNonce((n) => n + 1);
            },
            onAuthLost: () => {
              setStreamState("revoked");
              setDetailRun(null);
              setReport(null);
              clearEvidenceUrls();
              setDetailError("找不到或无权查看该测试运行（访问权限可能已变更）");
            },
            onDisconnected: () => setStreamState("reconnecting"),
          },
        );
      } catch (err) {
        if (!controller.signal.aborted) {
          setDetailRun(null);
          setReport(null);
          setDetailError(
            err instanceof ApiClientError && err.status === 404
              ? "找不到或无权查看该测试运行"
              : err instanceof Error
                ? err.message
                : "加载运行详情失败",
          );
        }
      }
    })();

    return () => {
      controller.abort();
      if (unsubscribeStream) unsubscribeStream();
    };
  }, [
    adapter,
    api,
    projectId,
    topView,
    selectedRunId,
    resyncNonce,
    clearEvidenceUrls,
    canDownloadEvidence,
    loadEvidenceBlobs,
  ]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setShowCreate(false);
        setLightboxImg(null);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  async function openCreateDrawer() {
    setShowCreate(true);
    setListError(null);
    try {
      const cases = await api.listReviewedCases(projectId);
      setReviewedCases(cases);
      setSelectedCaseIds(cases.map((c) => c.id));
    } catch (err) {
      setListError(err instanceof Error ? err.message : "加载已审阅用例失败");
    }
  }

  async function handleCreateRun(e: FormEvent) {
    e.preventDefault();
    if (selectedCaseIds.length === 0) {
      setListError("请至少勾选一条已审阅用例。");
      return;
    }
    setCreating(true);
    setListError(null);
    try {
      const idemKey = generateIdempotencyKey("ui-create-run");
      const { data } = await api.createTestRun(
        projectId,
        {
          name: runName,
          case_ids: selectedCaseIds,
          environment_version: envVersion,
          max_duration_seconds: maxDuration,
        },
        idemKey,
      );
      setShowCreate(false);
      setTopView("web");
      await loadRuns(null, false);
      setSelectedRunId(data.test_run_id);
    } catch (err) {
      setListError(err instanceof ApiClientError ? err.message : "发起测试运行失败");
    } finally {
      setCreating(false);
    }
  }

  async function handleControl(action: "pause" | "resume" | "cancel") {
    if (!detailRun || !detailEtag) return;
    if (
      action === "cancel" &&
      !window.confirm(
        "确认取消当前测试运行？取消会停止下发新步骤并进入资源收尾，但已发出的外部动作无法回滚且可能已经生效。",
      )
    ) {
      return;
    }
    setControlBusy(true);
    setDetailError(null);
    try {
      const idemKey = generateIdempotencyKey(`ui-${action}`);
      const { etag } = await api.controlTestRun(
        projectId,
        detailRun.test_run_id,
        action,
        detailEtag,
        idemKey,
      );
      if (etag) setDetailEtag(etag);
      setResyncNonce((n) => n + 1);
      await loadRuns(null, false);
    } catch (err) {
      if (err instanceof ApiClientError && err.status === 412) {
        setDetailError("运行控制状态已更新，正在重新同步最新快照...");
        setResyncNonce((n) => n + 1);
      } else {
        setDetailError(err instanceof ApiClientError ? err.message : "操作失败");
      }
    } finally {
      setControlBusy(false);
    }
  }

  function enterRequirement(reqId: string) {
    setSelectedReqId(reqId);
    setSelectedCaseKey(null);
    setSelectedAgentRunId(null);
    setCaseSearch("");
    setCaseFilter("all");
    setCasePage(1);
  }

  function enterCase(caseKey: string) {
    setSelectedCaseKey(caseKey);
    setAgentStepFilter("all");
  }

  const canPauseAction =
    detailRun !== null &&
    detailRun.allowed_actions.includes("test.run.pause") &&
    (detailRun.status === "queued" || detailRun.status === "running");
  const canResumeAction =
    detailRun !== null &&
    detailRun.allowed_actions.includes("test.run.resume") &&
    detailRun.status === "paused_manual";
  const canCancelAction =
    detailRun !== null &&
    detailRun.allowed_actions.includes("test.run.cancel") &&
    !["completed", "failed", "cancelled", "timed_out", "stopping"].includes(detailRun.status);

  const webItems = report?.items ?? [];
  const webPassedItems = webItems.filter((i) => (i.latest_outcome ?? i.state) === "passed");
  const webFailedItems = webItems.filter((i) => (i.latest_outcome ?? i.state) !== "passed");
  const filteredWebItems =
    webItemFilter === "passed"
      ? webPassedItems
      : webItemFilter === "failed"
        ? webFailedItems
        : webItems;

  const agentSteps = agentRunDetail?.steps ?? [];
  const agentOkSteps = agentSteps.filter((s) => s.receipt_ok && s.action_type !== "assert_fail");
  const agentFailSteps = agentSteps.filter((s) => !s.receipt_ok || s.action_type === "assert_fail");
  const filteredAgentSteps =
    agentStepFilter === "passed"
      ? agentOkSteps
      : agentStepFilter === "failed"
        ? agentFailSteps
        : agentSteps;

  const totalAgentPassed = agentRuns.filter((r) => classifyAgentRunOutcome(r).kind === "passed").length;
  const totalAgentFailed = agentRuns.filter((r) => {
    const k = classifyAgentRunOutcome(r).kind;
    return k === "failed" || k === "partial";
  }).length;

  return (
    <div className="space-y-5">
      {/* 顶部标题与全局操作 */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-xl font-semibold text-slate-900">测试运行与报告中心</h2>
          <p className="text-sm text-slate-500 mt-0.5">
            按「需求 → 测试用例 → 测试用例报告」三级结构逐层钻取，查看业务内容、成败明细与实拍证明截图。
          </p>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => {
              void loadHierarchySources();
              void loadRuns(null, false);
            }}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-2 text-sm text-slate-700 hover:bg-slate-50"
          >
            <RefreshCw className="w-4 h-4" />
            刷新
          </button>
          {canRun && (
            <button
              type="button"
              onClick={() => void openCreateDrawer()}
              className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-2 text-sm font-medium text-white hover:bg-blue-700"
            >
              <Plus className="w-4 h-4" />
              发起 Web 回归运行
            </button>
          )}
        </div>
      </div>

      {canRun && <WasmAssertionPanel key={`${currentUserId}:${projectId}`} api={api} projectId={projectId} />}

      {/* 顶层模式切换 Tab */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-slate-200 pb-3">
        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={() => setTopView("hierarchy")}
            className={`inline-flex items-center gap-2 rounded-lg px-3.5 py-2 text-xs font-semibold transition ${
              topView === "hierarchy"
                ? "bg-blue-600 text-white shadow-xs"
                : "bg-white border border-slate-200 text-slate-700 hover:bg-slate-50"
            }`}
          >
            <Layers className="w-4 h-4" />
            需求 → 用例 → 实测报告（{requirementNodes.length} 组 · {agentRuns.length} 份报告）
          </button>
          <button
            type="button"
            onClick={() => setTopView("web")}
            className={`inline-flex items-center gap-2 rounded-lg px-3.5 py-2 text-xs font-semibold transition ${
              topView === "web"
                ? "bg-blue-600 text-white shadow-xs"
                : "bg-white border border-slate-200 text-slate-700 hover:bg-slate-50"
            }`}
          >
            <Globe className="w-4 h-4" />
            确定性 Web 回归流水线（{runs.length}）
          </button>
        </div>

        {topView === "hierarchy" && (
          <div className="flex items-center gap-3 text-xs text-slate-500">
            <span>
              需求数：<strong className="text-slate-800">{prds.length}</strong>
            </span>
            <span>
              通过报告：<strong className="text-emerald-700">{totalAgentPassed}</strong>
            </span>
            <span>
              未通过／未判定：<strong className="text-rose-700">{totalAgentFailed}</strong>
            </span>
          </div>
        )}
      </div>

      {listError && (
        <div
          role="alert"
          className="rounded-lg border border-rose-200 bg-rose-50 px-4 py-3 text-sm text-rose-700"
        >
          {listError}
        </div>
      )}

      {/* 发起 Web 回归运行抽屉表单 */}
      {showCreate && (
        <form
          onSubmit={handleCreateRun}
          className="rounded-xl border border-blue-200 bg-blue-50/40 p-5 space-y-4"
        >
          <div className="flex items-center justify-between">
            <div>
              <h3 className="text-sm font-semibold text-slate-900">发起 Web 自动化测试运行</h3>
              <p className="text-xs text-slate-500 mt-0.5">
                本次运行默认归属本人私有，仅冻结已审阅用例清单并按确定性断言执行。
              </p>
            </div>
            <button
              type="button"
              onClick={() => setShowCreate(false)}
              className="text-xs text-slate-500 hover:text-slate-800"
            >
              关闭 (Esc)
            </button>
          </div>
          <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
            <div>
              <label htmlFor="run-name" className="block text-xs font-medium text-slate-700 mb-1">
                运行名称
              </label>
              <input
                id="run-name"
                required
                value={runName}
                onChange={(e) => setRunName(e.target.value)}
                className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
              />
            </div>
            <div>
              <label htmlFor="run-env" className="block text-xs font-medium text-slate-700 mb-1">
                目标环境版本
              </label>
              <input
                id="run-env"
                required
                value={envVersion}
                onChange={(e) => setEnvVersion(e.target.value)}
                className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
              />
            </div>
            <div>
              <label htmlFor="run-dur" className="block text-xs font-medium text-slate-700 mb-1">
                端到端总时限（秒）
              </label>
              <input
                id="run-dur"
                type="number"
                min={60}
                max={28800}
                value={maxDuration}
                onChange={(e) => setMaxDuration(Number(e.target.value))}
                className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
              />
            </div>
          </div>
          <div className="space-y-2">
            <span className="block text-xs font-medium text-slate-700">
              选择已审阅用例（已选 {selectedCaseIds.length} 项）
            </span>
            {reviewedCases.length === 0 ? (
              <p className="text-xs text-slate-500">
                当前项目暂无已审阅用例，请先在「飞书需求与用例」确认基线。
              </p>
            ) : (
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
                {reviewedCases.map((tc) => {
                  const checked = selectedCaseIds.includes(tc.id);
                  return (
                    <label
                      key={tc.id}
                      className="flex items-center gap-2 rounded-lg border border-slate-200 bg-white px-3 py-2 text-xs cursor-pointer"
                    >
                      <input
                        type="checkbox"
                        checked={checked}
                        onChange={(e) =>
                          setSelectedCaseIds((prev) =>
                            e.target.checked
                              ? [...prev, tc.id]
                              : prev.filter((id) => id !== tc.id),
                          )
                        }
                      />
                      <span className="font-medium text-slate-900 truncate">{tc.title}</span>
                      <span className="ml-auto text-slate-400">v{tc.revision}</span>
                    </label>
                  );
                })}
              </div>
            )}
          </div>
          <div className="flex justify-end gap-2">
            <button
              type="button"
              onClick={() => setShowCreate(false)}
              className="rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-sm text-slate-700"
            >
              取消
            </button>
            <button
              type="submit"
              disabled={creating || selectedCaseIds.length === 0}
              className="rounded-lg bg-blue-600 px-4 py-1.5 text-sm font-medium text-white hover:bg-blue-700 disabled:opacity-50"
            >
              {creating ? "正在提交..." : "确认排队执行"}
            </button>
          </div>
        </form>
      )}

      {/* ================= VIEW 1: 三级钻取（需求 -> 测试用例 -> 用例报告） ================= */}
      {topView === "hierarchy" ? (
        <div className="space-y-4">
          {/* 面包屑导航栏 */}
          <nav
            aria-label="报告层级导航"
            className="flex flex-wrap items-center gap-1.5 rounded-xl border border-slate-200 bg-slate-50/80 px-4 py-2.5 text-xs"
          >
            <button
              type="button"
              onClick={() => {
                setSelectedReqId(null);
                setSelectedCaseKey(null);
              }}
              className={`inline-flex items-center gap-1 rounded-md px-2 py-1 font-medium transition ${
                !activeReqNode
                  ? "bg-blue-600 text-white"
                  : "text-slate-600 hover:bg-slate-200/70 hover:text-slate-900"
              }`}
            >
              <FolderOpen className="w-3.5 h-3.5" />
              1. 需求列表
            </button>
            {activeReqNode && (
              <>
                <ChevronRight className="w-3.5 h-3.5 text-slate-400" />
                <button
                  type="button"
                  onClick={() => setSelectedCaseKey(null)}
                  className={`inline-flex items-center gap-1 rounded-md px-2 py-1 font-medium max-w-[280px] truncate transition ${
                    !activeCaseNode
                      ? "bg-blue-600 text-white"
                      : "text-slate-600 hover:bg-slate-200/70 hover:text-slate-900"
                  }`}
                  title={activeReqNode.title}
                >
                  <FileText className="w-3.5 h-3.5 shrink-0" />
                  <span className="truncate">2. {activeReqNode.title}</span>
                </button>
              </>
            )}
            {activeCaseNode && (
              <>
                <ChevronRight className="w-3.5 h-3.5 text-slate-400" />
                <span
                  className="inline-flex items-center gap-1 rounded-md bg-blue-600 px-2 py-1 font-medium text-white max-w-[320px] truncate"
                  title={activeCaseNode.title}
                >
                  <ListChecks className="w-3.5 h-3.5 shrink-0" />
                  <span className="truncate">3. {activeCaseNode.title}（报告）</span>
                </span>
              </>
            )}
          </nav>

          {/* ---------- LEVEL 1: 需求列表（分页展示） ---------- */}
          {!activeReqNode ? (
            <div className="space-y-4">
              {/* 搜索与筛选工具栏 */}
              <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-slate-200 bg-white p-3.5">
                <div className="relative flex-1 min-w-[220px] max-w-md">
                  <Search className="w-4 h-4 text-slate-400 absolute left-3 top-1/2 -translate-y-1/2" />
                  <input
                    value={reqSearch}
                    onChange={(e) => {
                      setReqSearch(e.target.value);
                      setReqPage(1);
                    }}
                    placeholder="搜索需求标题、验收编号或测试用例名..."
                    className="w-full rounded-lg border border-slate-200 bg-slate-50 pl-9 pr-3 py-1.5 text-xs text-slate-800 focus:border-blue-500 focus:bg-white focus:outline-none"
                  />
                </div>
                <div className="flex flex-wrap items-center gap-1.5 text-xs">
                  {(
                    [
                      { k: "all", label: `全部 (${requirementNodes.length})` },
                      {
                        k: "passed",
                        label: `有通过报告 (${requirementNodes.filter((r) => r.passedRuns > 0).length})`,
                      },
                      {
                        k: "failed",
                        label: `含未通过／未判定 (${requirementNodes.filter((r) => r.failedRuns + r.partialRuns > 0).length})`,
                      },
                      {
                        k: "untested",
                        label: `待测试 (${requirementNodes.filter((r) => r.totalRuns === 0).length})`,
                      },
                    ] as const
                  ).map((f) => (
                    <button
                      key={f.k}
                      type="button"
                      onClick={() => {
                        setReqFilter(f.k);
                        setReqPage(1);
                      }}
                      className={`rounded-md px-2.5 py-1 text-xs font-medium transition ${
                        reqFilter === f.k
                          ? "bg-blue-50 text-blue-700 border border-blue-200"
                          : "text-slate-600 hover:bg-slate-100 border border-transparent"
                      }`}
                    >
                      {f.label}
                    </button>
                  ))}
                </div>
              </div>

              {loadingHierarchy && requirementNodes.length === 0 ? (
                <div className="rounded-xl border border-slate-200 bg-white p-10 text-center text-sm text-slate-500">
                  正在加载需求与测试报告层级...
                </div>
              ) : filteredReqNodes.length === 0 ? (
                <div className="rounded-xl border border-dashed border-slate-300 bg-white p-12 text-center space-y-2">
                  <p className="text-sm font-medium text-slate-700">暂无匹配的需求或测试报告</p>
                  <p className="text-xs text-slate-500">
                    请先在「飞书需求与用例」导入需求并拆分用例，或从「设备管理 / Agent 智能体」发起实测。
                  </p>
                </div>
              ) : (
                <>
                  <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                    {pagedReqNodes.map((req) => {
                      const hasFail = req.failedRuns + req.partialRuns > 0;
                      const allPass = req.totalRuns > 0 && !hasFail && req.runningRuns === 0;
                      return (
                        <div
                          key={req.id}
                          onClick={() => enterRequirement(req.id)}
                          role="button"
                          tabIndex={0}
                          onKeyDown={(e) => {
                            if (e.key === "Enter" || e.key === " ") {
                              e.preventDefault();
                              enterRequirement(req.id);
                            }
                          }}
                          className="group rounded-xl border border-slate-200 bg-white p-5 space-y-3.5 text-left transition hover:border-blue-300 hover:shadow-sm cursor-pointer"
                        >
                          <div className="flex items-start justify-between gap-2">
                            <div className="min-w-0 space-y-1">
                              <div className="flex flex-wrap items-center gap-1.5">
                                <span
                                  className={`inline-flex rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(
                                    req.isStandalone
                                      ? "neutral"
                                      : req.status === "approved"
                                        ? "emerald"
                                        : "amber",
                                  )}`}
                                >
                                  {req.isStandalone
                                    ? "独立用例集"
                                    : req.status === "approved"
                                      ? "已批准基线需求"
                                      : "需求草稿"}
                                </span>
                                {req.sourceRevision && (
                                  <span className="text-[11px] font-mono text-slate-400">
                                    {req.sourceRevision}
                                  </span>
                                )}
                                {req.feishuDocUrl && (
                                  <a
                                    href={req.feishuDocUrl}
                                    target="_blank"
                                    rel="noreferrer"
                                    onClick={(e) => e.stopPropagation()}
                                    className="inline-flex items-center gap-0.5 rounded bg-blue-50 px-1.5 py-0.5 text-[11px] text-blue-700 hover:bg-blue-100"
                                  >
                                    飞书原稿
                                    <ExternalLink className="w-3 h-3" />
                                  </a>
                                )}
                              </div>
                              <h3 className="text-sm font-semibold text-slate-900 group-hover:text-blue-700 line-clamp-2">
                                {req.title}
                              </h3>
                            </div>
                            <span
                              className={`shrink-0 inline-flex items-center gap-1 rounded-full border px-2.5 py-0.5 text-[11px] font-medium ${badgeClass(
                                req.runningRuns > 0
                                  ? "blue"
                                  : allPass
                                    ? "emerald"
                                    : hasFail
                                      ? "amber"
                                      : "neutral",
                              )}`}
                            >
                              {req.runningRuns > 0
                                ? `执行中 (${req.runningRuns})`
                                : allPass
                                  ? "全部通过"
                                  : hasFail
                                    ? "含未通过／未判定"
                                    : "待测试"}
                            </span>
                          </div>

                          {/* 需求维度统计条 */}
                          <div className="grid grid-cols-4 gap-2 text-center">
                            <div className="rounded-lg bg-slate-50 border border-slate-100 py-2">
                              <div className="text-[10px] text-slate-500">用例覆盖</div>
                              <div className="text-xs font-semibold text-slate-900 mt-0.5">
                                {req.testedCases} / {req.totalCases}
                              </div>
                            </div>
                            <div className="rounded-lg bg-blue-50/60 border border-blue-100 py-2">
                              <div className="text-[10px] text-blue-700">报告总数</div>
                              <div className="text-xs font-semibold text-blue-800 mt-0.5">
                                {req.totalRuns}
                              </div>
                            </div>
                            <div className="rounded-lg bg-emerald-50/60 border border-emerald-100 py-2">
                              <div className="text-[10px] text-emerald-700">通过</div>
                              <div className="text-xs font-semibold text-emerald-700 mt-0.5">
                                {req.passedRuns}
                              </div>
                            </div>
                            <div className="rounded-lg bg-rose-50/60 border border-rose-100 py-2">
                              <div className="text-[10px] text-rose-700">失败/部分</div>
                              <div className="text-xs font-semibold text-rose-700 mt-0.5">
                                {req.failedRuns + req.partialRuns}
                              </div>
                            </div>
                          </div>

                          <div className="flex items-center justify-between text-[11px] text-slate-500 pt-1 border-t border-slate-100">
                            <span className="inline-flex items-center gap-1">
                              <Clock className="w-3 h-3 text-slate-400" />
                              {req.latestRunAt
                                ? `最近实测：${formatDateTime(req.latestRunAt)}`
                                : `更新于：${formatDateTime(req.updatedAt)}`}
                            </span>
                            <span className="inline-flex items-center gap-1 font-medium text-blue-600 group-hover:translate-x-0.5 transition">
                              进入测试用例（{req.totalCases}）
                              <ChevronRight className="w-3.5 h-3.5" />
                            </span>
                          </div>
                        </div>
                      );
                    })}
                  </div>

                  {/* Level-1 需求列表分页器 */}
                  <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-slate-200 bg-white px-4 py-3 text-xs text-slate-600">
                    <div className="flex items-center gap-2">
                      <span>
                        共 <strong className="text-slate-900">{filteredReqNodes.length}</strong>{" "}
                        条需求 · 第{" "}
                        <strong className="text-slate-900">
                          {safeReqPage} / {reqTotalPages}
                        </strong>{" "}
                        页
                      </span>
                      <select
                        aria-label="每页显示需求数量"
                        value={reqPageSize}
                        onChange={(e) => {
                          setReqPageSize(Number(e.target.value));
                          setReqPage(1);
                        }}
                        className="rounded-md border border-slate-200 bg-slate-50 px-2 py-1 text-xs"
                      >
                        <option value={6}>每页 6 条</option>
                        <option value={10}>每页 10 条</option>
                        <option value={20}>每页 20 条</option>
                      </select>
                    </div>
                    <div className="flex items-center gap-1.5">
                      <button
                        type="button"
                        disabled={safeReqPage <= 1}
                        onClick={() => setReqPage((p) => Math.max(1, p - 1))}
                        className="inline-flex items-center gap-1 rounded-md border border-slate-200 bg-white px-2.5 py-1 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-40"
                      >
                        <ChevronLeft className="w-3.5 h-3.5" />
                        上一页
                      </button>
                      <button
                        type="button"
                        disabled={safeReqPage >= reqTotalPages}
                        onClick={() => setReqPage((p) => Math.min(reqTotalPages, p + 1))}
                        className="inline-flex items-center gap-1 rounded-md border border-slate-200 bg-white px-2.5 py-1 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-40"
                      >
                        下一页
                        <ChevronRight className="w-3.5 h-3.5" />
                      </button>
                    </div>
                  </div>
                </>
              )}
            </div>
          ) : !activeCaseNode ? (
            /* ---------- LEVEL 2: 选中需求下的测试用例列表（分页展示） ---------- */
            <div className="space-y-4">
              {/* 需求头部概览卡片 */}
              <div className="rounded-xl border border-slate-200 bg-white p-5 space-y-3">
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <div className="space-y-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <button
                        type="button"
                        onClick={() => setSelectedReqId(null)}
                        className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-slate-50 px-2.5 py-1 text-xs font-medium text-slate-700 hover:bg-slate-100"
                      >
                        <ArrowLeft className="w-3.5 h-3.5" />
                        返回需求列表
                      </button>
                      <h3 className="text-base font-semibold text-slate-900">
                        {activeReqNode.title}
                      </h3>
                      {activeReqNode.feishuDocUrl && (
                        <a
                          href={activeReqNode.feishuDocUrl}
                          target="_blank"
                          rel="noreferrer"
                          className="inline-flex items-center gap-1 rounded-md border border-blue-200 bg-blue-50 px-2 py-0.5 text-xs text-blue-700 hover:bg-blue-100"
                        >
                          查看飞书原稿
                          <ExternalLink className="w-3 h-3" />
                        </a>
                      )}
                    </div>
                    <p className="text-xs text-slate-500">
                      共 {activeReqNode.totalCases} 条测试用例（已实测 {activeReqNode.testedCases}{" "}
                      条） · 累计 {activeReqNode.totalRuns} 份报告（通过 {activeReqNode.passedRuns} ·
                      未判定 {activeReqNode.partialRuns} · 未通过 {activeReqNode.failedRuns}）
                    </p>
                  </div>
                </div>

                {/* 用例搜索与成败筛选 */}
                <div className="flex flex-wrap items-center justify-between gap-3 pt-2 border-t border-slate-100">
                  <div className="relative flex-1 min-w-[200px] max-w-md">
                    <Search className="w-3.5 h-3.5 text-slate-400 absolute left-3 top-1/2 -translate-y-1/2" />
                    <input
                      value={caseSearch}
                      onChange={(e) => {
                        setCaseSearch(e.target.value);
                        setCasePage(1);
                      }}
                      placeholder="筛选当前需求下的用例标题、验收项或平台..."
                      className="w-full rounded-lg border border-slate-200 bg-slate-50 pl-8 pr-3 py-1.5 text-xs focus:border-blue-500 focus:bg-white focus:outline-none"
                    />
                  </div>
                  <div className="flex flex-wrap items-center gap-1.5 text-xs">
                    {(
                      [
                        { k: "all", label: `全部用例 (${activeReqNode.cases.length})` },
                        {
                          k: "passed",
                          label: `有通过 (${activeReqNode.cases.filter((c) => c.passedCount > 0).length})`,
                        },
                        {
                          k: "failed",
                          label: `含未通过／未判定 (${activeReqNode.cases.filter((c) => c.failedCount + c.partialCount > 0).length})`,
                        },
                        {
                          k: "untested",
                          label: `暂未执行 (${activeReqNode.cases.filter((c) => c.runs.length === 0).length})`,
                        },
                      ] as const
                    ).map((f) => (
                      <button
                        key={f.k}
                        type="button"
                        onClick={() => {
                          setCaseFilter(f.k);
                          setCasePage(1);
                        }}
                        className={`rounded-md px-2.5 py-1 text-xs font-medium ${
                          caseFilter === f.k
                            ? "bg-blue-50 text-blue-700 border border-blue-200"
                            : "text-slate-600 hover:bg-slate-100 border border-transparent"
                        }`}
                      >
                        {f.label}
                      </button>
                    ))}
                  </div>
                </div>
              </div>

              {/* 测试用例列表 */}
              {filteredCaseNodes.length === 0 ? (
                <div className="rounded-xl border border-dashed border-slate-300 bg-white p-10 text-center text-xs text-slate-500">
                  当前筛选条件下暂无测试用例。
                </div>
              ) : (
                <div className="rounded-xl border border-slate-200 bg-white overflow-hidden">
                  <div className="divide-y divide-slate-100">
                    {pagedCaseNodes.map((tc) => {
                      const latestOc = tc.latestRun ? classifyAgentRunOutcome(tc.latestRun) : null;
                      return (
                        <div
                          key={tc.caseKey}
                          onClick={() => enterCase(tc.caseKey)}
                          role="button"
                          tabIndex={0}
                          onKeyDown={(e) => {
                            if (e.key === "Enter" || e.key === " ") {
                              e.preventDefault();
                              enterCase(tc.caseKey);
                            }
                          }}
                          className="group flex flex-wrap items-center justify-between gap-3 px-5 py-4 hover:bg-blue-50/40 transition cursor-pointer"
                        >
                          <div className="min-w-0 flex-1 space-y-1.5">
                            <div className="flex flex-wrap items-center gap-2">
                              {tc.acceptanceId && (
                                <span className="rounded bg-slate-100 px-1.5 py-0.5 font-mono text-[11px] font-medium text-slate-700">
                                  {tc.acceptanceId}
                                </span>
                              )}
                              <span className="rounded bg-indigo-50 px-1.5 py-0.5 text-[11px] text-indigo-700">
                                {formatPlatformLabel(tc.platform)}
                              </span>
                              {tc.modulePath && (
                                <span className="text-[11px] text-slate-400">{tc.modulePath}</span>
                              )}
                              {tc.feishuRecordUrl && (
                                <a
                                  href={tc.feishuRecordUrl}
                                  target="_blank"
                                  rel="noreferrer"
                                  onClick={(e) => e.stopPropagation()}
                                  className="inline-flex items-center gap-0.5 text-[11px] text-blue-600 hover:underline"
                                >
                                  飞书用例
                                  <ExternalLink className="w-3 h-3" />
                                </a>
                              )}
                            </div>
                            <div className="text-sm font-medium text-slate-900 group-hover:text-blue-700">
                              {tc.title}
                            </div>
                            {tc.latestRun?.verdict && (
                              <p className="text-xs text-slate-500 line-clamp-1">
                                最近结论：{tc.latestRun.verdict}
                              </p>
                            )}
                          </div>

                          <div className="flex flex-wrap items-center gap-3 shrink-0">
                            <div className="text-right space-y-1">
                              <div className="flex items-center justify-end gap-1.5">
                                {latestOc ? (
                                  <span
                                    className={`inline-flex items-center gap-1 rounded-full border px-2.5 py-0.5 text-[11px] font-medium ${badgeClass(
                                      latestOc.tone,
                                    )}`}
                                  >
                                    {latestOc.kind === "passed" ? (
                                      <CheckCircle2 className="w-3 h-3" />
                                    ) : latestOc.kind === "partial" ? (
                                      <AlertTriangle className="w-3 h-3" />
                                    ) : (
                                      <XCircle className="w-3 h-3" />
                                    )}
                                    最近：{latestOc.label}
                                  </span>
                                ) : (
                                  <span
                                    className={`inline-flex rounded-full border px-2.5 py-0.5 text-[11px] font-medium ${badgeClass(
                                      "neutral",
                                    )}`}
                                  >
                                    暂未执行
                                  </span>
                                )}
                                <span className="rounded-md bg-slate-100 px-2 py-0.5 text-[11px] font-medium text-slate-700">
                                  {tc.runs.length} 份报告
                                </span>
                              </div>
                              {tc.latestRun && (
                                <div className="text-[11px] text-slate-400">
                                  {formatDateTime(tc.latestRun.started_at)}
                                </div>
                              )}
                            </div>
                            <span className="inline-flex items-center gap-1 rounded-lg border border-blue-200 bg-blue-50 px-2.5 py-1.5 text-xs font-medium text-blue-700 group-hover:bg-blue-600 group-hover:text-white transition">
                              查看报告
                              <ChevronRight className="w-3.5 h-3.5" />
                            </span>
                          </div>
                        </div>
                      );
                    })}
                  </div>

                  {/* Level-2 测试用例列表分页器 */}
                  <div className="flex flex-wrap items-center justify-between gap-3 border-t border-slate-100 bg-slate-50/70 px-4 py-3 text-xs text-slate-600">
                    <div className="flex items-center gap-2">
                      <span>
                        共 <strong className="text-slate-900">{filteredCaseNodes.length}</strong>{" "}
                        条用例 · 第{" "}
                        <strong className="text-slate-900">
                          {safeCasePage} / {caseTotalPages}
                        </strong>{" "}
                        页
                      </span>
                      <select
                        aria-label="每页显示用例数量"
                        value={casePageSize}
                        onChange={(e) => {
                          setCasePageSize(Number(e.target.value));
                          setCasePage(1);
                        }}
                        className="rounded-md border border-slate-200 bg-white px-2 py-1 text-xs"
                      >
                        <option value={8}>每页 8 条</option>
                        <option value={15}>每页 15 条</option>
                        <option value={30}>每页 30 条</option>
                      </select>
                    </div>
                    <div className="flex items-center gap-1.5">
                      <button
                        type="button"
                        disabled={safeCasePage <= 1}
                        onClick={() => setCasePage((p) => Math.max(1, p - 1))}
                        className="inline-flex items-center gap-1 rounded-md border border-slate-200 bg-white px-2.5 py-1 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-40"
                      >
                        <ChevronLeft className="w-3.5 h-3.5" />
                        上一页
                      </button>
                      <button
                        type="button"
                        disabled={safeCasePage >= caseTotalPages}
                        onClick={() => setCasePage((p) => Math.min(caseTotalPages, p + 1))}
                        className="inline-flex items-center gap-1 rounded-md border border-slate-200 bg-white px-2.5 py-1 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-40"
                      >
                        下一页
                        <ChevronRight className="w-3.5 h-3.5" />
                      </button>
                    </div>
                  </div>
                </div>
              )}
            </div>
          ) : (
            /* ---------- LEVEL 3: 选中测试用例的报告列表与完整报告详情 ---------- */
            <div className="space-y-4">
              {/* 用例摘要条 */}
              <div className="rounded-xl border border-slate-200 bg-white p-4 space-y-2.5">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <button
                      type="button"
                      onClick={() => setSelectedCaseKey(null)}
                      className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-slate-50 px-2.5 py-1 text-xs font-medium text-slate-700 hover:bg-slate-100"
                    >
                      <ArrowLeft className="w-3.5 h-3.5" />
                      返回测试用例列表
                    </button>
                    {activeCaseNode.acceptanceId && (
                      <span className="rounded bg-slate-100 px-1.5 py-0.5 font-mono text-xs text-slate-700">
                        {activeCaseNode.acceptanceId}
                      </span>
                    )}
                    <h3 className="text-sm font-semibold text-slate-900">
                      {activeCaseNode.title}
                    </h3>
                    <span className="rounded bg-indigo-50 px-2 py-0.5 text-[11px] text-indigo-700">
                      {formatPlatformLabel(activeCaseNode.platform)}
                    </span>
                  </div>
                  <span className="text-xs text-slate-500">
                    共 <strong className="text-slate-800">{activeCaseNode.runs.length}</strong>{" "}
                    次执行报告（通过 {activeCaseNode.passedCount} / 未判定{" "}
                    {activeCaseNode.partialCount} / 未通过 {activeCaseNode.failedCount}）
                  </span>
                </div>

                {summarizeSteps(activeCaseNode.stepsSpec).length > 0 && (
                  <div className="rounded-lg bg-slate-50 border border-slate-100 px-3 py-2 text-xs text-slate-600 space-y-0.5">
                    <div className="font-medium text-slate-700">当前用例步骤（不是历史运行快照）：</div>
                    {summarizeSteps(activeCaseNode.stepsSpec).map((line, i) => (
                      <div key={i}>{line}</div>
                    ))}
                  </div>
                )}
              </div>

              {activeCaseNode.runs.length === 0 ? (
                <div className="rounded-xl border border-dashed border-slate-300 bg-white p-12 text-center space-y-2">
                  <p className="text-sm font-medium text-slate-700">该测试用例暂未产生执行报告</p>
                  <p className="text-xs text-slate-500">
                    可前往「飞书需求与用例」勾选该用例，点击「发起 Agent 自动化测试」选择真机或 PC 执行，结果将自动归档至此。
                  </p>
                </div>
              ) : (
                <div className="grid grid-cols-1 lg:grid-cols-12 gap-5">
                  {/* 左栏：该用例历次报告列表 */}
                  <div className="lg:col-span-4 rounded-xl border border-slate-200 bg-white overflow-hidden">
                    <div className="px-4 py-3 border-b border-slate-100 text-xs font-semibold text-slate-700">
                      本用例历次执行报告（{activeCaseNode.runs.length}）
                    </div>
                    <div className="divide-y divide-slate-100 max-h-[760px] overflow-y-auto">
                      {activeCaseNode.runs.map((r, idx) => {
                        const isSelected = r.id === selectedAgentRunId;
                        const oc = classifyAgentRunOutcome(r);
                        return (
                          <button
                            key={r.id}
                            type="button"
                            onClick={() => {
                              setSelectedAgentRunId(r.id);
                              setAgentStepFilter("all");
                            }}
                            className={`w-full text-left px-4 py-3.5 space-y-1.5 transition ${
                              isSelected ? "bg-blue-50/70" : "hover:bg-slate-50"
                            }`}
                          >
                            <div className="flex items-start justify-between gap-2">
                              <span className="text-xs font-semibold text-slate-900">
                                报告 #{activeCaseNode.runs.length - idx}
                                {idx === 0 ? "（最新）" : ""}
                              </span>
                              <span
                                className={`shrink-0 inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(
                                  oc.tone,
                                )}`}
                              >
                                {oc.kind === "passed" ? (
                                  <CheckCircle2 className="w-3 h-3" />
                                ) : oc.kind === "partial" ? (
                                  <AlertTriangle className="w-3 h-3" />
                                ) : (
                                  <XCircle className="w-3 h-3" />
                                )}
                                {oc.label}
                              </span>
                            </div>
                            <div className="flex flex-wrap items-center gap-1.5 text-[11px] text-slate-500">
                              <span className="rounded bg-slate-100 px-1.5 py-0.5 text-slate-700">
                                {r.mode === "realtime_stream" ? "Skydive 实时流" : "图片 + 控件树"}
                              </span>
                              {r.model_name && (
                                <span className="rounded bg-indigo-50 px-1.5 py-0.5 text-indigo-700 truncate max-w-[160px]">
                                  {r.model_name}
                                </span>
                              )}
                            </div>
                            {r.verdict && (
                              <p className="text-[11px] text-slate-600 line-clamp-2">{r.verdict}</p>
                            )}
                            <div className="text-[11px] text-slate-400">
                              {formatDateTime(r.started_at)}
                            </div>
                          </button>
                        );
                      })}
                    </div>
                  </div>

                  {/* 右栏：选中报告完整白盒细节与实拍证明 */}
                  <div className="lg:col-span-8 space-y-4">
                    {loadingAgentDetail ? (
                      <div className="rounded-xl border border-slate-200 bg-white p-10 text-center text-sm text-slate-500">
                        正在加载报告步骤明细与实拍截图证明...
                      </div>
                    ) : agentRunDetail ? (
                      <div className="rounded-xl border border-slate-200 bg-white p-6 space-y-5">
                        <div className="space-y-3 border-b border-slate-100 pb-4">
                          {(() => {
                            const detailOc = classifyAgentRunOutcome(agentRunDetail);
                            return (
                              <>
                                <div className="flex flex-wrap items-center gap-2">
                                  <h4 className="text-base font-semibold text-slate-900">
                                    {agentRunDetail.test_case_title ?? activeCaseNode.title}
                                  </h4>
                                  <span
                                    className={`inline-flex items-center gap-1 rounded-full border px-2.5 py-0.5 text-xs font-medium ${badgeClass(
                                      detailOc.tone,
                                    )}`}
                                  >
                                    {detailOc.kind === "passed" ? (
                                      <CheckCircle2 className="w-3.5 h-3.5" />
                                    ) : detailOc.kind === "partial" ? (
                                      <AlertTriangle className="w-3.5 h-3.5" />
                                    ) : (
                                      <XCircle className="w-3.5 h-3.5" />
                                    )}
                                    {detailOc.detailLabel}
                                  </span>
                                  {agentRunDetail.agent_name && (
                                    <span className="inline-flex items-center gap-1 rounded-full border border-indigo-200 bg-indigo-50 px-2.5 py-0.5 text-xs text-indigo-800">
                                      <Bot className="w-3 h-3" />
                                      Agent：{agentRunDetail.agent_name}
                                    </span>
                                  )}
                                  {agentRunDetail.model_name && (
                                    <span className="rounded-full border border-slate-200 bg-slate-50 px-2.5 py-0.5 text-xs font-mono text-slate-700">
                                      {agentRunDetail.model_name}
                                    </span>
                                  )}
                                  <span className="rounded-full border border-amber-200 bg-amber-50 px-2.5 py-0.5 text-xs text-amber-800">
                                    {agentRunDetail.mode === "realtime_stream"
                                      ? agentSteps.some((s) => s.ui_nodes_count > 0)
                                        ? "Skydive 混合流 + 原生控件树"
                                        : "Skydive 实时流"
                                      : "图片 + 原生控件树"}
                                  </span>
                                </div>

                                <div className="rounded-lg border border-slate-200 bg-slate-50 p-3.5 space-y-1.5 text-xs">
                                  <div className="font-semibold text-slate-800 flex items-center gap-1.5">
                                    <FileCheck2 className="w-3.5 h-3.5 text-blue-600" />
                                    本次执行业务目标与验收指令
                                  </div>
                                  <p className="text-slate-700 leading-relaxed whitespace-pre-wrap">
                                    {agentRunDetail.goal}
                                  </p>
                                </div>

                                {agentRunDetail.verdict && (
                                  <div
                                    className={`rounded-lg border p-3.5 text-xs space-y-1 ${
                                      detailOc.kind === "passed"
                                        ? "border-emerald-200 bg-emerald-50 text-emerald-900"
                                        : detailOc.kind === "partial"
                                          ? "border-amber-200 bg-amber-50 text-amber-900"
                                          : "border-rose-200 bg-rose-50 text-rose-900"
                                    }`}
                                  >
                                    <div className="font-semibold">
                                      {detailOc.kind === "passed"
                                        ? "通过结论与核验证明"
                                        : detailOc.kind === "partial"
                                          ? "执行摘要（未判定）"
                                          : "失败原因与阻断定位"}
                                    </div>
                                    <p className="leading-relaxed whitespace-pre-wrap">
                                      {agentRunDetail.verdict}
                                    </p>
                                  </div>
                                )}
                              </>
                            );
                          })()}

                          <div className="grid grid-cols-2 sm:grid-cols-4 gap-3 text-center">
                            <div className="rounded-lg border border-slate-100 bg-slate-50 p-2.5">
                              <div className="text-[11px] text-slate-500">总执行步数</div>
                              <div className="text-base font-semibold text-slate-900 mt-0.5">
                                {agentSteps.length}
                              </div>
                            </div>
                            <div className="rounded-lg border border-emerald-100 bg-emerald-50/60 p-2.5">
                              <div className="text-[11px] text-emerald-700">成功执行步骤</div>
                              <div className="text-base font-semibold text-emerald-700 mt-0.5">
                                {agentOkSteps.length}
                              </div>
                            </div>
                            <div className="rounded-lg border border-rose-100 bg-rose-50/60 p-2.5">
                              <div className="text-[11px] text-rose-700">失败 / 异常步骤</div>
                              <div className="text-base font-semibold text-rose-700 mt-0.5">
                                {agentFailSteps.length}
                              </div>
                            </div>
                            <div className="rounded-lg border border-blue-100 bg-blue-50/60 p-2.5">
                              <div className="text-[11px] text-blue-700">总耗时 / 帧去重</div>
                              <div className="text-sm font-semibold text-blue-800 mt-0.5">
                                {(
                                  agentSteps.reduce((acc, s) => acc + s.duration_ms, 0) / 1000
                                ).toFixed(1)}
                                s
                                {agentRunDetail.mode === "realtime_stream" &&
                                agentRunDetail.stream_frames_observed +
                                  agentRunDetail.stream_frames_skipped_static >
                                  0
                                  ? ` · 去重 ${Math.round(
                                      (agentRunDetail.stream_frames_skipped_static /
                                        (agentRunDetail.stream_frames_observed +
                                          agentRunDetail.stream_frames_skipped_static)) *
                                        100,
                                    )}%`
                                  : ""}
                              </div>
                            </div>
                          </div>

                          {permissions?.permissions.includes("test.evidence.read") &&
                            agentRunDetail.owner_user_id === currentUserId &&
                            ["failed", "circuit_broken"].includes(agentRunDetail.status) && (
                              <DeviceDiagnosisPanel
                                key={`${projectId}:${agentRunDetail.id}`}
                                api={api}
                                projectId={projectId}
                                runId={agentRunDetail.id}
                              />
                            )}

                          {/* 多维度执行证明与审计档案（执行人、脱敏账号、设备指纹、飞书回执、可下载文件） */}
                          <div className="rounded-xl border border-slate-200 bg-slate-50/80 p-4 space-y-3 text-xs">
                            <div className="flex flex-wrap items-center justify-between gap-2">
                              <div className="font-semibold text-slate-900 flex items-center gap-1.5">
                                <FileCheck2 className="w-4 h-4 text-blue-600" />
                                多维度执行证明与审计档案
                              </div>
                              <div className="flex flex-wrap items-center gap-2">
                                <button
                                  type="button"
                                  disabled={downloadingProof !== null}
                                  onClick={() =>
                                    void handleExportEvidence(agentRunDetail.id, "json")
                                  }
                                  className="inline-flex items-center gap-1 rounded-md border border-blue-200 bg-white px-2.5 py-1 text-[11px] font-medium text-blue-700 hover:bg-blue-50 disabled:opacity-50"
                                >
                                  <Download className="w-3 h-3" />
                                  {downloadingProof === "export:json"
                                    ? "导出中..."
                                    : "导出全量 JSON 证明"}
                                </button>
                                <button
                                  type="button"
                                  disabled={downloadingProof !== null}
                                  onClick={() =>
                                    void handleExportEvidence(agentRunDetail.id, "md")
                                  }
                                  className="inline-flex items-center gap-1 rounded-md border border-slate-300 bg-white px-2.5 py-1 text-[11px] font-medium text-slate-700 hover:bg-slate-100 disabled:opacity-50"
                                >
                                  <FileText className="w-3 h-3" />
                                  {downloadingProof === "export:md"
                                    ? "导出中..."
                                    : "导出 Markdown 报告"}
                                </button>
                              </div>
                            </div>

                            <div className="grid grid-cols-1 md:grid-cols-3 gap-3">
                              <div className="rounded-lg border border-slate-200 bg-white p-3 space-y-1">
                                <div className="text-[11px] font-medium text-slate-500 flex items-center gap-1">
                                  <UserCheck className="w-3.5 h-3.5 text-emerald-600" />
                                  工作台执行人
                                </div>
                                <div className="font-semibold text-slate-900">
                                  {agentRunDetail.evidence_summary?.executor?.display_name ??
                                    "当前操作者"}
                                </div>
                                <div className="text-[11px] text-slate-500 font-mono truncate">
                                  {agentRunDetail.evidence_summary?.executor?.email ??
                                    agentRunDetail.owner_user_id}
                                </div>
                              </div>

                              <div className="rounded-lg border border-slate-200 bg-white p-3 space-y-1">
                                <div className="text-[11px] font-medium text-slate-500 flex items-center gap-1">
                                  <Cpu className="w-3.5 h-3.5 text-blue-600" />
                                  目标设备与边缘节点
                                </div>
                                <div className="font-semibold text-slate-900 truncate">
                                  {agentRunDetail.evidence_summary?.target_device?.device_name ??
                                    agentRunDetail.device_id}
                                </div>
                                <div className="text-[11px] text-slate-500 truncate">
                                  {formatPlatformLabel(
                                    agentRunDetail.evidence_summary?.target_device?.platform ?? "",
                                  )}
                                  {" · "}
                                  节点{" "}
                                  {agentRunDetail.evidence_summary?.target_device?.edge_hostname ??
                                    agentRunDetail.edge_agent_id}
                                </div>
                              </div>

                              <div className="rounded-lg border border-slate-200 bg-white p-3 space-y-1">
                                <div className="text-[11px] font-medium text-slate-500 flex items-center gap-1">
                                  <KeyRound className="w-3.5 h-3.5 text-amber-600" />
                                  被测系统测试账号（脱敏）
                                </div>
                                <div className="text-[11px] text-slate-500">
                                  {agentRunDetail.evidence_summary?.credential_usage === "historical_unverified"
                                    ? "历史凭据使用情况未核实"
                                    : "无可核验的凭据使用记录"}
                                </div>
                              </div>
                            </div>

                            {agentRunDetail.evidence_summary?.case_snapshot && (
                              <div className="rounded-lg border border-slate-200 bg-white p-3 space-y-1">
                                <div className="font-semibold">
                                  {agentRunDetail.evidence_summary.purpose === "acceptance" ? "正式验收记录" : "试跑记录"}
                                  {" · 冻结用例修订 "}{agentRunDetail.evidence_summary.case_snapshot.revision}
                                </div>
                                {(agentRunDetail.evidence_summary.assertions ?? []).map((assertion) => (
                                  <div key={assertion.id}>
                                    步骤 {assertion.step_index}：{assertion.expected}（待核验）
                                  </div>
                                ))}
                                {summarizeSteps(agentRunDetail.evidence_summary.case_snapshot.steps_spec).map((step, index) => (
                                  <div key={index} className="text-slate-500">{step}</div>
                                ))}
                                <div className="text-slate-500">未核验安装制品，不作为发布放行证据。</div>
                              </div>
                            )}

                            {((agentRunDetail.evidence_summary?.proof_files?.length ?? 0) > 0 ||
                              agentRunDetail.evidence_summary?.feishu_delivery) && (
                              <div className="flex flex-wrap items-center justify-between gap-2 pt-2 border-t border-slate-200/80">
                                <div className="flex flex-wrap items-center gap-2">
                                  {(agentRunDetail.evidence_summary?.proof_files ?? []).map(
                                    (pf) => (
                                      <button
                                        key={pf.artifact_id}
                                        type="button"
                                        disabled={downloadingProof !== null}
                                        onClick={() =>
                                          void handleDownloadProofFile(
                                            agentRunDetail.id,
                                            pf.artifact_id,
                                            pf.file_name,
                                          )
                                        }
                                        className="inline-flex items-center gap-1.5 rounded-md border border-emerald-200 bg-emerald-50/70 px-2.5 py-1 text-[11px] text-emerald-900 hover:bg-emerald-100"
                                      >
                                        <Download className="w-3 h-3 text-emerald-700" />
                                        <span className="font-mono">{pf.file_name}</span>
                                        <span className="text-[10px] text-emerald-700">
                                          ({Math.max(1, Math.round(pf.size_bytes / 1024))} KB ·
                                          SHA256:{pf.sha256.slice(0, 8)})
                                        </span>
                                      </button>
                                    ),
                                  )}
                                </div>
                                {agentRunDetail.evidence_summary?.feishu_delivery && (
                                  <span
                                    className={`inline-flex items-center gap-1 rounded-full border px-2.5 py-0.5 text-[11px] ${badgeClass(
                                      agentRunDetail.evidence_summary.feishu_delivery.state ===
                                        "sent"
                                        ? "emerald"
                                        : agentRunDetail.evidence_summary.feishu_delivery.state ===
                                            "failed"
                                          ? "rose"
                                          : "neutral",
                                    )}`}
                                  >
                                    <Bell className="w-3 h-3" />
                                    飞书报告推送：
                                    {agentRunDetail.evidence_summary.feishu_delivery.state ===
                                    "sent"
                                      ? "已推送至个人飞书"
                                      : agentRunDetail.evidence_summary.feishu_delivery.state ===
                                          "failed"
                                        ? `推送失败 (${agentRunDetail.evidence_summary.feishu_delivery.error_code ?? "ERR"})`
                                        : "未绑定飞书或已关闭推送"}
                                  </span>
                                )}
                              </div>
                            )}
                          </div>
                        </div>

                        {/* 逐步骤成败筛选与截图/入参出参证据 */}
                        <div className="flex flex-wrap items-center justify-between gap-2">
                          <h4 className="text-xs font-semibold text-slate-800">
                            逐步设备控制指令、边缘回执与实拍截图
                          </h4>
                          <div className="flex flex-wrap items-center gap-1.5 text-xs">
                            <button
                              type="button"
                              onClick={() => setShowAllStepIo((v) => !v)}
                              className={`inline-flex items-center gap-1 rounded-md border px-2.5 py-1 text-[11px] font-medium ${
                                showAllStepIo
                                  ? "border-indigo-200 bg-indigo-50 text-indigo-700"
                                  : "border-slate-200 bg-white text-slate-600 hover:bg-slate-50"
                              }`}
                            >
                              <Code2 className="w-3 h-3" />
                              {showAllStepIo ? "收起全部控制指令和回执" : "展开全部控制指令和回执"}
                            </button>
                            {(
                              [
                                { k: "all", label: `全部 (${agentSteps.length})` },
                                { k: "passed", label: `成功 (${agentOkSteps.length})` },
                                { k: "failed", label: `失败/异常 (${agentFailSteps.length})` },
                              ] as const
                            ).map((f) => (
                              <button
                                key={f.k}
                                type="button"
                                onClick={() => setAgentStepFilter(f.k)}
                                className={`rounded-md px-2.5 py-1 text-[11px] font-medium ${
                                  agentStepFilter === f.k
                                    ? "bg-blue-50 text-blue-700 border border-blue-200"
                                    : "text-slate-600 hover:bg-slate-100 border border-transparent"
                                }`}
                              >
                                {f.label}
                              </button>
                            ))}
                          </div>
                        </div>

                        <div className="space-y-3">
                          {filteredAgentSteps.map((st) => {
                            const isOk = st.receipt_ok && st.action_type !== "assert_fail";
                            const beforeSrc = st.before_artifact_id
                              ? agentArtUrls[st.before_artifact_id]
                              : undefined;
                            const afterSrc = st.after_artifact_id
                              ? agentArtUrls[st.after_artifact_id]
                              : undefined;
                            return (
                              <div
                                key={st.id}
                                className={`rounded-lg border p-3.5 space-y-2.5 text-xs ${
                                  isOk
                                    ? "border-slate-200 bg-slate-50/40"
                                    : "border-rose-200 bg-rose-50/40"
                                }`}
                              >
                                <div className="flex flex-wrap items-center justify-between gap-2">
                                  <div className="flex flex-wrap items-center gap-2">
                                    {isOk ? (
                                      <CheckCircle2 className="w-4 h-4 text-emerald-600" />
                                    ) : (
                                      <XCircle className="w-4 h-4 text-rose-600" />
                                    )}
                                    <span className="font-semibold text-slate-900">
                                      步骤 #{st.step_index}
                                    </span>
                                    <span className="rounded bg-blue-100 text-blue-800 px-1.5 py-0.5 font-mono text-[11px]">
                                      {st.action_type}
                                    </span>
                                    {st.ui_nodes_count > 0 && (
                                      <span className="rounded bg-slate-200/70 text-slate-700 px-1.5 py-0.5 text-[11px]">
                                        原生控件树 {st.ui_nodes_count} 节点
                                      </span>
                                    )}
                                  </div>
                                  <span className="text-[11px] text-slate-400">
                                    {st.duration_ms} ms
                                  </span>
                                </div>

                                <p className="text-slate-800">
                                  <span className="font-medium text-slate-600">
                                    业务推理与判断：
                                  </span>
                                  {st.thought}
                                </p>

                                <div
                                  className={`rounded px-2.5 py-1.5 text-[11px] ${
                                    isOk
                                      ? "bg-emerald-50 text-emerald-900 border border-emerald-200"
                                      : "bg-rose-50 text-rose-900 border border-rose-200"
                                  }`}
                                >
                                  <span className="font-medium">硬件执行回执：</span>
                                  {st.receipt_summary}
                                </div>

                                {/* 接口入参 / 接口出参结构化证明 */}
                                <div className="space-y-1.5">
                                  <button
                                    type="button"
                                    onClick={() =>
                                      setExpandedIoSteps((prev) => ({
                                        ...prev,
                                        [st.id]: !(prev[st.id] ?? showAllStepIo),
                                      }))
                                    }
                                    className="inline-flex items-center gap-1 text-[11px] font-medium text-indigo-700 hover:underline"
                                  >
                                    <Code2 className="w-3.5 h-3.5" />
                                    {(expandedIoSteps[st.id] ?? showAllStepIo)
                                      ? "收起本步控制指令和回执"
                                      : "查看本步控制指令和回执（已脱敏）"}
                                  </button>
                                  {(expandedIoSteps[st.id] ?? showAllStepIo) && (
                                    <div className="grid grid-cols-1 md:grid-cols-2 gap-2.5 pt-1">
                                      <div className="rounded-lg border border-slate-200 bg-white p-2.5 space-y-1">
                                        <div className="text-[11px] font-semibold text-slate-700">
                                          设备控制指令
                                        </div>
                                        <pre className="max-h-48 overflow-auto rounded bg-slate-900 p-2.5 text-[11px] text-slate-100 font-mono leading-relaxed">
                                          {JSON.stringify(
                                            st.input_payload ?? st.action_payload,
                                            null,
                                            2,
                                          )}
                                        </pre>
                                      </div>
                                      <div className="rounded-lg border border-slate-200 bg-white p-2.5 space-y-1">
                                        <div className="text-[11px] font-semibold text-slate-700">
                                          边缘执行回执或 Agent 观察
                                        </div>
                                        <pre className="max-h-48 overflow-auto rounded bg-slate-900 p-2.5 text-[11px] text-emerald-200 font-mono leading-relaxed">
                                          {JSON.stringify(
                                            st.output_payload ?? {
                                              ok: st.receipt_ok,
                                              receipt_summary: st.receipt_summary,
                                              duration_ms: st.duration_ms,
                                              dhash_hex: st.dhash_hex,
                                              changed_bits: st.changed_bits,
                                              ui_nodes_count: st.ui_nodes_count,
                                            },
                                            null,
                                            2,
                                          )}
                                        </pre>
                                      </div>
                                    </div>
                                  )}
                                </div>

                                {(beforeSrc || afterSrc) && (
                                  <div className="grid grid-cols-1 sm:grid-cols-2 gap-3 pt-1">
                                    {beforeSrc && (
                                      <div className="space-y-1">
                                        <div className="text-[11px] text-slate-500">
                                          执行前实拍证据
                                        </div>
                                        <button
                                          type="button"
                                          onClick={() =>
                                            setLightboxImg({
                                              src: beforeSrc,
                                              caption: `步骤 #${st.step_index}（${st.action_type}）执行前实拍`,
                                            })
                                          }
                                          className="group relative block w-full overflow-hidden rounded-lg border border-slate-200 bg-slate-900"
                                        >
                                          <img
                                            src={beforeSrc}
                                            alt={`步骤 ${st.step_index} 执行前`}
                                            className="max-h-48 w-full object-contain"
                                          />
                                          <span className="absolute right-2 bottom-2 inline-flex items-center gap-1 rounded bg-black/70 px-2 py-0.5 text-[10px] text-white opacity-90 group-hover:opacity-100">
                                            <ZoomIn className="w-3 h-3" />
                                            放大查看
                                          </span>
                                        </button>
                                      </div>
                                    )}
                                    {afterSrc && (
                                      <div className="space-y-1">
                                        <div className="text-[11px] text-slate-500">
                                          执行后实拍证据
                                        </div>
                                        <button
                                          type="button"
                                          onClick={() =>
                                            setLightboxImg({
                                              src: afterSrc,
                                              caption: `步骤 #${st.step_index}（${st.action_type}）执行后实拍`,
                                            })
                                          }
                                          className="group relative block w-full overflow-hidden rounded-lg border border-slate-200 bg-slate-900"
                                        >
                                          <img
                                            src={afterSrc}
                                            alt={`步骤 ${st.step_index} 执行后`}
                                            className="max-h-48 w-full object-contain"
                                          />
                                          <span className="absolute right-2 bottom-2 inline-flex items-center gap-1 rounded bg-black/70 px-2 py-0.5 text-[10px] text-white opacity-90 group-hover:opacity-100">
                                            <ZoomIn className="w-3 h-3" />
                                            放大查看
                                          </span>
                                        </button>
                                      </div>
                                    )}
                                  </div>
                                )}
                              </div>
                            );
                          })}
                        </div>
                      </div>
                    ) : (
                      <div className="rounded-xl border border-dashed border-slate-300 bg-white p-10 text-center text-sm text-slate-500">
                        请从左侧选择一条报告查看完整执行明细与实拍证明。
                      </div>
                    )}
                  </div>
                </div>
              )}
            </div>
          )}
        </div>
      ) : (
        /* ================= VIEW 2: 确定性 Web 回归流水线 ================= */
        <div className="grid grid-cols-1 lg:grid-cols-12 gap-6">
          <div className="lg:col-span-4 rounded-xl border border-slate-200 bg-white overflow-hidden">
            <div className="px-4 py-3 border-b border-slate-100 flex items-center justify-between">
              <span className="text-xs font-semibold text-slate-600">
                可见 Web 回归运行（{runs.length}）
              </span>
            </div>
            {loadingList && runs.length === 0 ? (
              <div className="p-8 text-center text-sm text-slate-500">正在加载测试列表...</div>
            ) : runs.length === 0 ? (
              <div className="p-8 text-center text-sm text-slate-500">
                当前项目暂无 Web 回归运行，点击右上角「发起 Web 回归运行」即可执行。
              </div>
            ) : (
              <>
                <div className="divide-y divide-slate-100">
                  {runs.map((run) => {
                    const st = formatRunStatus(run.status);
                    const isSelected = run.test_run_id === selectedRunId;
                    return (
                      <button
                        key={run.test_run_id}
                        type="button"
                        onClick={() => {
                          setSelectedRunId(run.test_run_id);
                          setWebItemFilter("all");
                        }}
                        className={`w-full text-left px-4 py-3.5 transition ${
                          isSelected ? "bg-blue-50/70" : "hover:bg-slate-50"
                        }`}
                      >
                        <div className="flex items-center justify-between gap-2">
                          <span className="text-sm font-medium text-slate-900 truncate">
                            {run.name}
                          </span>
                          <span
                            className={`shrink-0 inline-flex rounded-full border px-2 py-0.5 text-xs font-medium ${badgeClass(st.tone)}`}
                          >
                            {st.label}
                          </span>
                        </div>
                        <div className="mt-1.5 flex items-center justify-between text-xs text-slate-500">
                          <span className="inline-flex items-center gap-1.5">
                            {run.visibility_scope === "private" ? (
                              <>
                                <Lock className="w-3 h-3 text-slate-400" /> 仅本人
                              </>
                            ) : (
                              <>
                                <Users className="w-3 h-3 text-slate-400" /> 项目共享
                              </>
                            )}
                            <span className="text-emerald-700 font-medium">
                              · 通过 {run.counts.passed}
                            </span>
                            {run.counts.failed > 0 && (
                              <span className="text-rose-700 font-medium">
                                / 失败 {run.counts.failed}
                              </span>
                            )}
                            <span>/ 共 {run.counts.total}</span>
                          </span>
                          <span>{formatDateTime(run.observed_at)}</span>
                        </div>
                      </button>
                    );
                  })}
                </div>
                {nextCursor && (
                  <div className="p-3 border-t border-slate-100 text-center">
                    <button
                      type="button"
                      disabled={loadingList}
                      onClick={() => void loadRuns(nextCursor, true)}
                      className="text-xs font-medium text-blue-600 hover:text-blue-800"
                    >
                      加载更多
                    </button>
                  </div>
                )}
              </>
            )}
          </div>

          <div className="lg:col-span-8 space-y-4">
            {detailError && (
              <div
                role="alert"
                className="rounded-xl border border-rose-200 bg-rose-50 p-4 text-sm text-rose-700"
              >
                {detailError}
              </div>
            )}

            {detailRun ? (
              <div className="rounded-xl border border-slate-200 bg-white p-6 space-y-5">
                <div className="flex flex-wrap items-start justify-between gap-3 border-b border-slate-100 pb-4">
                  <div>
                    <div className="flex items-center gap-2 flex-wrap">
                      <h3 className="text-base font-semibold text-slate-900">{detailRun.name}</h3>
                      <span
                        className={`inline-flex rounded-full border px-2.5 py-0.5 text-xs font-medium ${badgeClass(
                          formatRunStatus(detailRun.status).tone,
                        )}`}
                      >
                        {formatRunStatus(detailRun.status).label}
                      </span>
                      <span className="inline-flex items-center gap-1 rounded-full border border-slate-200 bg-slate-50 px-2 py-0.5 text-xs text-slate-600">
                        {detailRun.visibility_scope === "private" ? "仅本人" : "项目共享"}
                      </span>
                      {detailRun.cleanup_pending && (
                        <span className="inline-flex items-center gap-1 rounded-full border border-amber-200 bg-amber-50 px-2 py-0.5 text-xs text-amber-800">
                          <AlertTriangle className="w-3 h-3" />
                          资源待清理
                        </span>
                      )}
                    </div>
                    <div className="mt-1.5 flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-slate-500">
                      <span>总截止：{formatDateTime(detailRun.deadline_at)}</span>
                      <span>数据截至：{formatDateTime(detailRun.observed_at)}</span>
                      <span className="inline-flex items-center gap-1">
                        {streamState === "connected" ? (
                          <>
                            <Wifi className="w-3.5 h-3.5 text-emerald-600" />
                            实时同步中
                          </>
                        ) : (
                          <>
                            <WifiOff className="w-3.5 h-3.5 text-slate-400" />
                            快照模式
                          </>
                        )}
                      </span>
                    </div>
                  </div>
                  <div className="flex items-center gap-2">
                    {canPauseAction && (
                      <button
                        type="button"
                        disabled={controlBusy}
                        onClick={() => void handleControl("pause")}
                        className="inline-flex items-center gap-1 rounded-lg border border-amber-300 bg-amber-50 px-3 py-1.5 text-xs font-medium text-amber-800"
                      >
                        <Pause className="w-3.5 h-3.5" />
                        暂停
                      </button>
                    )}
                    {canResumeAction && (
                      <button
                        type="button"
                        disabled={controlBusy}
                        onClick={() => void handleControl("resume")}
                        className="inline-flex items-center gap-1 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white"
                      >
                        <Play className="w-3.5 h-3.5" />
                        继续运行
                      </button>
                    )}
                    {canCancelAction && (
                      <button
                        type="button"
                        disabled={controlBusy}
                        onClick={() => void handleControl("cancel")}
                        className="inline-flex items-center gap-1 rounded-lg border border-rose-200 bg-rose-50 px-3 py-1.5 text-xs font-medium text-rose-700"
                      >
                        <Square className="w-3.5 h-3.5" />
                        取消运行
                      </button>
                    )}
                  </div>
                </div>

                {detailRun.reason_code && (
                  <div className="rounded-lg border border-amber-200 bg-amber-50 px-3.5 py-2.5 text-xs text-amber-800">
                    状态原因：{formatReasonCode(detailRun.reason_code)}
                  </div>
                )}

                <div className="grid grid-cols-5 gap-3 text-center">
                  <div className="rounded-lg border border-slate-100 bg-slate-50 p-3">
                    <div className="text-xs text-slate-500">冻结总数</div>
                    <div className="text-lg font-semibold text-slate-900 mt-0.5">
                      {detailRun.counts.total}
                    </div>
                  </div>
                  <div className="rounded-lg border border-slate-100 bg-slate-50 p-3">
                    <div className="text-xs text-slate-500">已得结论</div>
                    <div className="text-lg font-semibold text-slate-900 mt-0.5">
                      {detailRun.counts.completed}
                    </div>
                  </div>
                  <div className="rounded-lg border border-emerald-100 bg-emerald-50/50 p-3">
                    <div className="text-xs text-emerald-700">通过项</div>
                    <div className="text-lg font-semibold text-emerald-700 mt-0.5">
                      {detailRun.counts.passed}
                    </div>
                  </div>
                  <div className="rounded-lg border border-rose-100 bg-rose-50/50 p-3">
                    <div className="text-xs text-rose-700">失败项</div>
                    <div className="text-lg font-semibold text-rose-700 mt-0.5">
                      {detailRun.counts.failed}
                    </div>
                  </div>
                  <div className="rounded-lg border border-amber-100 bg-amber-50/50 p-3">
                    <div className="text-xs text-amber-800">待核对</div>
                    <div className="text-lg font-semibold text-amber-800 mt-0.5">
                      {detailRun.counts.unknown}
                    </div>
                  </div>
                </div>

                {activeSteps.length > 0 && (
                  <div className="space-y-2">
                    <h4 className="text-xs font-semibold text-slate-700">当前活动步骤</h4>
                    {activeSteps.map((st) => (
                      <div
                        key={st.execution_id}
                        className="flex items-center justify-between rounded-lg border border-blue-100 bg-blue-50/50 px-3 py-2 text-xs text-blue-900"
                      >
                        <span className="font-mono">{st.case_id}</span>
                        <span>
                          步骤 {st.current_step} / {st.total_steps}
                        </span>
                      </div>
                    ))}
                  </div>
                )}

                <div className="space-y-3">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <h4 className="text-xs font-semibold text-slate-800">
                      逐用例业务验证明细与截图证明
                    </h4>
                    <div className="flex items-center gap-1.5">
                      {(
                        [
                          { k: "all", label: `全部 (${webItems.length})` },
                          { k: "passed", label: `通过 (${webPassedItems.length})` },
                          { k: "failed", label: `失败/异常 (${webFailedItems.length})` },
                        ] as const
                      ).map((f) => (
                        <button
                          key={f.k}
                          type="button"
                          onClick={() => setWebItemFilter(f.k)}
                          className={`rounded-md px-2.5 py-1 text-[11px] font-medium ${
                            webItemFilter === f.k
                              ? "bg-blue-50 text-blue-700 border border-blue-200"
                              : "text-slate-600 hover:bg-slate-100 border border-transparent"
                          }`}
                        >
                          {f.label}
                        </button>
                      ))}
                    </div>
                  </div>

                  {filteredWebItems.length === 0 ? (
                    <p className="text-xs text-slate-500 py-4 text-center border border-dashed border-slate-200 rounded-lg">
                      该筛选分类下暂无用例记录。
                    </p>
                  ) : (
                    <div className="space-y-3">
                      {filteredWebItems.map((item) => {
                        const ob = outcomeBadge(item);
                        const stepDesc = describeFrozenSteps(item.frozen_steps);
                        const shotUrl = item.artifact_id
                          ? evidenceUrls[item.artifact_id]
                          : undefined;
                        return (
                          <div
                            key={item.execution_id}
                            className={`rounded-lg border p-4 space-y-2.5 text-xs ${
                              ob.tone === "emerald"
                                ? "border-emerald-200/80 bg-emerald-50/20"
                                : ob.tone === "rose"
                                  ? "border-rose-200 bg-rose-50/30"
                                  : "border-slate-200 bg-slate-50/40"
                            }`}
                          >
                            <div className="flex flex-wrap items-center justify-between gap-2">
                              <div className="flex flex-wrap items-center gap-2">
                                {ob.tone === "emerald" ? (
                                  <CheckCircle2 className="w-4 h-4 text-emerald-600" />
                                ) : ob.tone === "rose" ? (
                                  <XCircle className="w-4 h-4 text-rose-600" />
                                ) : (
                                  <AlertTriangle className="w-4 h-4 text-amber-600" />
                                )}
                                <span className="font-semibold text-slate-900">{item.title}</span>
                                {item.acceptance_id && (
                                  <span className="rounded bg-slate-100 px-1.5 py-0.5 font-mono text-[11px] text-slate-700">
                                    {item.acceptance_id}
                                  </span>
                                )}
                                <span
                                  className={`rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(ob.tone)}`}
                                >
                                  {ob.label}
                                </span>
                              </div>
                              <span className="text-[11px] text-slate-500">
                                用例 v{item.case_revision} · 首跑 {item.first_outcome ?? "未执行"} ·
                                尝试 {item.attempt_count} 次
                              </span>
                            </div>

                            <div className="rounded-md bg-white border border-slate-200 p-2.5 space-y-1">
                              {stepDesc.targetUrl && (
                                <div className="text-slate-700">
                                  <span className="text-slate-500">被测业务地址：</span>
                                  <span className="font-mono text-blue-700">
                                    {stepDesc.targetUrl}
                                  </span>
                                </div>
                              )}
                              {stepDesc.assertion && (
                                <div className="text-slate-700">
                                  <span className="text-slate-500">确定性断言标准：</span>
                                  <code className="font-mono text-slate-900">
                                    {stepDesc.assertion}
                                  </code>
                                </div>
                              )}
                              {stepDesc.lines.length > 0 && (
                                <div className="text-slate-700">
                                  <span className="text-slate-500">冻结业务步骤：</span>
                                  {stepDesc.lines.join(" → ")}
                                </div>
                              )}
                            </div>

                            {item.verdict_reason && (
                              <div
                                className={`rounded-md px-3 py-2 ${
                                  ob.tone === "emerald"
                                    ? "bg-emerald-50 border border-emerald-200 text-emerald-900"
                                    : "bg-rose-50 border border-rose-200 text-rose-900"
                                }`}
                              >
                                <span className="font-semibold">
                                  {ob.tone === "emerald" ? "通过证明依据：" : "失败原因定位："}
                                </span>
                                {item.failure_category &&
                                  failureCategoryLabel(item.failure_category) && (
                                    <span className="ml-2 rounded-full border border-slate-300 bg-white px-2 py-0.5 text-[10px] text-slate-700">
                                      {failureCategoryLabel(item.failure_category)}
                                    </span>
                                  )}
                                {item.execution_path === "llm_healed" && (
                                  <span className="ml-2 rounded-full border border-purple-300 bg-purple-50 px-2 py-0.5 text-[10px] text-purple-700">
                                    LLM 自愈通过
                                  </span>
                                )}
                                {item.execution_path === "llm_heal_failed" && (
                                  <span className="ml-2 rounded-full border border-amber-300 bg-amber-50 px-2 py-0.5 text-[10px] text-amber-800">
                                    自愈未通过
                                  </span>
                                )}
                                {item.verdict_reason}
                              </div>
                            )}

                            {item.environment_fingerprint &&
                              Object.keys(item.environment_fingerprint).length > 0 && (
                                <div className="text-[11px] font-mono text-slate-500 bg-slate-100/80 rounded px-2.5 py-1.5 break-all">
                                  环境指纹：{JSON.stringify(item.environment_fingerprint)}
                                </div>
                              )}

                            {shotUrl ? (
                              <div className="space-y-1 pt-1">
                                <div className="text-[11px] text-slate-500 flex items-center gap-1">
                                  <ImageIcon className="w-3.5 h-3.5" />
                                  浏览器实拍证明截图（{item.artifact_id}）
                                </div>
                                <button
                                  type="button"
                                  onClick={() =>
                                    setLightboxImg({
                                      src: shotUrl,
                                      caption: `${item.title} — ${ob.label}实拍证明`,
                                    })
                                  }
                                  className="group relative inline-block overflow-hidden rounded-lg border border-slate-200 bg-slate-900"
                                >
                                  <img
                                    src={shotUrl}
                                    alt={`用例 ${item.title} 证明截图`}
                                    className="max-h-56 object-contain"
                                  />
                                  <span className="absolute right-2 bottom-2 inline-flex items-center gap-1 rounded bg-black/70 px-2 py-0.5 text-[10px] text-white">
                                    <ZoomIn className="w-3 h-3" />
                                    点击放大
                                  </span>
                                </button>
                              </div>
                            ) : item.artifact_id && !canDownloadEvidence ? (
                              <div className="text-[11px] text-slate-400">
                                存在证明截图（{item.artifact_id}），当前账号无证据下载权限
                              </div>
                            ) : null}
                          </div>
                        );
                      })}
                    </div>
                  )}
                </div>
              </div>
            ) : (
              !detailError && (
                <div className="rounded-xl border border-dashed border-slate-300 bg-white p-10 text-center text-sm text-slate-500">
                  请从左侧选择一条 Web 回归运行查看完整业务明细与证明截图。
                </div>
              )
            )}
          </div>
        </div>
      )}

      {/* 实拍证明截图放大灯箱 */}
      {lightboxImg && (
        <div
          role="dialog"
          aria-modal="true"
          className="fixed inset-0 z-50 bg-slate-950/80 flex items-center justify-center p-6"
          onClick={() => setLightboxImg(null)}
        >
          <div
            className="max-w-5xl w-full bg-white rounded-xl overflow-hidden shadow-2xl"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="px-4 py-3 border-b border-slate-200 flex items-center justify-between gap-2">
              <span className="text-xs font-semibold text-slate-800">{lightboxImg.caption}</span>
              <button
                type="button"
                onClick={() => setLightboxImg(null)}
                className="rounded-md border border-slate-200 p-1 text-slate-500 hover:bg-slate-100"
              >
                <X className="w-4 h-4" />
              </button>
            </div>
            <div className="p-4 bg-slate-900 flex items-center justify-center max-h-[82vh]">
              <img
                src={lightboxImg.src}
                alt={lightboxImg.caption}
                className="max-h-[78vh] max-w-full object-contain"
              />
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
