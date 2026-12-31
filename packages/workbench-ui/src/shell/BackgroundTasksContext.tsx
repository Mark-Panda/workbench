import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react";
import type {
  RequirementImportJob,
  TestBatchSummary,
  TestDataPlan,
} from "../lib/types";
import { usePlatformAdapter } from "../platform/PlatformContext";

export interface PlanProgressLogEntry {
  time: string;
  stage: string;
  percent: number;
  message: string;
  detail?: string | null;
}

export interface PlanProgressState {
  requirementId: string;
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

interface BackgroundTasksContextValue {
  importJobs: RequirementImportJob[];
  runningPlans: TestDataPlan[];
  runningBatches: TestBatchSummary[];
  planProgressByReq: Record<string, PlanProgressState>;
  activeCount: number;
  refreshTasks: () => Promise<void>;
  startPlanProgress: (requirementId: string, message?: string) => void;
  finishPlanProgress: (requirementId: string, ok: boolean, message: string) => void;
  clearPlanProgress: (requirementId: string) => void;
}

const BackgroundTasksContext = createContext<BackgroundTasksContextValue | null>(null);

export function BackgroundTasksProvider({ children }: { children: ReactNode }) {
  const adapter = usePlatformAdapter();
  const [importJobs, setImportJobs] = useState<RequirementImportJob[]>([]);
  const [runningPlans, setRunningPlans] = useState<TestDataPlan[]>([]);
  const [runningBatches, setRunningBatches] = useState<TestBatchSummary[]>([]);
  const [planProgressByReq, setPlanProgressByReq] = useState<Record<string, PlanProgressState>>({});

  const refreshTasks = useCallback(async () => {
    try {
      const [jobs, plans, batches] = await Promise.all([
        adapter.requirements.listImportJobs().catch(() => [] as RequirementImportJob[]),
        adapter.testData.listPlans(null).catch(() => [] as TestDataPlan[]),
        adapter.testRuns.listBatches(20).catch(() => [] as TestBatchSummary[]),
      ]);
      setImportJobs(jobs);
      setRunningPlans(plans.filter((p) => p.status === "running"));
      setRunningBatches(batches.filter((b) => b.status === "running"));
    } catch {
      // 非 Tauri 环境忽略
    }
  }, [adapter]);

  useEffect(() => {
    void refreshTasks();
  }, [refreshTasks]);

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    void adapter.events
      .subscribe((evt) => {
        if (!active) return;
        if (evt.type === "data_changed") {
          if (
            evt.domain === "requirement_jobs" ||
            evt.domain === "requirements" ||
            evt.domain === "test_data" ||
            evt.domain === "test_runs"
          ) {
            void refreshTasks();
          }
        } else if (evt.type === "test_data_plan_progress") {
          const now = Date.now();
          setPlanProgressByReq((prev) => {
            const cur = prev[evt.requirement_id];
            const startedAt = cur?.startedAt ?? now;
            const entry: PlanProgressLogEntry = {
              time: formatTimeShort(now),
              stage: evt.stage,
              percent: evt.percent,
              message: evt.message,
              detail: evt.detail ?? null,
            };
            const prevLogs = cur?.logs ?? [];
            const last = prevLogs[prevLogs.length - 1];
            const logs =
              last && last.message === entry.message && last.percent === entry.percent
                ? prevLogs
                : [...prevLogs.slice(-24), entry];
            return {
              ...prev,
              [evt.requirement_id]: {
                requirementId: evt.requirement_id,
                active: evt.stage !== "done" && evt.stage !== "failed",
                stage: evt.stage,
                percent: evt.percent,
                message: evt.message,
                startedAt,
                logs,
              },
            };
          });
        }
      })
      .then((fn) => {
        if (active) unlisten = fn;
        else fn();
      });
    return () => {
      active = false;
      unlisten?.();
    };
  }, [adapter, refreshTasks]);

  const activeImportsCount = useMemo(
    () => importJobs.filter((j) => j.state === "queued" || j.state === "running").length,
    [importJobs],
  );
  const activePlanGenCount = useMemo(
    () => Object.values(planProgressByReq).filter((p) => p.active).length,
    [planProgressByReq],
  );
  const activeCount =
    activeImportsCount + activePlanGenCount + runningPlans.length + runningBatches.length;

  useEffect(() => {
    if (activeCount === 0) return;
    const timer = window.setInterval(() => {
      void refreshTasks();
    }, 2500);
    return () => window.clearInterval(timer);
  }, [activeCount, refreshTasks]);

  const startPlanProgress = useCallback(
    (requirementId: string, message = "正在初始化 AI 造数规划任务...") => {
      const startedAt = Date.now();
      setPlanProgressByReq((prev) => ({
        ...prev,
        [requirementId]: {
          requirementId,
          active: true,
          stage: "loading_context",
          percent: 3,
          message,
          startedAt,
          logs: [
            {
              time: formatTimeShort(startedAt),
              stage: "loading_context",
              percent: 3,
              message,
            },
          ],
        },
      }));
    },
    [],
  );

  const finishPlanProgress = useCallback(
    (requirementId: string, ok: boolean, message: string) => {
      const now = Date.now();
      setPlanProgressByReq((prev) => {
        const cur = prev[requirementId];
        if (!cur) return prev;
        return {
          ...prev,
          [requirementId]: {
            ...cur,
            active: false,
            stage: ok ? "done" : "failed",
            percent: ok ? 100 : cur.percent,
            message,
            logs: [
              ...cur.logs.slice(-24),
              {
                time: formatTimeShort(now),
                stage: ok ? "done" : "failed",
                percent: ok ? 100 : cur.percent,
                message,
              },
            ],
          },
        };
      });
    },
    [],
  );

  const clearPlanProgress = useCallback((requirementId: string) => {
    setPlanProgressByReq((prev) => {
      if (!prev[requirementId]) return prev;
      const next = { ...prev };
      delete next[requirementId];
      return next;
    });
  }, []);

  const value = useMemo<BackgroundTasksContextValue>(
    () => ({
      importJobs,
      runningPlans,
      runningBatches,
      planProgressByReq,
      activeCount,
      refreshTasks,
      startPlanProgress,
      finishPlanProgress,
      clearPlanProgress,
    }),
    [
      importJobs,
      runningPlans,
      runningBatches,
      planProgressByReq,
      activeCount,
      refreshTasks,
      startPlanProgress,
      finishPlanProgress,
      clearPlanProgress,
    ],
  );

  return (
    <BackgroundTasksContext.Provider value={value}>
      {children}
    </BackgroundTasksContext.Provider>
  );
}

export function useBackgroundTasks(): BackgroundTasksContextValue {
  const ctx = useContext(BackgroundTasksContext);
  if (!ctx) {
    throw new Error("useBackgroundTasks must be used inside BackgroundTasksProvider");
  }
  return ctx;
}
