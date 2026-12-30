import { useCallback, useEffect, useMemo, useState, type FormEvent } from "react";
import {
  FlaskConical,
  Play,
  Square,
  RefreshCw,
  Trash2,
  Globe,
  Smartphone,
  Laptop,
  CheckCircle2,
  XCircle,
  ZoomIn,
  X,
  Loader2,
  Search,
  Layers,
  ListChecks,
  Zap,
  Camera,
  ChevronLeft,
  ChevronRight,
  ArrowLeft,
  Clock,
  Cpu,
  Database,
  ExternalLink,
  FileJson,
  FileText,
  Package,
  RotateCcw,
  Wrench,
} from "lucide-react";
import { ConfirmDialog } from "../../components/ConfirmDialog";
import { useToast } from "../../components/ToastContext";
import {
  badgeClass,
  formatDateTime,
  formatError,
  formatExecutionMode,
  formatRunStatus,
  platformLabels,
} from "../../lib/labels";
import type {
  AgentItem,
  DeviceAgentMode,
  LocalDeviceSummary,
  RequirementItem,
  TestBatchSummary,
  TestCaseItem,
  TestDataPlan,
  TestRunDetail,
  TestRunSummary,
} from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";
import { AgentBatchRunModal } from "../requirements/AgentBatchRunModal";
import { ActiveBatchesPanel } from "./ActiveBatchesPanel";
import { DeviceDiagnosisPanel } from "./DeviceDiagnosisPanel";
import { WasmAssertionPanel } from "./WasmAssertionPanel";

interface TestRunsFeatureProps {
  requirements: RequirementItem[];
  agents: AgentItem[];
  initialRunId?: string | null;
}

type TopViewMode = "hierarchy" | "console";
type StepFilter = "all" | "passed" | "failed";

const ALL_PLATFORMS = [
  "web",
  "harmony",
  "android",
  "ios",
  "desktop_macos",
  "desktop_windows",
  "desktop_linux",
] as const;

const STANDALONE_REQ_ID = "__standalone_runs__";

function DeviceSmallIcon({ platform }: { platform: string }) {
  if (platform === "harmony" || platform === "android" || platform === "ios") {
    return <Smartphone className="w-3.5 h-3.5 text-emerald-600 shrink-0" />;
  }
  if (platform.startsWith("desktop_")) {
    return <Laptop className="w-3.5 h-3.5 text-indigo-600 shrink-0" />;
  }
  return <Globe className="w-3.5 h-3.5 text-blue-600 shrink-0" />;
}

export function TestRunsFeature({
  requirements,
  agents,
  initialRunId,
}: TestRunsFeatureProps) {
  const adapter = usePlatformAdapter();
  const { pushToast } = useToast();

  const [topView, setTopView] = useState<TopViewMode>(initialRunId ? "console" : "hierarchy");
  const [runs, setRuns] = useState<TestRunSummary[]>([]);
  const [batches, setBatches] = useState<TestBatchSummary[]>([]);
  const [devices, setDevices] = useState<LocalDeviceSummary[]>([]);
  const [selectedRunId, setSelectedRunId] = useState<string | null>(initialRunId ?? null);
  const [detail, setDetail] = useState<TestRunDetail | null>(null);
  const [lightboxImg, setLightboxImg] = useState<{ src: string; caption: string } | null>(null);

  // 列表与步骤筛选
  const [statusFilter, setStatusFilter] = useState<"all" | "passed" | "failed">("all");
  const [modeFilter, setModeFilter] = useState<"all" | "realtime_stream" | "turn_based" | "web_playwright">("all");
  const [runSearch, setRunSearch] = useState("");
  const [stepFilter, setStepFilter] = useState<StepFilter>("all");
  const [confirmDeleteRun, setConfirmDeleteRun] = useState<TestRunSummary | null>(null);

  // 三级钻取视图状态（需求 -> 用例 -> 实测报告，面向百条级长需求支持模块/优先级/执行状态筛选与分页）
  const [drillReqId, setDrillReqId] = useState<string | null>(null);
  const [drillCaseId, setDrillCaseId] = useState<string | null>(null);
  const [reqSearch, setReqSearch] = useState("");
  const [caseSearch, setCaseSearch] = useState("");
  const [drillModuleFilter, setDrillModuleFilter] = useState<string>("all");
  const [drillPriorityFilter, setDrillPriorityFilter] = useState<string>("all");
  const [drillExecFilter, setDrillExecFilter] = useState<"all" | "untested" | "passed" | "failed">("all");
  const [drillCheckedCaseIds, setDrillCheckedCaseIds] = useState<string[]>([]);
  const [drillCasePage, setDrillCasePage] = useState(1);
  const drillCasePageSize = 15;
  const [batchModalState, setBatchModalState] = useState<{
    requirementId: string | null;
    requirementTitle: string | null;
    cases: TestCaseItem[];
    defaultAppBundle?: string | null;
  } | null>(null);

  // 统一多平台/多设备执行控制台状态
  const [selectedPlatforms, setSelectedPlatforms] = useState<string[]>(["harmony"]);
  const [selectedDeviceRefs, setSelectedDeviceRefs] = useState<string[]>([]);
  const [consoleAppBundle, setConsoleAppBundle] = useState("");
  const [consoleInstalledApps, setConsoleInstalledApps] = useState<string[]>([]);
  const [consoleStopOnFailure, setConsoleStopOnFailure] = useState(false);
  const [perceptionMode, setPerceptionMode] = useState<DeviceAgentMode>("realtime_stream");
  const [streamFps, setStreamFps] = useState(3);
  const [dhashThreshold, setDhashThreshold] = useState(4);
  const [hybridUiTree, setHybridUiTree] = useState(true);
  const [maxSteps, setMaxSteps] = useState(16);
  const [selectedReqId, setSelectedReqId] = useState("");
  const [consoleDataPlans, setConsoleDataPlans] = useState<TestDataPlan[]>([]);
  const [consoleDataPlanId, setConsoleDataPlanId] = useState("");
  const [consoleModuleFilter, setConsoleModuleFilter] = useState("all");
  const [consolePriorityFilter, setConsolePriorityFilter] = useState("all");
  const [selectedCaseIds, setSelectedCaseIds] = useState<string[]>([]);
  const [targetUrl, setTargetUrl] = useState("https://example.com");
  const [customGoal, setCustomGoal] = useState("");

  const enabledAgents = useMemo(() => agents.filter((a) => a.enabled), [agents]);
  const [selectedAgentId, setSelectedAgentId] = useState(
    agents.find((a) => a.enabled && a.category === "test")?.id ?? "",
  );

  useEffect(() => {
    if (selectedAgentId && enabledAgents.some((a) => a.id === selectedAgentId)) return;
    const next = enabledAgents.find((a) => a.category === "test")?.id ?? "";
    if (next !== selectedAgentId) setSelectedAgentId(next);
  }, [enabledAgents, selectedAgentId]);

  useEffect(() => {
    let alive = true;
    void adapter.testData
      .listPlans(selectedReqId || null)
      .then((plans) => {
        if (!alive) return;
        setConsoleDataPlans(plans);
        if (selectedReqId && plans.length > 0) {
          setConsoleDataPlanId((prev) =>
            prev && plans.some((p) => p.id === prev) ? prev : plans[0].id,
          );
        } else if (!selectedReqId && consoleDataPlanId && !plans.some((p) => p.id === consoleDataPlanId)) {
          setConsoleDataPlanId("");
        }
      })
      .catch(() => {
        if (alive) setConsoleDataPlans([]);
      });
    return () => {
      alive = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [adapter, selectedReqId]);

  const [running, setRunning] = useState(false);
  const [exporting, setExporting] = useState<string | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);

  const allCases = useMemo(
    () => requirements.flatMap((r) => r.cases).filter((c) => !c.archived),
    [requirements],
  );
  const casesInSelectedReq = useMemo(
    () =>
      (selectedReqId
        ? requirements.find((r) => r.id === selectedReqId)?.cases ?? []
        : allCases
      ).filter((c) => !c.archived),
    [requirements, selectedReqId, allCases],
  );
  const consoleModules = useMemo(() => {
    const set = new Set<string>();
    for (const c of casesInSelectedReq) {
      const m = (c.module_path || "未分组模块").split("/")[0]?.trim() || "未分组模块";
      set.add(m);
    }
    return Array.from(set);
  }, [casesInSelectedReq]);
  const filteredConsoleCases = useMemo(
    () =>
      casesInSelectedReq.filter((c) => {
        const mod = (c.module_path || "未分组模块").split("/")[0]?.trim() || "未分组模块";
        if (consoleModuleFilter !== "all" && mod !== consoleModuleFilter) return false;
        if (consolePriorityFilter !== "all" && c.priority !== consolePriorityFilter) return false;
        return true;
      }),
    [casesInSelectedReq, consoleModuleFilter, consolePriorityFilter],
  );

  const loadRunsAndDevices = useCallback(async () => {
    try {
      const [runList, batchList, devList] = await Promise.all([
        adapter.testRuns.list(300),
        adapter.testRuns.listBatches(30).catch(() => [] as TestBatchSummary[]),
        adapter.devices.listLocalDevices().catch(() => [] as LocalDeviceSummary[]),
      ]);
      setRuns(runList);
      setBatches(batchList);
      setDevices(devList);
      if (devList.length > 0 && selectedDeviceRefs.length === 0) {
        const preferred =
          devList.find((d) => d.readiness === "ready" && (d.platform === "harmony" || d.platform === "android")) ??
          devList.find((d) => d.readiness === "ready") ??
          devList[0];
        if (preferred) {
          setSelectedDeviceRefs([preferred.edge_ref]);
          setSelectedPlatforms((cur) => (cur.length === 0 ? [preferred.platform] : cur));
        }
      }
      if (!selectedRunId && runList.length > 0) {
        setSelectedRunId(runList[0].id);
      }
    } catch (err) {
      setFeedback({ kind: "err", text: formatError(err, "加载测试记录与设备失败") });
    }
  }, [adapter, selectedDeviceRefs.length, selectedRunId]);

  useEffect(() => {
    void loadRunsAndDevices();
  }, [loadRunsAndDevices]);

  // 订阅实时引擎事件（test_runs 变更立即刷新批次进度、步骤与截图）
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    void adapter.events
      .subscribe((evt) => {
        if (evt.type === "data_changed" && evt.domain === "test_runs") {
          void loadRunsAndDevices();
          if (selectedRunId) {
            void adapter.testRuns.detail(selectedRunId).then(setDetail).catch(() => {});
          }
        }
      })
      .then((fn) => {
        unlisten = fn;
      });
    return () => {
      if (unlisten) unlisten();
    };
  }, [adapter, loadRunsAndDevices, selectedRunId]);

  // 若存在执行中的批次或单测，每 2.5 秒保底同步进度与实时步骤
  const hasActiveExecution = useMemo(
    () =>
      batches.some((b) => b.status === "running") ||
      runs.some((r) => r.status === "running"),
    [batches, runs],
  );
  useEffect(() => {
    if (!hasActiveExecution) return;
    const timer = setInterval(() => {
      void loadRunsAndDevices();
      if (selectedRunId) {
        void adapter.testRuns.detail(selectedRunId).then(setDetail).catch(() => {});
      }
    }, 2500);
    return () => clearInterval(timer);
  }, [hasActiveExecution, adapter, loadRunsAndDevices, selectedRunId]);

  // 控制台选中移动端设备时自动拉取已安装 App 包名
  const consoleMobileDev = useMemo(
    () =>
      devices.find(
        (d) =>
          selectedDeviceRefs.includes(d.edge_ref) &&
          (d.platform === "harmony" || d.platform === "android"),
      ) ?? null,
    [devices, selectedDeviceRefs],
  );
  useEffect(() => {
    if (!consoleMobileDev) {
      setConsoleInstalledApps([]);
      return;
    }
    let alive = true;
    void adapter.devices
      .listDeviceApps(consoleMobileDev.edge_ref, consoleMobileDev.platform)
      .then((apps) => {
        if (alive) setConsoleInstalledApps(apps.slice(0, 40));
      })
      .catch(() => {
        if (alive) setConsoleInstalledApps([]);
      });
    return () => {
      alive = false;
    };
  }, [adapter, consoleMobileDev]);

  useEffect(() => {
    if (initialRunId) {
      setSelectedRunId(initialRunId);
      setTopView("console");
    }
  }, [initialRunId]);

  const loadDetail = useCallback(
    async (runId: string) => {
      try {
        const d = await adapter.testRuns.detail(runId);
        setDetail(d);
      } catch {
        setDetail(null);
      }
    },
    [adapter],
  );

  useEffect(() => {
    if (!selectedRunId) {
      setDetail(null);
      return;
    }
    void loadDetail(selectedRunId);
  }, [selectedRunId, loadDetail]);

  useEffect(() => {
    if (!lightboxImg) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setLightboxImg(null);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [lightboxImg]);

  // 统计指标
  const runStats = useMemo(() => {
    const total = runs.length;
    const passed = runs.filter((r) => r.status === "passed").length;
    const failed = runs.filter((r) => r.status === "failed" || r.status === "circuit_broken").length;
    const skydiveCount = runs.filter((r) => r.mode === "realtime_stream").length;
    const rate = total > 0 ? Math.round((passed / total) * 100) : 0;
    return { total, passed, failed, skydiveCount, rate };
  }, [runs]);

  // 三级钻取数据聚合：需求 -> 用例 -> 实测报告（默认过滤已归档用例）
  const hierarchyNodes = useMemo(() => {
    const reqNodes = requirements.map((req) => {
      const activeCases = req.cases.filter((c) => !c.archived);
      const reqRuns = runs.filter(
        (r) =>
          r.requirement_id === req.id ||
          activeCases.some((c) => c.id === r.test_case_id),
      );
      const caseEntries = activeCases.map((tc) => {
        const tcRuns = runs.filter((r) => r.test_case_id === tc.id);
        return {
          testCase: tc,
          runs: tcRuns,
          latestRun: tcRuns[0] ?? null,
          passedCount: tcRuns.filter((r) => r.status === "passed").length,
          failedCount: tcRuns.filter((r) => r.status !== "passed" && r.status !== "running").length,
        };
      });
      return {
        id: req.id,
        title: req.title,
        isStandalone: false,
        updatedAt: req.updated_at,
        cases: caseEntries,
        totalCases: activeCases.length,
        testedCases: caseEntries.filter((c) => c.runs.length > 0).length,
        totalRuns: reqRuns.length,
        passedRuns: reqRuns.filter((r) => r.status === "passed").length,
        failedRuns: reqRuns.filter((r) => r.status === "failed" || r.status === "circuit_broken").length,
      };
    });

    // 独立/临时执行记录（未关联到具体需求）
    const linkedRunIds = new Set(
      runs
        .filter((r) => r.requirement_id && requirements.some((req) => req.id === r.requirement_id))
        .map((r) => r.id),
    );
    const orphanRuns = runs.filter((r) => !linkedRunIds.has(r.id));
    if (orphanRuns.length > 0) {
      reqNodes.push({
        id: STANDALONE_REQ_ID,
        title: "独立 / 快捷自动化执行记录",
        isStandalone: true,
        updatedAt: orphanRuns[0]?.started_at ?? "",
        cases: orphanRuns.map((r) => ({
          testCase: {
            id: `adhoc:${r.id}`,
            requirement_id: null,
            acceptance_id: r.mode === "realtime_stream" ? "SKYDIVE" : r.runner_type === "web_playwright" ? "WEB" : "SNAP",
            module_path: r.device_name ?? r.platform,
            title: r.name,
            platform: r.platform || "web",
            priority: "P1",
            preconditions: "",
            target_url: "",
            steps: [],
            assertion_spec: "",
            review_status: "approved",
            revision: 1,
            archived: false,
            base_app_token: null,
            base_table_id: null,
            base_record_id: null,
            feishu_record_url: null,
            sync_state: null,
            created_at: r.started_at,
            updated_at: r.started_at,
          },
          runs: [r],
          latestRun: r,
          passedCount: r.status === "passed" ? 1 : 0,
          failedCount: r.status === "passed" || r.status === "running" ? 0 : 1,
        })),
        totalCases: orphanRuns.length,
        testedCases: orphanRuns.length,
        totalRuns: orphanRuns.length,
        passedRuns: orphanRuns.filter((r) => r.status === "passed").length,
        failedRuns: orphanRuns.filter((r) => r.status === "failed" || r.status === "circuit_broken").length,
      });
    }
    return reqNodes;
  }, [requirements, runs]);

  const filteredHierarchyReqs = useMemo(() => {
    const q = reqSearch.trim().toLowerCase();
    if (!q) return hierarchyNodes;
    return hierarchyNodes.filter(
      (n) =>
        n.title.toLowerCase().includes(q) ||
        n.cases.some((c) => c.testCase.title.toLowerCase().includes(q)),
    );
  }, [hierarchyNodes, reqSearch]);

  const activeDrillReq = useMemo(
    () => hierarchyNodes.find((n) => n.id === drillReqId) ?? null,
    [hierarchyNodes, drillReqId],
  );

  const activeDrillCase = useMemo(
    () => activeDrillReq?.cases.find((c) => c.testCase.id === drillCaseId) ?? null,
    [activeDrillReq, drillCaseId],
  );

  // Level-2 需求下用例的模块分布、过滤与分页（适配 160+ 用例大型需求）
  const drillModules = useMemo(() => {
    if (!activeDrillReq) return [] as Array<[string, number]>;
    const map = new Map<string, number>();
    for (const e of activeDrillReq.cases) {
      const m = (e.testCase.module_path || "未分组模块").split("/")[0]?.trim() || "未分组模块";
      map.set(m, (map.get(m) ?? 0) + 1);
    }
    return Array.from(map.entries());
  }, [activeDrillReq]);

  const filteredDrillCases = useMemo(() => {
    if (!activeDrillReq) return [];
    const q = caseSearch.trim().toLowerCase();
    return activeDrillReq.cases.filter((entry) => {
      const mod =
        (entry.testCase.module_path || "未分组模块").split("/")[0]?.trim() || "未分组模块";
      if (drillModuleFilter !== "all" && mod !== drillModuleFilter) return false;
      if (drillPriorityFilter !== "all" && entry.testCase.priority !== drillPriorityFilter) {
        return false;
      }
      if (drillExecFilter === "untested" && entry.runs.length > 0) return false;
      if (drillExecFilter === "passed" && entry.latestRun?.status !== "passed") return false;
      if (
        drillExecFilter === "failed" &&
        !(
          entry.latestRun &&
          entry.latestRun.status !== "passed" &&
          entry.latestRun.status !== "running"
        )
      ) {
        return false;
      }
      if (!q) return true;
      return (
        entry.testCase.title.toLowerCase().includes(q) ||
        entry.testCase.acceptance_id.toLowerCase().includes(q) ||
        entry.testCase.module_path.toLowerCase().includes(q)
      );
    });
  }, [activeDrillReq, caseSearch, drillModuleFilter, drillPriorityFilter, drillExecFilter]);

  const drillCaseTotalPages = Math.max(
    1,
    Math.ceil(filteredDrillCases.length / drillCasePageSize),
  );
  const pagedDrillCases = useMemo(() => {
    const safe = Math.min(drillCasePage, drillCaseTotalPages);
    return filteredDrillCases.slice((safe - 1) * drillCasePageSize, safe * drillCasePageSize);
  }, [filteredDrillCases, drillCasePage, drillCaseTotalPages]);

  const drillFailedCases = useMemo(
    () =>
      (activeDrillReq?.cases ?? [])
        .filter(
          (e) => e.latestRun && e.latestRun.status !== "passed" && e.latestRun.status !== "running",
        )
        .map((e) => e.testCase),
    [activeDrillReq],
  );
  const drillUntestedCases = useMemo(
    () =>
      (activeDrillReq?.cases ?? [])
        .filter((e) => e.runs.length === 0)
        .map((e) => e.testCase),
    [activeDrillReq],
  );

  const filteredRuns = useMemo(() => {
    const q = runSearch.trim().toLowerCase();
    return runs.filter((r) => {
      if (statusFilter === "passed" && r.status !== "passed") return false;
      if (statusFilter === "failed" && r.status !== "failed" && r.status !== "circuit_broken") {
        return false;
      }
      if (modeFilter !== "all" && r.mode !== modeFilter) return false;
      if (!q) return true;
      return (
        r.name.toLowerCase().includes(q) ||
        r.verdict.toLowerCase().includes(q) ||
        (r.device_name ?? "").toLowerCase().includes(q) ||
        r.platform.toLowerCase().includes(q)
      );
    });
  }, [runs, statusFilter, modeFilter, runSearch]);

  function togglePlatform(plat: string) {
    setSelectedPlatforms((prev) =>
      prev.includes(plat) ? prev.filter((p) => p !== plat) : [...prev, plat],
    );
  }

  function toggleDeviceRef(ref: string) {
    setSelectedDeviceRefs((prev) =>
      prev.includes(ref) ? prev.filter((x) => x !== ref) : [...prev, ref],
    );
  }

  function toggleCaseSelection(cid: string) {
    setSelectedCaseIds((prev) =>
      prev.includes(cid) ? prev.filter((x) => x !== cid) : [...prev, cid],
    );
  }

  async function handleExecuteBatch(e: FormEvent) {
    e.preventDefault();
    if (selectedPlatforms.length === 0 && selectedDeviceRefs.length === 0) {
      setFeedback({ kind: "err", text: "请至少多选一个测试平台或一台本机设备。" });
      return;
    }
    setRunning(true);
    setFeedback(null);
    try {
      const batch = await adapter.testRuns.startBatch({
        requirement_id: selectedReqId || null,
        test_case_ids: selectedCaseIds,
        platforms: selectedPlatforms,
        device_refs: selectedDeviceRefs,
        mode: perceptionMode,
        agent_id: selectedAgentId || null,
        data_plan_id: consoleDataPlanId || null,
        goal: customGoal.trim(),
        target_url: targetUrl.trim() || undefined,
        target_app_bundle: consoleAppBundle.trim() || null,
        stop_on_failure: consoleStopOnFailure,
        max_steps: maxSteps,
        stream_fps: streamFps,
        dhash_threshold: dhashThreshold,
        hybrid_ui_tree: hybridUiTree,
      });

      const msg = `已启动后台批量自动化测试「${batch.name}」（冻结 ${batch.total_items} 项，跨设备并行执行），可在上方实时跟踪进度与截图。`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
      await loadRunsAndDevices();
    } catch (err) {
      const msg = formatError(err, "启动多平台自动化测试失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setRunning(false);
    }
  }

  async function handleCancelBatch(batchId: string) {
    try {
      await adapter.testRuns.cancelBatch(batchId);
      pushToast("info", "已中止批量测试队列并跳过剩余未执行用例");
      await loadRunsAndDevices();
    } catch (err) {
      pushToast("error", formatError(err, "中止批次失败"));
    }
  }

  function handleRerunFailedBatch(batch: TestBatchSummary) {
    const failedSet = new Set(batch.failed_case_ids);
    const failedCases = allCases.filter((c) => failedSet.has(c.id));
    if (failedCases.length === 0) {
      pushToast("info", "未能找到对应失败用例（可能已删除或归档）。");
      return;
    }
    const reqTitle =
      batch.requirement_id
        ? requirements.find((r) => r.id === batch.requirement_id)?.title ?? null
        : null;
    setBatchModalState({
      requirementId: batch.requirement_id,
      requirementTitle: reqTitle ? `${reqTitle}（失败重跑）` : "失败用例重跑",
      cases: failedCases,
      defaultAppBundle: batch.target_app_bundle,
    });
  }

  async function handleCancelRun(runId: string) {
    setCancelling(true);
    try {
      await adapter.testRuns.cancel(runId);
      pushToast("info", "已发送任务中止信号");
      await loadRunsAndDevices();
      await loadDetail(runId);
    } catch (err) {
      pushToast("error", formatError(err, "取消任务失败"));
    } finally {
      setCancelling(false);
    }
  }

  async function handleExport(runId: string, format: "json" | "markdown") {
    setExporting(format);
    try {
      const res = await adapter.testRuns.exportReport(runId, format);
      const msg = `已导出 ${res.format.toUpperCase()} 报告至受控目录：${res.file_path}`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
    } catch (err) {
      const msg = formatError(err, "导出测试报告失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setExporting(null);
    }
  }

  async function handleDeleteRun(runId: string) {
    try {
      await adapter.testRuns.delete(runId);
      if (selectedRunId === runId) {
        setSelectedRunId(null);
        setDetail(null);
      }
      setConfirmDeleteRun(null);
      pushToast("success", "已删除测试执行记录");
      await loadRunsAndDevices();
    } catch (err) {
      const msg = formatError(err, "删除测试记录失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    }
  }

  // 渲染完整的白盒报告详情（三级钻取视图 & 执行控制台共用）
  function renderReportDetail(activeDetail: TestRunDetail | null) {
    if (!activeDetail) {
      return (
        <div className="py-12 text-center text-sm text-slate-400">
          请选择一条测试运行记录查看白盒步骤轨迹、Skydive 帧指标、截图证据与三路失败会诊。
        </div>
      );
    }
    const { run, steps } = activeDetail;
    const stInfo = formatRunStatus(run.status);
    const modeInfo = formatExecutionMode(run.mode);
    const totalDurationMs = steps.reduce((acc, s) => acc + (s.duration_ms || 0), 0);
    const passedSteps = steps.filter((s) => s.outcome === "passed").length;
    const failedSteps = steps.filter((s) => s.outcome === "failed").length;
    const totalFrames = run.stream_frames_observed + run.stream_frames_skipped_static;
    const dedupRate =
      totalFrames > 0 ? Math.round((run.stream_frames_skipped_static / totalFrames) * 100) : 0;

    const visibleSteps = steps.filter((s) => {
      if (stepFilter === "passed") return s.outcome === "passed";
      if (stepFilter === "failed") return s.outcome === "failed";
      return true;
    });

    const wasmDefaultInput = JSON.stringify(
      {
        run_id: run.id,
        status: run.status,
        mode: run.mode,
        platform: run.platform,
        passed_cases: run.passed_cases,
        failed_cases: run.failed_cases,
        steps_count: steps.length,
        verdict: run.verdict,
      },
      null,
      2,
    );

    return (
      <div className="space-y-4">
        {/* 报告头部与导出/中止操作栏 */}
        <div className="flex flex-wrap items-start justify-between gap-3 pb-3 border-b border-slate-100">
          <div className="space-y-1.5 min-w-0">
            <div className="flex items-center gap-2 flex-wrap">
              <h3 className="text-base font-semibold text-slate-900">{run.name}</h3>
              <span className={`rounded-full border px-2 py-0.5 text-xs ${badgeClass(stInfo.tone)}`}>
                {stInfo.label}
              </span>
              <span className={`rounded-full border px-2 py-0.5 text-xs ${badgeClass(modeInfo.tone)}`}>
                {modeInfo.label}
              </span>
              {run.platform && (
                <span className={`rounded-full border px-2 py-0.5 text-xs ${badgeClass("neutral")}`}>
                  {platformLabels[run.platform] ?? run.platform}
                </span>
              )}
            </div>
            <div className="text-xs text-slate-600">{run.verdict || "尚无结论摘要"}</div>
            <div className="flex flex-wrap items-center gap-3 text-[11px] text-slate-500">
              {run.device_name && <span>设备：{run.device_name}</span>}
              {run.model_name && (
                <span className="inline-flex items-center gap-1">
                  <Cpu className="w-3 h-3 text-blue-600" />
                  ADK 模型：{run.model_name}
                </span>
              )}
              <span>开始：{formatDateTime(run.started_at)}</span>
              {run.finished_at && <span>结束：{formatDateTime(run.finished_at)}</span>}
            </div>
          </div>

          <div className="flex flex-wrap items-center gap-1.5 shrink-0">
            {run.status === "running" && (
              <button
                type="button"
                disabled={cancelling}
                onClick={() => void handleCancelRun(run.id)}
                className="inline-flex items-center gap-1 rounded-lg border border-rose-200 bg-rose-50 px-2.5 py-1.5 text-xs font-medium text-rose-700 hover:bg-rose-100"
              >
                <Square className="w-3.5 h-3.5" />
                中止执行
              </button>
            )}
            <button
              type="button"
              disabled={exporting !== null}
              onClick={() => void handleExport(run.id, "json")}
              className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
            >
              <FileJson className="w-3.5 h-3.5 text-blue-600" />
              {exporting === "json" ? "导出中..." : "导出 JSON 证明"}
            </button>
            <button
              type="button"
              disabled={exporting !== null}
              onClick={() => void handleExport(run.id, "markdown")}
              className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
            >
              <FileText className="w-3.5 h-3.5 text-emerald-600" />
              {exporting === "markdown" ? "导出中..." : "导出 Markdown"}
            </button>
          </div>
        </div>

        {/* 指标概览条（含 Skydive 静止帧去重率） */}
        <div className="grid grid-cols-2 sm:grid-cols-4 gap-2.5 text-xs">
          <div className="rounded-lg border border-slate-200 bg-slate-50/70 p-2.5">
            <div className="text-[11px] text-slate-500">执行步骤</div>
            <div className="mt-0.5 font-semibold text-slate-900">
              {steps.length} 步（✓ {passedSteps} / ✗ {failedSteps}）
            </div>
          </div>
          <div className="rounded-lg border border-slate-200 bg-slate-50/70 p-2.5">
            <div className="text-[11px] text-slate-500">累计耗时</div>
            <div className="mt-0.5 font-semibold text-slate-900 font-mono">
              {totalDurationMs >= 1000 ? `${(totalDurationMs / 1000).toFixed(1)} s` : `${totalDurationMs} ms`}
            </div>
          </div>
          <div className="rounded-lg border border-slate-200 bg-slate-50/70 p-2.5">
            <div className="text-[11px] text-slate-500">感知帧观测</div>
            <div className="mt-0.5 font-semibold text-blue-700 font-mono">
              {run.stream_frames_observed} 帧
            </div>
          </div>
          <div className="rounded-lg border border-slate-200 bg-slate-50/70 p-2.5">
            <div className="text-[11px] text-slate-500">Skydive 静止帧去重</div>
            <div className="mt-0.5 font-semibold text-emerald-700 font-mono">
              跳过 {run.stream_frames_skipped_static} 帧 ({dedupRate}%)
            </div>
          </div>
        </div>

        {/* 步骤筛选与白盒时间轴 */}
        <div className="flex items-center justify-between gap-2">
          <span className="text-xs font-semibold text-slate-800">
            白盒步骤轨迹与实拍截图（{visibleSteps.length}/{steps.length}）
          </span>
          <div className="flex items-center gap-1">
            {(
              [
                ["all", "全部"],
                ["passed", "通过"],
                ["failed", "失败"],
              ] as const
            ).map(([k, lbl]) => (
              <button
                key={k}
                type="button"
                onClick={() => setStepFilter(k)}
                className={`rounded-md px-2 py-0.5 text-[11px] font-medium ${
                  stepFilter === k
                    ? "bg-blue-600 text-white"
                    : "bg-slate-100 text-slate-600 hover:bg-slate-200"
                }`}
              >
                {lbl}
              </button>
            ))}
          </div>
        </div>

        <div className="space-y-3">
          {visibleSteps.map((st) => (
            <div
              key={st.id}
              className="rounded-xl border border-slate-200 p-4 space-y-2 bg-slate-50/40"
            >
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2 text-sm font-medium text-slate-900">
                  {st.outcome === "passed" ? (
                    <CheckCircle2 className="w-4 h-4 text-emerald-600 shrink-0" />
                  ) : (
                    <XCircle className="w-4 h-4 text-rose-600 shrink-0" />
                  )}
                  <span>
                    步骤 {st.step_index}：{st.title}
                  </span>
                </div>
                <div className="flex flex-wrap items-center gap-2 text-[11px] font-mono text-slate-500">
                  {st.duration_ms > 0 && (
                    <span className="inline-flex items-center gap-0.5">
                      <Clock className="w-3 h-3" />
                      {st.duration_ms}ms
                    </span>
                  )}
                  {st.ui_nodes_count > 0 && <span>控件 {st.ui_nodes_count}</span>}
                  {st.dhash_hex && (
                    <span>
                      dHash:{st.dhash_hex.slice(0, 8)} (Δ{st.changed_bits}b)
                    </span>
                  )}
                  <span>{formatDateTime(st.created_at)}</span>
                </div>
              </div>
              <div className="text-xs font-mono text-slate-600">{st.action_summary}</div>
              <div className="text-xs text-slate-700 whitespace-pre-wrap">{st.detail}</div>
              {st.screenshot_data_url && (
                <div className="pt-1">
                  <button
                    type="button"
                    onClick={() =>
                      setLightboxImg({
                        src: st.screenshot_data_url!,
                        caption: `步骤 ${st.step_index}：${st.title}`,
                      })
                    }
                    className="group relative inline-block rounded-lg overflow-hidden border border-slate-200"
                  >
                    <img
                      src={st.screenshot_data_url}
                      alt={st.title}
                      className="max-h-52 object-contain bg-slate-900"
                    />
                    <span className="absolute bottom-1.5 right-1.5 inline-flex items-center gap-1 rounded bg-slate-900/75 px-2 py-0.5 text-[10px] text-white opacity-90 group-hover:opacity-100">
                      <ZoomIn className="w-3 h-3" />
                      放大查看
                    </span>
                  </button>
                </div>
              )}
            </div>
          ))}
        </div>

        {/* 失败三路并行会诊（ADK-Rust） */}
        <DeviceDiagnosisPanel key={run.id} runId={run.id} />

        {/* WASI Preview 1 WASM 自定义断言沙箱 */}
        <WasmAssertionPanel key={`wasm-${run.id}`} defaultInputJson={wasmDefaultInput} />
      </div>
    );
  }

  return (
    <div className="space-y-5">
      {/* 顶部标题与双视图切换 */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-xl font-semibold text-slate-900">测试用例自动化测试与报告中心</h2>
          <p className="text-sm text-slate-500 mt-0.5">
            基于 <code className="font-mono text-xs">adk-rust 3.1</code> 驱动，支持{" "}
            <strong>Skydive 混合实时流</strong> 与 <strong>屏幕截图 + 原生控件树</strong> 双感知模式、多平台多设备并发/串行编排、三级报告钻取、三路失败会诊与 WASM 断言沙箱。
          </p>
        </div>
        <div className="flex items-center gap-2">
          <div className="inline-flex rounded-lg border border-slate-200 bg-white p-0.5 text-xs">
            <button
              type="button"
              onClick={() => setTopView("hierarchy")}
              className={`inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 font-medium transition ${
                topView === "hierarchy"
                  ? "bg-blue-600 text-white"
                  : "text-slate-600 hover:bg-slate-50"
              }`}
            >
              <Layers className="w-3.5 h-3.5" />
              需求 → 用例 → 报告
            </button>
            <button
              type="button"
              onClick={() => setTopView("console")}
              className={`inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 font-medium transition ${
                topView === "console"
                  ? "bg-blue-600 text-white"
                  : "text-slate-600 hover:bg-slate-50"
              }`}
            >
              <FlaskConical className="w-3.5 h-3.5" />
              多平台执行控制台
            </button>
          </div>
          <button
            type="button"
            onClick={() => void loadRunsAndDevices()}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-2 text-xs text-slate-700 hover:bg-slate-50"
          >
            <RefreshCw className="w-3.5 h-3.5" />
            刷新
          </button>
        </div>
      </div>

      {feedback && (
        <div
          className={`rounded-lg border px-4 py-3 text-sm ${
            feedback.kind === "ok"
              ? "border-emerald-200 bg-emerald-50 text-emerald-800"
              : "border-rose-200 bg-rose-50 text-rose-700"
          }`}
        >
          {feedback.text}
        </div>
      )}

      {/* 统计概览卡片 */}
      <div className="grid grid-cols-2 md:grid-cols-5 gap-3">
        <div className="rounded-xl border border-slate-200 bg-white p-3.5">
          <div className="text-[11px] text-slate-500">累计执行</div>
          <div className="mt-1 text-xl font-bold text-slate-900">{runStats.total}</div>
        </div>
        <div className="rounded-xl border border-slate-200 bg-white p-3.5">
          <div className="text-[11px] text-slate-500">通过</div>
          <div className="mt-1 text-xl font-bold text-emerald-600">{runStats.passed}</div>
        </div>
        <div className="rounded-xl border border-slate-200 bg-white p-3.5">
          <div className="text-[11px] text-slate-500">未通过 / 熔断</div>
          <div className="mt-1 text-xl font-bold text-rose-600">{runStats.failed}</div>
        </div>
        <div className="rounded-xl border border-slate-200 bg-white p-3.5">
          <div className="text-[11px] text-slate-500">Skydive 实时流次数</div>
          <div className="mt-1 text-xl font-bold text-blue-600">{runStats.skydiveCount}</div>
        </div>
        <div className="rounded-xl border border-slate-200 bg-white p-3.5">
          <div className="text-[11px] text-slate-500">整体通过率</div>
          <div className="mt-1 text-xl font-bold text-indigo-600">{runStats.rate}%</div>
        </div>
      </div>

      {/* 实时批量自动化任务队列监控面板 */}
      <ActiveBatchesPanel
        batches={batches}
        onCancelBatch={handleCancelBatch}
        onRerunFailed={handleRerunFailedBatch}
        onSelectRun={(runId) => {
          setSelectedRunId(runId);
          setTopView("console");
          void loadDetail(runId);
        }}
      />

      {/* ================================================================= */}
      {/* 视图 A：需求 → 用例 → 实测报告 三级钻取视图                         */}
      {/* ================================================================= */}
      {topView === "hierarchy" ? (
        <div className="space-y-4">
          {/* 面包屑导航 */}
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-slate-200 bg-white px-4 py-2.5 text-xs">
            <div className="flex items-center gap-1.5 text-slate-600">
              <button
                type="button"
                onClick={() => {
                  setDrillReqId(null);
                  setDrillCaseId(null);
                }}
                className={`font-medium ${!drillReqId ? "text-blue-700" : "hover:text-slate-900"}`}
              >
                全部需求 ({hierarchyNodes.length})
              </button>
              {activeDrillReq && (
                <>
                  <ChevronRight className="w-3.5 h-3.5 text-slate-400" />
                  <button
                    type="button"
                    onClick={() => setDrillCaseId(null)}
                    className={`font-medium ${!drillCaseId ? "text-blue-700" : "hover:text-slate-900"}`}
                  >
                    {activeDrillReq.title}
                  </button>
                </>
              )}
              {activeDrillCase && (
                <>
                  <ChevronRight className="w-3.5 h-3.5 text-slate-400" />
                  <span className="font-semibold text-blue-700">
                    [{activeDrillCase.testCase.acceptance_id}] {activeDrillCase.testCase.title}
                  </span>
                </>
              )}
            </div>
            {(drillReqId || drillCaseId) && (
              <button
                type="button"
                onClick={() => {
                  if (drillCaseId) setDrillCaseId(null);
                  else setDrillReqId(null);
                }}
                className="inline-flex items-center gap-1 text-slate-600 hover:text-slate-900"
              >
                <ArrowLeft className="w-3.5 h-3.5" />
                返回上一级
              </button>
            )}
          </div>

          {/* Level 1: 需求列表卡片 */}
          {!activeDrillReq && (
            <div className="space-y-3">
              <div className="relative max-w-sm">
                <Search className="w-3.5 h-3.5 text-slate-400 absolute left-3 top-2.5" />
                <input
                  value={reqSearch}
                  onChange={(e) => setReqSearch(e.target.value)}
                  placeholder="搜索需求标题或用例..."
                  className="w-full rounded-lg border border-slate-200 bg-white pl-8 pr-3 py-1.5 text-xs"
                />
              </div>
              {filteredHierarchyReqs.length === 0 ? (
                <div className="rounded-xl border border-dashed border-slate-300 bg-white p-10 text-center text-xs text-slate-400">
                  暂无需求与测试报告记录，请先在「需求拆分与用例」拆分需求，或切换到「多平台执行控制台」直接执行测试。
                </div>
              ) : (
                <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4">
                  {filteredHierarchyReqs.map((node) => (
                    <div
                      key={node.id}
                      onClick={() => {
                        setDrillReqId(node.id);
                        setDrillCaseId(null);
                        setDrillModuleFilter("all");
                        setDrillPriorityFilter("all");
                        setDrillExecFilter("all");
                        setDrillCheckedCaseIds([]);
                        setDrillCasePage(1);
                      }}
                      className="rounded-xl border border-slate-200 bg-white p-4 space-y-3 cursor-pointer hover:border-blue-300 hover:shadow-xs transition"
                    >
                      <div className="flex items-start justify-between gap-2">
                        <h3 className="text-sm font-semibold text-slate-900 line-clamp-2">
                          {node.title}
                        </h3>
                        <ChevronRight className="w-4 h-4 text-slate-400 shrink-0 mt-0.5" />
                      </div>
                      <div className="flex flex-wrap gap-1.5 text-[11px]">
                        <span className={`rounded border px-1.5 py-0.5 ${badgeClass("blue")}`}>
                          用例 {node.testedCases}/{node.totalCases} 已测
                        </span>
                        <span className={`rounded border px-1.5 py-0.5 ${badgeClass("emerald")}`}>
                          通过 {node.passedRuns}
                        </span>
                        {node.failedRuns > 0 && (
                          <span className={`rounded border px-1.5 py-0.5 ${badgeClass("rose")}`}>
                            失败 {node.failedRuns}
                          </span>
                        )}
                      </div>
                      <div className="flex items-center justify-between text-[11px] text-slate-400 pt-1 border-t border-slate-100">
                        <span>总运行 {node.totalRuns} 次</span>
                        <span>{formatDateTime(node.updatedAt)}</span>
                      </div>
                    </div>
                  ))}
                </div>
              )}
            </div>
          )}

          {/* Level 2: 选中需求下的测试用例列表（支持模块/优先级/执行态筛选、勾选与分页） */}
          {activeDrillReq && !activeDrillCase && (
            <div className="rounded-xl border border-slate-200 bg-white overflow-hidden">
              <div className="px-5 py-3.5 border-b border-slate-100 space-y-3">
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <div className="flex items-center gap-2">
                    <ListChecks className="w-4 h-4 text-blue-600" />
                    <span className="text-sm font-semibold text-slate-900">
                      {activeDrillReq.title} · 用例与实测覆盖（{filteredDrillCases.length}/{activeDrillReq.cases.length} 条）
                    </span>
                  </div>
                  {!activeDrillReq.isStandalone && activeDrillReq.cases.length > 0 && (
                    <div className="flex flex-wrap items-center gap-2">
                      {drillFailedCases.length > 0 && (
                        <button
                          type="button"
                          onClick={() =>
                            setBatchModalState({
                              requirementId: activeDrillReq.id,
                              requirementTitle: `${activeDrillReq.title}（失败重跑）`,
                              cases: drillFailedCases,
                            })
                          }
                          className="inline-flex items-center gap-1 rounded-lg border border-amber-200 bg-amber-50 px-2.5 py-1.5 text-xs font-medium text-amber-800 hover:bg-amber-100"
                        >
                          <RotateCcw className="w-3.5 h-3.5" />
                          仅重跑失败 ({drillFailedCases.length})
                        </button>
                      )}
                      {drillUntestedCases.length > 0 && (
                        <button
                          type="button"
                          onClick={() =>
                            setBatchModalState({
                              requirementId: activeDrillReq.id,
                              requirementTitle: `${activeDrillReq.title}（未测用例）`,
                              cases: drillUntestedCases,
                            })
                          }
                          className="inline-flex items-center gap-1 rounded-lg border border-emerald-200 bg-emerald-50 px-2.5 py-1.5 text-xs font-medium text-emerald-800 hover:bg-emerald-100"
                        >
                          <Play className="w-3.5 h-3.5" />
                          仅执行未测 ({drillUntestedCases.length})
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() => {
                          const targetCases =
                            drillCheckedCaseIds.length > 0
                              ? activeDrillReq.cases
                                  .filter((e) => drillCheckedCaseIds.includes(e.testCase.id))
                                  .map((e) => e.testCase)
                              : filteredDrillCases.map((e) => e.testCase);
                          if (targetCases.length === 0) return;
                          setBatchModalState({
                            requirementId: activeDrillReq.id,
                            requirementTitle: activeDrillReq.title,
                            cases: targetCases,
                          });
                        }}
                        className="inline-flex items-center gap-1 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700"
                      >
                        <Play className="w-3.5 h-3.5" />
                        {drillCheckedCaseIds.length > 0
                          ? `执行已勾选 (${drillCheckedCaseIds.length})`
                          : drillModuleFilter !== "all" || drillPriorityFilter !== "all" || drillExecFilter !== "all"
                            ? `执行当前筛选 (${filteredDrillCases.length})`
                            : `批量执行全部 (${activeDrillReq.cases.length})`}
                      </button>
                    </div>
                  )}
                </div>

                {/* 模块筛选胶囊 */}
                {drillModules.length > 1 && (
                  <div className="flex flex-wrap gap-1.5">
                    <button
                      type="button"
                      onClick={() => {
                        setDrillModuleFilter("all");
                        setDrillCasePage(1);
                      }}
                      className={`rounded-lg px-2.5 py-1 text-[11px] font-medium ${
                        drillModuleFilter === "all"
                          ? "bg-slate-900 text-white"
                          : "bg-slate-100 text-slate-600 hover:bg-slate-200"
                      }`}
                    >
                      全部模块 ({activeDrillReq.cases.length})
                    </button>
                    {drillModules.map(([modName, cnt]) => (
                      <button
                        key={modName}
                        type="button"
                        onClick={() => {
                          setDrillModuleFilter(modName);
                          setDrillCasePage(1);
                        }}
                        className={`rounded-lg px-2.5 py-1 text-[11px] font-medium ${
                          drillModuleFilter === modName
                            ? "bg-blue-600 text-white"
                            : "bg-slate-100 text-slate-600 hover:bg-slate-200"
                        }`}
                      >
                        {modName} ({cnt})
                      </button>
                    ))}
                  </div>
                )}

                {/* 搜索 + 优先级 + 执行状态 + 全选本页 */}
                <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                  <div className="flex flex-wrap items-center gap-2">
                    <div className="relative">
                      <Search className="w-3.5 h-3.5 text-slate-400 absolute left-2.5 top-2" />
                      <input
                        value={caseSearch}
                        onChange={(e) => {
                          setCaseSearch(e.target.value);
                          setDrillCasePage(1);
                        }}
                        placeholder="搜索用例标题 / AC / 模块..."
                        className="rounded-lg border border-slate-200 bg-slate-50 pl-7 pr-2.5 py-1 text-xs w-52"
                      />
                    </div>
                    <select
                      value={drillPriorityFilter}
                      onChange={(e) => {
                        setDrillPriorityFilter(e.target.value);
                        setDrillCasePage(1);
                      }}
                      className="rounded-lg border border-slate-200 bg-white px-2 py-1 text-xs"
                    >
                      <option value="all">全部优先级</option>
                      <option value="P0">仅 P0</option>
                      <option value="P1">仅 P1</option>
                      <option value="P2">仅 P2</option>
                    </select>
                    <div className="inline-flex rounded-lg border border-slate-200 bg-slate-50 p-0.5 text-[11px]">
                      {(
                        [
                          ["all", "全部"],
                          ["untested", "未测"],
                          ["passed", "通过"],
                          ["failed", "失败"],
                        ] as const
                      ).map(([k, lbl]) => (
                        <button
                          key={k}
                          type="button"
                          onClick={() => {
                            setDrillExecFilter(k);
                            setDrillCasePage(1);
                          }}
                          className={`rounded-md px-2 py-0.5 ${
                            drillExecFilter === k
                              ? "bg-white text-slate-900 font-medium shadow-2xs"
                              : "text-slate-500"
                          }`}
                        >
                          {lbl}
                        </button>
                      ))}
                    </div>
                  </div>
                  {!activeDrillReq.isStandalone && filteredDrillCases.length > 0 && (
                    <button
                      type="button"
                      onClick={() => {
                        const filteredIds = filteredDrillCases.map((e) => e.testCase.id);
                        const allSelected =
                          filteredIds.length > 0 &&
                          filteredIds.every((id) => drillCheckedCaseIds.includes(id));
                        setDrillCheckedCaseIds(allSelected ? [] : filteredIds);
                      }}
                      className="text-xs text-blue-600 hover:underline"
                    >
                      {drillCheckedCaseIds.length > 0
                        ? `清空勾选 (${drillCheckedCaseIds.length})`
                        : `全选当前筛选 (${filteredDrillCases.length})`}
                    </button>
                  )}
                </div>
              </div>

              {pagedDrillCases.length === 0 ? (
                <div className="p-10 text-center text-xs text-slate-400">
                  当前筛选条件下没有匹配的测试用例。
                </div>
              ) : (
                <div className="divide-y divide-slate-100">
                  {pagedDrillCases.map((entry) => {
                    const latest = entry.latestRun;
                    const latestSt = latest ? formatRunStatus(latest.status) : null;
                    const checked = drillCheckedCaseIds.includes(entry.testCase.id);
                    return (
                      <div
                        key={entry.testCase.id}
                        className={`p-3.5 flex flex-wrap items-center justify-between gap-3 hover:bg-slate-50/70 ${
                          checked ? "bg-blue-50/30" : ""
                        }`}
                      >
                        <div className="flex items-start gap-2.5 min-w-0 flex-1">
                          {!activeDrillReq.isStandalone && (
                            <input
                              type="checkbox"
                              checked={checked}
                              onChange={() =>
                                setDrillCheckedCaseIds((prev) =>
                                  prev.includes(entry.testCase.id)
                                    ? prev.filter((x) => x !== entry.testCase.id)
                                    : [...prev, entry.testCase.id],
                                )
                              }
                              className="mt-1"
                              aria-label={`勾选 ${entry.testCase.title}`}
                            />
                          )}
                          <div
                            className="min-w-0 flex-1 cursor-pointer"
                            onClick={() => {
                              setDrillCaseId(entry.testCase.id);
                              if (latest) setSelectedRunId(latest.id);
                            }}
                          >
                            <div className="flex items-center gap-1.5 flex-wrap">
                              <span className={`rounded border px-1.5 py-0.5 text-[11px] font-mono ${badgeClass("blue")}`}>
                                {entry.testCase.acceptance_id}
                              </span>
                              <span
                                className={`rounded border px-1.5 py-0.5 text-[10px] ${badgeClass(
                                  entry.testCase.priority === "P0" ? "rose" : "neutral",
                                )}`}
                              >
                                {entry.testCase.priority}
                              </span>
                              <span className="text-sm font-semibold text-slate-900">
                                {entry.testCase.title}
                              </span>
                              <span className={`rounded border px-1.5 py-0.5 text-[10px] ${badgeClass("neutral")}`}>
                                {platformLabels[entry.testCase.platform] ?? entry.testCase.platform}
                              </span>
                              {latestSt ? (
                                <span className={`rounded-full border px-2 py-0.5 text-[11px] ${badgeClass(latestSt.tone)}`}>
                                  最近：{latestSt.label}
                                </span>
                              ) : (
                                <span className="text-[11px] text-slate-400">尚未执行</span>
                              )}
                            </div>
                            <div className="mt-1 text-xs text-slate-500 flex flex-wrap gap-2">
                              {entry.testCase.module_path && (
                                <span className="text-slate-600">{entry.testCase.module_path}</span>
                              )}
                              {latest && (
                                <span className="truncate max-w-lg">
                                  · {formatExecutionMode(latest.mode).shortLabel} · {latest.device_name ?? latest.platform} · {latest.verdict}
                                </span>
                              )}
                            </div>
                          </div>
                        </div>
                        <div className="flex items-center gap-2 shrink-0">
                          {!activeDrillReq.isStandalone && (
                            <button
                              type="button"
                              onClick={() =>
                                setBatchModalState({
                                  requirementId: activeDrillReq.id,
                                  requirementTitle: activeDrillReq.title,
                                  cases: [entry.testCase],
                                })
                              }
                              className="inline-flex items-center gap-1 rounded-lg border border-blue-200 bg-blue-50 px-2.5 py-1 text-xs font-medium text-blue-700 hover:bg-blue-100"
                            >
                              <Play className="w-3 h-3" />
                              执行
                            </button>
                          )}
                          <button
                            type="button"
                            onClick={() => {
                              setDrillCaseId(entry.testCase.id);
                              if (latest) setSelectedRunId(latest.id);
                            }}
                            className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1 text-xs text-slate-700 hover:bg-slate-50"
                          >
                            报告 ({entry.runs.length})
                            <ChevronRight className="w-3 h-3" />
                          </button>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}

              {drillCaseTotalPages > 1 && (
                <div className="px-5 py-3 border-t border-slate-100 flex items-center justify-between text-xs text-slate-500">
                  <span>
                    第 {Math.min(drillCasePage, drillCaseTotalPages)} / {drillCaseTotalPages} 页（共 {filteredDrillCases.length} 条）
                  </span>
                  <div className="flex items-center gap-1.5">
                    <button
                      type="button"
                      disabled={drillCasePage <= 1}
                      onClick={() => setDrillCasePage((p) => Math.max(1, p - 1))}
                      className="rounded-lg border border-slate-200 p-1.5 hover:bg-slate-50 disabled:opacity-40"
                    >
                      <ChevronLeft className="w-3.5 h-3.5" />
                    </button>
                    <button
                      type="button"
                      disabled={drillCasePage >= drillCaseTotalPages}
                      onClick={() => setDrillCasePage((p) => Math.min(drillCaseTotalPages, p + 1))}
                      className="rounded-lg border border-slate-200 p-1.5 hover:bg-slate-50 disabled:opacity-40"
                    >
                      <ChevronRight className="w-3.5 h-3.5" />
                    </button>
                  </div>
                </div>
              )}
            </div>
          )}

          {/* Level 3: 选中用例的历史执行列表 + 完整白盒报告 */}
          {activeDrillReq && activeDrillCase && (
            <div className="grid grid-cols-1 lg:grid-cols-12 gap-5">
              <div className="lg:col-span-4 rounded-xl border border-slate-200 bg-white overflow-hidden">
                <div className="px-4 py-3 border-b border-slate-100 flex items-center justify-between">
                  <span className="text-sm font-semibold text-slate-900">
                    历史执行记录 ({activeDrillCase.runs.length})
                  </span>
                  {!activeDrillReq.isStandalone && (
                    <button
                      type="button"
                      onClick={() =>
                        setBatchModalState({
                          requirementId: activeDrillReq.id,
                          requirementTitle: activeDrillReq.title,
                          cases: [activeDrillCase.testCase],
                        })
                      }
                      className="inline-flex items-center gap-1 rounded-lg bg-blue-600 px-2.5 py-1 text-xs font-medium text-white hover:bg-blue-700"
                    >
                      <Play className="w-3 h-3" />
                      再次执行
                    </button>
                  )}
                </div>
                {activeDrillCase.runs.length === 0 ? (
                  <div className="p-8 text-center text-xs text-slate-400">
                    该用例尚无执行记录，点击右上角「再次执行」发起测试。
                  </div>
                ) : (
                  <div className="divide-y divide-slate-100 max-h-[60vh] overflow-y-auto">
                    {activeDrillCase.runs.map((r) => {
                      const st = formatRunStatus(r.status);
                      const modeBadge = formatExecutionMode(r.mode);
                      const active = selectedRunId === r.id;
                      return (
                        <div
                          key={r.id}
                          onClick={() => setSelectedRunId(r.id)}
                          className={`p-3.5 cursor-pointer transition ${
                            active ? "bg-blue-50/70" : "hover:bg-slate-50"
                          }`}
                        >
                          <div className="flex items-center justify-between gap-2">
                            <span className={`rounded-full border px-2 py-0.2 text-[11px] ${badgeClass(st.tone)}`}>
                              {st.label}
                            </span>
                            <span className={`rounded border px-1.5 py-0.2 text-[10px] ${badgeClass(modeBadge.tone)}`}>
                              {modeBadge.shortLabel}
                            </span>
                            <span className="ml-auto text-[11px] text-slate-400">
                              {formatDateTime(r.started_at)}
                            </span>
                          </div>
                          <div className="mt-1 text-xs text-slate-700 line-clamp-1">
                            {r.device_name || r.platform} · {r.verdict}
                          </div>
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>
              <div className="lg:col-span-8 rounded-xl border border-slate-200 bg-white p-5">
                {renderReportDetail(
                  activeDrillCase.runs.some((r) => r.id === detail?.run.id) ? detail : null,
                )}
              </div>
            </div>
          )}
        </div>
      ) : (
        /* ================================================================= */
        /* 视图 B：统一多平台 / 多设备执行控制台 + 运行历史 + 完整白盒报告     */
        /* ================================================================= */
        <div className="space-y-5">
          <form
            onSubmit={(e) => void handleExecuteBatch(e)}
            className="rounded-xl border border-slate-200 bg-white p-5 space-y-4 shadow-2xs"
          >
            {/* 1. 多选测试平台 */}
            <div className="space-y-1.5">
              <div className="text-xs font-semibold text-slate-800">
                1. 目标测试平台（支持多选，已选 {selectedPlatforms.length} 个）
              </div>
              <div className="flex flex-wrap gap-2">
                {ALL_PLATFORMS.map((plat) => {
                  const active = selectedPlatforms.includes(plat);
                  return (
                    <button
                      key={plat}
                      type="button"
                      onClick={() => togglePlatform(plat)}
                      className={`inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium transition ${
                        active
                          ? "border-blue-500 bg-blue-50 text-blue-700"
                          : "border-slate-200 bg-white text-slate-600 hover:bg-slate-50"
                      }`}
                    >
                      <DeviceSmallIcon platform={plat} />
                      {platformLabels[plat] ?? plat}
                    </button>
                  );
                })}
              </div>
            </div>

            {/* 2. Skydive 实时流 vs 屏幕截图模式选择 */}
            <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
              <button
                type="button"
                onClick={() => setPerceptionMode("realtime_stream")}
                className={`rounded-xl border p-3 text-left transition ${
                  perceptionMode === "realtime_stream"
                    ? "border-blue-500 bg-blue-50/70 ring-1 ring-blue-200"
                    : "border-slate-200 bg-white hover:bg-slate-50"
                }`}
              >
                <div className="flex items-center gap-1.5 text-xs font-semibold text-slate-900">
                  <Zap className="w-4 h-4 text-blue-600" />
                  Skydive 混合实时流模式（realtime_stream · 推荐）
                </div>
                <p className="mt-1 text-[11px] text-slate-500">
                  边缘持续实时流 + 8x8 dHash 静止帧去重 + 按需混合原生控件树，大幅降低等待延迟。
                </p>
              </button>
              <button
                type="button"
                onClick={() => setPerceptionMode("turn_based")}
                className={`rounded-xl border p-3 text-left transition ${
                  perceptionMode === "turn_based"
                    ? "border-blue-500 bg-blue-50/70 ring-1 ring-blue-200"
                    : "border-slate-200 bg-white hover:bg-slate-50"
                }`}
              >
                <div className="flex items-center gap-1.5 text-xs font-semibold text-slate-900">
                  <Camera className="w-4 h-4 text-emerald-600" />
                  屏幕截图 + 原生控件树模式（turn_based · 逐步精核）
                </div>
                <p className="mt-1 text-[11px] text-slate-500">
                  每步执行前后高清截图并提取完整控件树，适合复杂页面精细化逐帧核对。
                </p>
              </button>
            </div>

            {perceptionMode === "realtime_stream" && (
              <div className="grid grid-cols-1 sm:grid-cols-4 gap-3 text-xs rounded-lg border border-blue-100 bg-blue-50/40 p-3">
                <label className="space-y-1">
                  <span className="font-medium text-slate-700">Skydive 帧率 (FPS)</span>
                  <input
                    type="number"
                    min={1}
                    max={10}
                    value={streamFps}
                    onChange={(e) => setStreamFps(Number(e.target.value))}
                    className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs"
                  />
                </label>
                <label className="space-y-1">
                  <span className="font-medium text-slate-700">dHash 变化阈值 (bits)</span>
                  <input
                    type="number"
                    min={1}
                    max={16}
                    value={dhashThreshold}
                    onChange={(e) => setDhashThreshold(Number(e.target.value))}
                    className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs"
                  />
                </label>
                <label className="space-y-1">
                  <span className="font-medium text-slate-700">单任务最大步数</span>
                  <input
                    type="number"
                    min={1}
                    max={30}
                    value={maxSteps}
                    onChange={(e) => setMaxSteps(Number(e.target.value))}
                    className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs"
                  />
                </label>
                <label className="flex items-center gap-2 pt-5 text-slate-700">
                  <input
                    type="checkbox"
                    checked={hybridUiTree}
                    onChange={(e) => setHybridUiTree(e.target.checked)}
                  />
                  启用混合原生控件树
                </label>
              </div>
            )}

            {/* 3. 多选本机在线设备 */}
            {devices.length > 0 && (
              <div className="space-y-1.5">
                <div className="text-xs font-semibold text-slate-800">
                  2. 目标本机在线设备（支持多选，已选 {selectedDeviceRefs.length} 台）
                </div>
                <div className="flex flex-wrap gap-2">
                  {devices.map((dev) => {
                    const checked = selectedDeviceRefs.includes(dev.edge_ref);
                    return (
                      <label
                        key={dev.edge_ref}
                        className={`inline-flex items-center gap-2 rounded-lg border px-3 py-1.5 text-xs cursor-pointer transition ${
                          checked
                            ? "border-blue-500 bg-blue-50 text-blue-800"
                            : "border-slate-200 bg-white text-slate-700 hover:bg-slate-50"
                        }`}
                      >
                        <input
                          type="checkbox"
                          checked={checked}
                          onChange={() => toggleDeviceRef(dev.edge_ref)}
                        />
                        <DeviceSmallIcon platform={dev.platform} />
                        <span className="font-medium">{dev.display_name}</span>
                        <span className="text-[10px] text-slate-500">
                          ({platformLabels[dev.platform] ?? dev.platform})
                        </span>
                      </label>
                    );
                  })}
                </div>
              </div>
            )}

            {/* 移动端目标 App 包名预拉起（可选） */}
            {(consoleMobileDev ||
              selectedPlatforms.some((p) => p === "harmony" || p === "android")) && (
              <div className="rounded-lg border border-emerald-200 bg-emerald-50/40 p-3 space-y-2 text-xs">
                <div className="font-semibold text-emerald-950 flex items-center gap-1.5">
                  <Package className="w-3.5 h-3.5 text-emerald-600" />
                  移动端预拉起目标 App 包名（步骤 0 确定性启动，可选）
                </div>
                <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
                  <input
                    value={consoleAppBundle}
                    onChange={(e) => setConsoleAppBundle(e.target.value)}
                    placeholder="例如：com.yangcong345.math"
                    className="rounded-lg border border-emerald-200 bg-white px-3 py-1.5 text-xs font-mono"
                  />
                  {consoleInstalledApps.length > 0 && (
                    <select
                      value={consoleInstalledApps.includes(consoleAppBundle) ? consoleAppBundle : ""}
                      onChange={(e) => {
                        if (e.target.value) setConsoleAppBundle(e.target.value);
                      }}
                      className="rounded-lg border border-emerald-200 bg-white px-2.5 py-1.5 text-xs font-mono"
                    >
                      <option value="">从设备已安装应用中选择（{consoleInstalledApps.length} 项）...</option>
                      {consoleInstalledApps.map((pkg) => (
                        <option key={pkg} value={pkg}>
                          {pkg}
                        </option>
                      ))}
                    </select>
                  )}
                </div>
              </div>
            )}

            {/* 4. 关联需求 / 多选用例 / 目标描述 / Agent */}
            <div className="grid grid-cols-1 md:grid-cols-4 gap-3 text-xs">
              <label className="block space-y-1">
                <span className="font-medium text-slate-700">按需求筛选用例（可选）</span>
                <select
                  value={selectedReqId}
                  onChange={(e) => {
                    setSelectedReqId(e.target.value);
                    setConsoleModuleFilter("all");
                    setConsolePriorityFilter("all");
                    setSelectedCaseIds([]);
                  }}
                  className="w-full rounded-lg border border-slate-200 px-3 py-2 text-xs bg-white"
                >
                  <option value="">全部需求用例</option>
                  {requirements.map((r) => (
                    <option key={r.id} value={r.id}>
                      {r.title} ({r.cases.filter((c) => !c.archived).length} 条)
                    </option>
                  ))}
                </select>
              </label>

              <label className="block space-y-1">
                <span className="font-medium text-slate-700">执行 Agent（自动挂载 SKILL & MCP）</span>
                <select
                  value={selectedAgentId}
                  onChange={(e) => setSelectedAgentId(e.target.value)}
                  className="w-full rounded-lg border border-slate-200 px-3 py-2 text-xs bg-white"
                >
                  <option value="">默认生效自动化测试 Agent</option>
                  {enabledAgents.map((a) => (
                    <option key={a.id} value={a.id}>
                      {a.name}（{a.bound_skill_ids.length} SKILL / {a.bound_mcp_ids.length} MCP）
                    </option>
                  ))}
                </select>
                {(() => {
                  const ag =
                    enabledAgents.find((a) => a.id === selectedAgentId) ??
                    enabledAgents.find((a) => a.category === "test");
                  return ag ? (
                    <span className="text-[11px] text-emerald-700 inline-flex items-center gap-1 pt-0.5">
                      <Wrench className="w-3 h-3" />
                      挂载 {ag.bound_skill_ids.length} SKILL / {ag.bound_mcp_ids.length} MCP 服务
                    </span>
                  ) : null;
                })()}
              </label>

              <label className="block space-y-1">
                <span className="font-medium text-slate-700">Web / 浏览器目标 URL</span>
                <input
                  value={targetUrl}
                  onChange={(e) => setTargetUrl(e.target.value)}
                  placeholder="https://example.com"
                  className="w-full rounded-lg border border-slate-200 px-3 py-2 text-xs font-mono"
                />
              </label>

              {perceptionMode === "turn_based" && (
                <label className="block space-y-1">
                  <span className="font-medium text-slate-700">单任务最大步数</span>
                  <input
                    type="number"
                    min={1}
                    max={30}
                    value={maxSteps}
                    onChange={(e) => setMaxSteps(Number(e.target.value))}
                    className="w-full rounded-lg border border-slate-200 px-3 py-2 text-xs"
                  />
                </label>
              )}
            </div>

            {/* 关联阶段二测试数据造数账本（自动注入实造实体与多账号占位符，同设备按账号角色自动分组减少切号） */}
            <div className="rounded-lg border border-cyan-200 bg-cyan-50/40 p-3 space-y-1.5 text-xs">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="font-semibold text-cyan-950 flex items-center gap-1.5">
                  <Database className="w-3.5 h-3.5 text-cyan-700" />
                  关联阶段二测试数据造数账本（可选 · 自动注入多账号加密占位符并按账号角色分组编排）
                </span>
                {(() => {
                  const chosen = consoleDataPlans.find((p) => p.id === consoleDataPlanId);
                  return chosen?.feishu_doc_url ? (
                    <button
                      type="button"
                      onClick={() => void adapter.system.openExternalUrl(chosen.feishu_doc_url!)}
                      className="inline-flex items-center gap-1 text-[11px] text-cyan-700 hover:underline"
                    >
                      打开飞书账本
                      <ExternalLink className="w-3 h-3" />
                    </button>
                  ) : null;
                })()}
              </div>
              <select
                value={consoleDataPlanId}
                onChange={(e) => setConsoleDataPlanId(e.target.value)}
                className="w-full rounded-lg border border-cyan-200 bg-white px-3 py-1.5 text-xs"
              >
                <option value="">不关联造数账本（仅按用例自身描述执行）</option>
                {consoleDataPlans.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.name}（{p.environment} · 就绪 {p.ready_items}/{p.total_items} ·{" "}
                    {p.account_bindings.length} 角色）
                  </option>
                ))}
              </select>
            </div>

            {/* 多选用例胶囊列表（支持按模块与优先级快速筛选） */}
            {casesInSelectedReq.length > 0 && (
              <div className="space-y-2">
                <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="font-medium text-slate-700">
                      选择待执行测试用例（已选 {selectedCaseIds.length} / 当前筛选 {filteredConsoleCases.length} 条）
                    </span>
                    {consoleModules.length > 1 && (
                      <select
                        value={consoleModuleFilter}
                        onChange={(e) => setConsoleModuleFilter(e.target.value)}
                        className="rounded-md border border-slate-200 bg-white px-2 py-0.5 text-[11px]"
                      >
                        <option value="all">全部模块</option>
                        {consoleModules.map((m) => (
                          <option key={m} value={m}>
                            {m}
                          </option>
                        ))}
                      </select>
                    )}
                    <select
                      value={consolePriorityFilter}
                      onChange={(e) => setConsolePriorityFilter(e.target.value)}
                      className="rounded-md border border-slate-200 bg-white px-2 py-0.5 text-[11px]"
                    >
                      <option value="all">全部优先级</option>
                      <option value="P0">仅 P0</option>
                      <option value="P1">仅 P1</option>
                      <option value="P2">仅 P2</option>
                    </select>
                  </div>
                  <button
                    type="button"
                    onClick={() => {
                      const ids = filteredConsoleCases.map((c) => c.id);
                      const allOn = ids.length > 0 && ids.every((id) => selectedCaseIds.includes(id));
                      setSelectedCaseIds(allOn ? [] : ids);
                    }}
                    className="text-blue-600 hover:underline"
                  >
                    {selectedCaseIds.length > 0 ? "清空勾选" : `全选当前筛选 (${filteredConsoleCases.length})`}
                  </button>
                </div>
                <div className="flex flex-wrap gap-1.5 max-h-32 overflow-y-auto rounded-lg border border-slate-200 bg-slate-50/50 p-2">
                  {filteredConsoleCases.map((c) => {
                    const checked = selectedCaseIds.includes(c.id);
                    return (
                      <button
                        key={c.id}
                        type="button"
                        onClick={() => toggleCaseSelection(c.id)}
                        className={`inline-flex items-center gap-1 rounded-md border px-2 py-1 text-[11px] transition ${
                          checked
                            ? "border-blue-500 bg-blue-50 text-blue-800 font-medium"
                            : "border-slate-200 bg-white text-slate-600 hover:bg-slate-50"
                        }`}
                      >
                        <span className="font-mono text-blue-600">{c.acceptance_id}</span>
                        <span className="max-w-[220px] truncate">{c.title}</span>
                        <span className="text-[10px] text-slate-400">({c.priority})</span>
                      </button>
                    );
                  })}
                </div>
              </div>
            )}

            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">
                自然语言测试目标（未勾选具体用例时必填，支持启动指定 App、多步交互与断言）
              </span>
              <input
                value={customGoal}
                onChange={(e) => setCustomGoal(e.target.value)}
                placeholder="例如：启动洋葱学园 APP（com.yangcong345.math），进入发现页点击「洋葱视频」并向上滑动浏览列表"
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm"
              />
            </label>

            <div className="flex flex-wrap items-center justify-between gap-3">
              <label className="inline-flex items-center gap-1.5 text-xs text-slate-600 cursor-pointer">
                <input
                  type="checkbox"
                  checked={consoleStopOnFailure}
                  onChange={(e) => setConsoleStopOnFailure(e.target.checked)}
                />
                单设备快停模式（遇失败跳过该设备剩余用例）
              </label>
              <button
                type="submit"
                disabled={running}
                className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-4 py-2 text-sm font-medium text-white hover:bg-blue-700 disabled:opacity-50"
              >
                {running ? <Loader2 className="w-4 h-4 animate-spin" /> : <Play className="w-4 h-4" />}
                {running
                  ? "正在提交后台批次..."
                  : `后台启动测试（${perceptionMode === "realtime_stream" ? "Skydive 实时流" : "屏幕截图"}）`}
              </button>
            </div>
          </form>

          {/* 左右分栏：历史记录 + 完整白盒报告 */}
          <div className="grid grid-cols-1 lg:grid-cols-12 gap-5">
            <div className="lg:col-span-4 rounded-xl border border-slate-200 bg-white overflow-hidden">
              <div className="px-4 py-3 border-b border-slate-100 space-y-2.5">
                <div className="flex items-center justify-between">
                  <span className="text-sm font-semibold text-slate-900">测试执行历史</span>
                  <span className="text-xs text-slate-400">
                    {filteredRuns.length}/{runs.length} 条
                  </span>
                </div>
                <div className="flex flex-wrap items-center gap-1.5">
                  {(
                    [
                      ["all", "全部"],
                      ["passed", "通过"],
                      ["failed", "未通过"],
                    ] as const
                  ).map(([k, label]) => (
                    <button
                      key={k}
                      type="button"
                      onClick={() => setStatusFilter(k)}
                      className={`rounded-lg px-2 py-1 text-[11px] font-medium transition ${
                        statusFilter === k
                          ? "bg-blue-600 text-white"
                          : "bg-slate-100 text-slate-600 hover:bg-slate-200"
                      }`}
                    >
                      {label}
                    </button>
                  ))}
                  <select
                    value={modeFilter}
                    onChange={(e) =>
                      setModeFilter(
                        e.target.value as "all" | "realtime_stream" | "turn_based" | "web_playwright",
                      )
                    }
                    className="ml-auto rounded-lg border border-slate-200 bg-white px-2 py-1 text-[11px]"
                  >
                    <option value="all">全部模式</option>
                    <option value="realtime_stream">Skydive 实时流</option>
                    <option value="turn_based">屏幕截图</option>
                    <option value="web_playwright">Playwright Web</option>
                  </select>
                </div>
                {runs.length > 0 && (
                  <div className="relative">
                    <Search className="w-3.5 h-3.5 text-slate-400 absolute left-2.5 top-2" />
                    <input
                      value={runSearch}
                      onChange={(e) => setRunSearch(e.target.value)}
                      placeholder="搜索测试名称、平台或设备..."
                      className="w-full rounded-lg border border-slate-200 bg-slate-50 pl-8 pr-2.5 py-1.5 text-xs outline-none focus:border-blue-400 focus:bg-white"
                    />
                  </div>
                )}
              </div>
              {filteredRuns.length === 0 ? (
                <div className="p-8 text-center text-xs text-slate-400 space-y-2">
                  <FlaskConical className="w-7 h-7 text-slate-300 mx-auto" />
                  <div>{runs.length === 0 ? "暂无自动化测试记录" : "无符合筛选条件的记录"}</div>
                </div>
              ) : (
                <div className="divide-y divide-slate-100 max-h-[68vh] overflow-y-auto">
                  {filteredRuns.map((r) => {
                    const st = formatRunStatus(r.status);
                    const modeMeta = formatExecutionMode(r.mode);
                    const selected = selectedRunId === r.id;
                    return (
                      <div
                        key={r.id}
                        onClick={() => setSelectedRunId(r.id)}
                        className={`p-3.5 cursor-pointer transition ${
                          selected ? "bg-blue-50/70" : "hover:bg-slate-50"
                        }`}
                      >
                        <div className="flex items-start justify-between gap-2">
                          <div className="text-sm font-medium text-slate-900 line-clamp-1">
                            {r.name}
                          </div>
                          <button
                            type="button"
                            onClick={(e) => {
                              e.stopPropagation();
                              setConfirmDeleteRun(r);
                            }}
                            title="删除记录"
                            className="rounded p-1 text-slate-400 hover:bg-rose-50 hover:text-rose-600 shrink-0"
                          >
                            <Trash2 className="w-3.5 h-3.5" />
                          </button>
                        </div>
                        <div className="mt-1.5 flex items-center gap-1.5 flex-wrap text-[11px]">
                          <span className={`rounded-full border px-2 py-0.2 ${badgeClass(st.tone)}`}>
                            {st.label}
                          </span>
                          <span className={`rounded border px-1.5 py-0.2 text-[10px] ${badgeClass(modeMeta.tone)}`}>
                            {modeMeta.shortLabel}
                          </span>
                          <span className="text-slate-500 truncate max-w-[120px]">
                            {r.device_name || r.platform}
                          </span>
                          <span className="ml-auto text-slate-400">
                            {formatDateTime(r.started_at)}
                          </span>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>

            <div className="lg:col-span-8 rounded-xl border border-slate-200 bg-white p-5">
              {renderReportDetail(detail)}
            </div>
          </div>
        </div>
      )}

      {/* 截图放大预览弹窗 */}
      {lightboxImg && (
        <div
          role="dialog"
          aria-modal="true"
          className="fixed inset-0 z-50 bg-slate-950/80 flex items-center justify-center p-6"
          onClick={() => setLightboxImg(null)}
        >
          <div
            className="relative max-w-5xl max-h-[92vh] bg-slate-900 rounded-2xl overflow-hidden border border-slate-700 shadow-2xl"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="px-4 py-2.5 bg-slate-950/80 border-b border-slate-800 flex items-center justify-between text-xs text-slate-200">
              <span>{lightboxImg.caption}</span>
              <button
                type="button"
                onClick={() => setLightboxImg(null)}
                className="rounded-lg p-1 text-slate-400 hover:bg-slate-800 hover:text-white"
              >
                <X className="w-4 h-4" />
              </button>
            </div>
            <img
              src={lightboxImg.src}
              alt={lightboxImg.caption}
              className="max-h-[82vh] w-auto object-contain mx-auto"
            />
          </div>
        </div>
      )}

      <ConfirmDialog
        open={confirmDeleteRun !== null}
        title={`删除测试执行记录「${confirmDeleteRun?.name ?? ""}」？`}
        description="删除后该记录的步骤轨迹与关联展示将被移除，此操作不可撤销。"
        onCancel={() => setConfirmDeleteRun(null)}
        onConfirm={() => confirmDeleteRun && void handleDeleteRun(confirmDeleteRun.id)}
      />

      {batchModalState && (
        <AgentBatchRunModal
          requirementId={batchModalState.requirementId}
          requirementTitle={batchModalState.requirementTitle}
          cases={batchModalState.cases}
          agents={agents}
          defaultAppBundle={batchModalState.defaultAppBundle}
          onClose={() => setBatchModalState(null)}
          onBatchStarted={(batch) => {
            setBatchModalState(null);
            pushToast(
              "success",
              `已启动后台批量自动化测试「${batch.name}」（共 ${batch.total_items} 项），实时进度已在顶部展示`,
            );
            void loadRunsAndDevices();
          }}
        />
      )}
    </div>
  );
}
