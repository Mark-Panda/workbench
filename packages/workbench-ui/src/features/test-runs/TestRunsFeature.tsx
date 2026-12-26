import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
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
  ZoomIn,
  X,
  Globe,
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
  FrozenItemReport,
  MyPermissions,
  ReviewedCaseListItem,
  RunReport,
  RunSummary,
} from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";

interface TestRunsFeatureProps {
  api: WorkbenchApiClient;
  projectId: string;
  permissions: MyPermissions | null;
}

type StreamState = "idle" | "connected" | "reconnecting" | "revoked";
type ReportTab = "agent" | "web";
type ItemFilter = "all" | "passed" | "failed";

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

function classifyAgentRunOutcome(run: DeviceAgentRun): {
  kind: "passed" | "partial" | "running" | "failed";
  label: string;
  detailLabel: string;
  tone: "emerald" | "amber" | "blue" | "rose";
} {
  if (run.status === "running") {
    return { kind: "running", label: "运行中", detailLabel: "执行中", tone: "blue" };
  }
  if (run.status !== "completed") {
    return { kind: "failed", label: "未通过", detailLabel: "验收未通过", tone: "rose" };
  }
  const v = run.verdict ?? "";
  if (/未完全达成|未达成|未通过|失败|部分通过/.test(v)) {
    return {
      kind: "partial",
      label: "部分通过",
      detailLabel: "部分通过（含未达成项）",
      tone: "amber",
    };
  }
  return { kind: "passed", label: "通过", detailLabel: "验收通过", tone: "emerald" };
}

export function TestRunsFeature({ api, projectId, permissions }: TestRunsFeatureProps) {
  const adapter = usePlatformAdapter();
  const [activeTab, setActiveTab] = useState<ReportTab>("agent");

  // --- Cloud Agent Device / PC Runs ---
  const [agentRuns, setAgentRuns] = useState<DeviceAgentRun[]>([]);
  const [selectedAgentRunId, setSelectedAgentRunId] = useState<string | null>(null);
  const [agentRunDetail, setAgentRunDetail] = useState<DeviceAgentRun | null>(null);
  const [loadingAgentRuns, setLoadingAgentRuns] = useState(true);
  const [agentStepFilter, setAgentStepFilter] = useState<ItemFilter>("all");
  const [agentArtUrls, setAgentArtUrls] = useState<Record<string, string>>({});
  const agentArtUrlsRef = useRef<Record<string, string>>({});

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

  const loadAgentRuns = useCallback(
    async (signal?: AbortSignal) => {
      setLoadingAgentRuns(true);
      try {
        const list = await api.listDeviceAgentRuns(projectId, signal);
        if (!signal?.aborted) {
          setAgentRuns(list);
          setSelectedAgentRunId((prev) =>
            prev && list.some((r) => r.id === prev) ? prev : (list[0]?.id ?? null),
          );
          if (list.length === 0) {
            setActiveTab("web");
          }
        }
      } catch {
        // ignore if unavailable
      } finally {
        if (!signal?.aborted) setLoadingAgentRuns(false);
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
    setRuns([]);
    setAgentRuns([]);
    setSelectedRunId(null);
    setSelectedAgentRunId(null);
    setAgentRunDetail(null);
    setDetailRun(null);
    setReport(null);
    clearEvidenceUrls();
    clearAgentArtUrls();

    void Promise.all([
      loadAgentRuns(controller.signal),
      loadRuns(null, false, controller.signal),
    ]);
    return () => {
      controller.abort();
      clearEvidenceUrls();
      clearAgentArtUrls();
    };
  }, [projectId, loadAgentRuns, loadRuns, clearEvidenceUrls, clearAgentArtUrls]);

  // Load selected Cloud Agent Run detail + auto-fetch its proof screenshots
  useEffect(() => {
    if (!selectedAgentRunId) {
      setAgentRunDetail(null);
      return;
    }
    const controller = new AbortController();
    clearAgentArtUrls();
    void (async () => {
      try {
        const detail = await api.getDeviceAgentRun(projectId, selectedAgentRunId, controller.signal);
        if (controller.signal.aborted) return;
        setAgentRunDetail(detail);

        const artIds: string[] = [];
        for (const st of detail.steps ?? []) {
          if (st.before_artifact_id) artIds.push(st.before_artifact_id);
          if (st.after_artifact_id) artIds.push(st.after_artifact_id);
        }
        await Promise.all(
          artIds.map(async (aid) => {
            try {
              const url = await api.fetchDeviceAgentArtifactBlobUrl(
                projectId,
                detail.id,
                aid,
              );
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
      } catch {
        // ignore transient error
      }
    })();
    return () => {
      controller.abort();
    };
  }, [api, projectId, selectedAgentRunId, clearAgentArtUrls]);

  const [resyncNonce, setResyncNonce] = useState(0);

  useEffect(() => {
    if (!selectedRunId) {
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

        // 自动预加载该报告中所有图片证据，让业务证明截图直接可见
        if (canDownloadEvidence) {
          const imgIds = new Set<string>();
          for (const ev of rep.evidence) {
            if (ev.content_type.startsWith("image/")) imgIds.add(ev.artifact_id);
          }
          for (const it of rep.items ?? []) {
            if (it.artifact_id) imgIds.add(it.artifact_id);
          }
          for (const aid of imgIds) {
            void api
              .fetchAuthorizedArtifactBlobUrl(projectId, aid, controller.signal)
              .then((blobUrl) => {
                if (!controller.signal.aborted) {
                  evidenceUrlsRef.current[aid] = blobUrl;
                  setEvidenceUrls({ ...evidenceUrlsRef.current });
                } else {
                  URL.revokeObjectURL(blobUrl);
                }
              })
              .catch(() => undefined);
          }
        }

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
                    if (!controller.signal.aborted) setReport(updatedReport);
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
  }, [adapter, api, projectId, selectedRunId, resyncNonce, clearEvidenceUrls, canDownloadEvidence]);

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
      setActiveTab("web");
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

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-xl font-semibold text-slate-900">测试运行与报告中心</h2>
          <p className="text-sm text-slate-500 mt-0.5">
            完整呈现业务测试场景、通过与失败项具体明细、断言判定依据，以及可直接核验的实拍证据截图。
          </p>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => {
              void loadAgentRuns();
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

      {/* 双视图切换 Tab */}
      <div className="flex flex-wrap items-center gap-2 border-b border-slate-200 pb-3">
        <button
          type="button"
          onClick={() => setActiveTab("agent")}
          className={`inline-flex items-center gap-2 rounded-lg px-3.5 py-2 text-xs font-semibold transition ${
            activeTab === "agent"
              ? "bg-blue-600 text-white shadow-xs"
              : "bg-white border border-slate-200 text-slate-700 hover:bg-slate-50"
          }`}
        >
          <Bot className="w-4 h-4" />
          云端 Agent 真机 / PC 实测报告（{agentRuns.length}）
        </button>
        <button
          type="button"
          onClick={() => setActiveTab("web")}
          className={`inline-flex items-center gap-2 rounded-lg px-3.5 py-2 text-xs font-semibold transition ${
            activeTab === "web"
              ? "bg-blue-600 text-white shadow-xs"
              : "bg-white border border-slate-200 text-slate-700 hover:bg-slate-50"
          }`}
        >
          <Globe className="w-4 h-4" />
          确定性 Web 回归报告（{runs.length}）
        </button>
      </div>

      {listError && (
        <div
          role="alert"
          className="rounded-lg border border-rose-200 bg-rose-50 px-4 py-3 text-sm text-rose-700"
        >
          {listError}
        </div>
      )}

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

      {/* ================= TAB 1: 云端 Agent 真机 / PC 实测报告 ================= */}
      {activeTab === "agent" ? (
        <div className="grid grid-cols-1 lg:grid-cols-12 gap-6">
          <div className="lg:col-span-4 rounded-xl border border-slate-200 bg-white overflow-hidden">
            <div className="px-4 py-3 border-b border-slate-100 text-xs font-semibold text-slate-600">
              云端 Agent 实测记录（{agentRuns.length}）
            </div>
            {loadingAgentRuns && agentRuns.length === 0 ? (
              <div className="p-8 text-center text-xs text-slate-500">正在加载实测报告...</div>
            ) : agentRuns.length === 0 ? (
              <div className="p-8 text-center text-xs text-slate-500">
                暂无云端 Agent 驱动记录，请从「Agent 智能体」或「设备管理」发起实测。
              </div>
            ) : (
              <div className="divide-y divide-slate-100 max-h-[760px] overflow-y-auto">
                {agentRuns.map((r) => {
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
                        <span className="text-xs font-semibold text-slate-900 line-clamp-2">
                          {r.test_case_title ?? r.goal}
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
                        {r.agent_name && (
                          <span className="rounded bg-indigo-50 px-1.5 py-0.5 text-indigo-700">
                            {r.agent_name}
                          </span>
                        )}
                        <span className="rounded bg-slate-100 px-1.5 py-0.5 text-slate-600">
                          {r.mode === "realtime_stream" ? "Skydive 混合/实时流" : "图片 + 控件树"}
                        </span>
                        <span className="ml-auto text-slate-400">
                          {formatDateTime(r.started_at)}
                        </span>
                      </div>
                    </button>
                  );
                })}
              </div>
            )}
          </div>

          <div className="lg:col-span-8 space-y-4">
            {agentRunDetail ? (
              <div className="rounded-xl border border-slate-200 bg-white p-6 space-y-5">
                {/* 报告头部与结论卡 */}
                <div className="space-y-3 border-b border-slate-100 pb-4">
                  {(() => {
                    const detailOc = classifyAgentRunOutcome(agentRunDetail);
                    return (
                      <>
                        <div className="flex flex-wrap items-center gap-2">
                          <h3 className="text-base font-semibold text-slate-900">
                            {agentRunDetail.test_case_title ?? "云端 Agent 自主实测报告"}
                          </h3>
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
                              执行 Agent：{agentRunDetail.agent_name}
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

                        {/* 业务内容摘要 */}
                        <div className="rounded-lg border border-slate-200 bg-slate-50 p-3.5 space-y-1.5 text-xs">
                          <div className="font-semibold text-slate-800 flex items-center gap-1.5">
                            <FileCheck2 className="w-3.5 h-3.5 text-blue-600" />
                            具体测试业务内容与验收步骤
                          </div>
                          <p className="text-slate-700 leading-relaxed whitespace-pre-wrap">
                            {agentRunDetail.goal}
                          </p>
                        </div>

                        {/* 最终通过/失败证明结论 */}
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
                                ? "✅ 通过结论与核验证明"
                                : detailOc.kind === "partial"
                                  ? "⚠️ 部分通过（含未达成项与核验证明）"
                                  : "❌ 失败原因与阻断定位"}
                            </div>
                            <p className="leading-relaxed">{agentRunDetail.verdict}</p>
                          </div>
                        )}
                      </>
                    );
                  })()}

                  {/* 量化指标栏 */}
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
                </div>

                {/* 步骤成败筛选器 */}
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <h4 className="text-xs font-semibold text-slate-800">
                    逐步骤业务执行轨迹与实拍截图证明
                  </h4>
                  <div className="flex items-center gap-1.5 text-xs">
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
                          <span className="text-[11px] text-slate-400">{st.duration_ms} ms</span>
                        </div>

                        <p className="text-slate-800">
                          <span className="font-medium text-slate-600">业务推理与判断：</span>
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

                        {(beforeSrc || afterSrc) && (
                          <div className="grid grid-cols-1 sm:grid-cols-2 gap-3 pt-1">
                            {beforeSrc && (
                              <div className="space-y-1">
                                <div className="text-[11px] text-slate-500">执行前实拍证据</div>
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
                                <div className="text-[11px] text-slate-500">执行后实拍证据</div>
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
                请从左侧选择一条云端 Agent 实测记录查看完整业务过程与实拍证明。
              </div>
            )}
          </div>
        </div>
      ) : (
        /* ================= TAB 2: 确定性 Web 回归报告 ================= */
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

                {/* 逐用例业务内容、成功/失败明细与证明截图 */}
                <div className="space-y-3">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <h4 className="text-xs font-semibold text-slate-800">
                      逐用例业务验证明细与截图证明
                    </h4>
                    <div className="flex items-center gap-1.5">
                      {(
                        [
                          { k: "all", label: `全部 (${webItems.length})` },
                          { k: "passed", label: `✅ 通过 (${webPassedItems.length})` },
                          { k: "failed", label: `❌ 失败/异常 (${webFailedItems.length})` },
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

                            {/* 业务测试目标与断言标准 */}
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

                            {/* 具体判定依据 / 失败原因 */}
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
                                {item.verdict_reason}
                              </div>
                            )}

                            {/* 环境指纹 */}
                            {item.environment_fingerprint &&
                              Object.keys(item.environment_fingerprint).length > 0 && (
                                <div className="text-[11px] font-mono text-slate-500 bg-slate-100/80 rounded px-2.5 py-1.5 break-all">
                                  环境指纹：{JSON.stringify(item.environment_fingerprint)}
                                </div>
                              )}

                            {/* 关联证明截图直接内联展示 */}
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
