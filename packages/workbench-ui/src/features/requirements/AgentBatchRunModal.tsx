import { useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import {
  AlertTriangle,
  Bot,
  Camera,
  CheckCircle2,
  Database,
  ExternalLink,
  Globe,
  Laptop,
  Loader2,
  Package,
  Play,
  ShieldCheck,
  Smartphone,
  Wrench,
  X,
  Zap,
} from "lucide-react";
import { badgeClass, formatError, platformLabels } from "../../lib/labels";
import type {
  AgentItem,
  DeviceAgentMode,
  LocalDeviceSummary,
  TestBatchSummary,
  TestCaseItem,
  TestDataPlan,
} from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";

interface AgentBatchRunModalProps {
  requirementId?: string | null;
  requirementTitle?: string | null;
  initialDataPlanId?: string | null;
  cases: TestCaseItem[];
  agents: AgentItem[];
  defaultAppBundle?: string | null;
  onClose: () => void;
  onBatchStarted?: (batch: TestBatchSummary) => void;
}

const ALL_PLATFORMS = [
  "web",
  "harmony",
  "android",
  "ios",
  "desktop_macos",
  "desktop_windows",
  "desktop_linux",
] as const;

function DeviceMiniIcon({ platform }: { platform: string }) {
  if (platform === "harmony" || platform === "android" || platform === "ios") {
    return <Smartphone className="w-3.5 h-3.5 text-emerald-600 shrink-0" />;
  }
  if (platform.startsWith("desktop_")) {
    return <Laptop className="w-3.5 h-3.5 text-indigo-600 shrink-0" />;
  }
  return <Globe className="w-3.5 h-3.5 text-blue-600 shrink-0" />;
}

function topModuleOf(tc: TestCaseItem): string {
  const first = (tc.module_path || "未分组模块").split("/")[0]?.trim();
  return first || "未分组模块";
}

export function AgentBatchRunModal({
  requirementId,
  requirementTitle,
  initialDataPlanId,
  cases,
  agents,
  defaultAppBundle,
  onClose,
  onBatchStarted,
}: AgentBatchRunModalProps) {
  const adapter = usePlatformAdapter();
  const returnFocusRef = useRef<HTMLElement | null>(null);
  const enabledAgents = useMemo(() => agents.filter((a) => a.enabled), [agents]);
  const activeCases = useMemo(() => cases.filter((c) => !c.archived), [cases]);

  // 模块与优先级快速裁剪（面向百条级长需求精准圈选）
  const moduleOptions = useMemo(() => {
    const counts = new Map<string, number>();
    for (const c of activeCases) {
      const m = topModuleOf(c);
      counts.set(m, (counts.get(m) ?? 0) + 1);
    }
    return Array.from(counts.entries());
  }, [activeCases]);

  const [moduleFilter, setModuleFilter] = useState<string>("all");
  const [priorityFilter, setPriorityFilter] = useState<string>("all");

  const effectiveCases = useMemo(
    () =>
      activeCases.filter((c) => {
        if (moduleFilter !== "all" && topModuleOf(c) !== moduleFilter) return false;
        if (priorityFilter !== "all" && c.priority !== priorityFilter) return false;
        return true;
      }),
    [activeCases, moduleFilter, priorityFilter],
  );

  const [devices, setDevices] = useState<LocalDeviceSummary[]>([]);
  const [loadingDevices, setLoadingDevices] = useState(true);
  const [installedApps, setInstalledApps] = useState<string[]>([]);
  const [loadingApps, setLoadingApps] = useState(false);
  const [dataPlans, setDataPlans] = useState<TestDataPlan[]>([]);
  const [selectedDataPlanId, setSelectedDataPlanId] = useState<string>(initialDataPlanId ?? "");

  const [selectedAgentId, setSelectedAgentId] = useState<string>(
    enabledAgents.find((a) => a.category === "test")?.id ?? enabledAgents[0]?.id ?? "",
  );
  const [selectedPlatforms, setSelectedPlatforms] = useState<string[]>(() => {
    const uniq = Array.from(new Set(activeCases.map((c) => c.platform).filter(Boolean)));
    return uniq.length > 0 ? uniq : ["web"];
  });
  const [selectedDeviceRefs, setSelectedDeviceRefs] = useState<string[]>([]);
  const [targetAppBundle, setTargetAppBundle] = useState(defaultAppBundle ?? "");
  const [mode, setMode] = useState<DeviceAgentMode>("realtime_stream");
  const [maxSteps, setMaxSteps] = useState(22);
  const [streamFps, setStreamFps] = useState(3);
  const [dhashThreshold, setDhashThreshold] = useState(4);
  const [hybridUiTree, setHybridUiTree] = useState(true);
  const [stopOnFailure, setStopOnFailure] = useState(false);
  const [fallbackTargetUrl, setFallbackTargetUrl] = useState(
    activeCases.find((c) => c.target_url)?.target_url ?? "",
  );

  const [submitting, setSubmitting] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  // Esc 快捷键与焦点恢复
  useEffect(() => {
    if (document.activeElement instanceof HTMLElement) {
      returnFocusRef.current = document.activeElement;
    }
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("keydown", onKey);
      const t = returnFocusRef.current;
      if (t && document.contains(t)) t.focus();
    };
  }, [onClose]);

  useEffect(() => {
    let active = true;
    setLoadingDevices(true);
    void adapter.devices
      .listLocalDevices()
      .then((list) => {
        if (!active) return;
        setDevices(list);
        const autoMatched = list
          .filter((d) => d.readiness === "ready" && selectedPlatforms.includes(d.platform))
          .map((d) => d.edge_ref);
        if (autoMatched.length > 0) {
          setSelectedDeviceRefs(autoMatched);
        }
      })
      .finally(() => {
        if (active) setLoadingDevices(false);
      });
    void adapter.testData
      .listPlans(requirementId ?? null)
      .then((plans) => {
        if (!active) return;
        setDataPlans(plans);
        if (initialDataPlanId && plans.some((p) => p.id === initialDataPlanId)) {
          setSelectedDataPlanId(initialDataPlanId);
        } else if (requirementId && plans.length > 0 && !selectedDataPlanId) {
          setSelectedDataPlanId(plans[0].id);
        }
      })
      .catch(() => {});
    return () => {
      active = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [adapter]);

  // 关联造数计划后，若尚未指定移动端目标 App 包名，自动从造数项中回填（如 com.yangcong345.zhike）
  useEffect(() => {
    if (!selectedDataPlanId || targetAppBundle.trim()) return;
    let alive = true;
    void adapter.testData
      .getPlan(selectedDataPlanId)
      .then((planDetail) => {
        if (!alive) return;
        const bundle =
          planDetail.items
            .find((it) => it.target_app_bundle.trim().length > 0)
            ?.target_app_bundle.trim() ?? "";
        if (bundle) {
          setTargetAppBundle((prev) => (prev.trim() ? prev : bundle));
        }
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [adapter, selectedDataPlanId, targetAppBundle]);

  // 选中移动端设备时自动拉取已安装应用列表，供步骤 0 确定性预拉起
  const primaryMobileDevice = useMemo(
    () =>
      devices.find(
        (d) =>
          selectedDeviceRefs.includes(d.edge_ref) &&
          (d.platform === "harmony" || d.platform === "android"),
      ) ??
      devices.find(
        (d) =>
          d.readiness === "ready" &&
          selectedPlatforms.includes(d.platform) &&
          (d.platform === "harmony" || d.platform === "android"),
      ) ??
      null,
    [devices, selectedDeviceRefs, selectedPlatforms],
  );

  useEffect(() => {
    if (!primaryMobileDevice) {
      setInstalledApps([]);
      return;
    }
    let active = true;
    setLoadingApps(true);
    void adapter.devices
      .listDeviceApps(primaryMobileDevice.edge_ref, primaryMobileDevice.platform)
      .then((apps) => {
        if (active) setInstalledApps(apps.slice(0, 40));
      })
      .catch(() => {
        if (active) setInstalledApps([]);
      })
      .finally(() => {
        if (active) setLoadingApps(false);
      });
    return () => {
      active = false;
    };
  }, [adapter, primaryMobileDevice]);

  // 启动前快速预检摘要
  const preflightSummary = useMemo(() => {
    const webCasesMissingUrl = effectiveCases.filter(
      (c) =>
        c.platform === "web" &&
        !c.target_url.trim() &&
        !fallbackTargetUrl.trim(),
    ).length;
    const credCases = effectiveCases.filter(
      (c) =>
        c.preconditions.includes("{{CRED:") ||
        c.steps.some((s) => s.action.includes("{{CRED:")),
    ).length;
    return { webCasesMissingUrl, credCases };
  }, [effectiveCases, fallbackTargetUrl]);

  function togglePlatform(plat: string) {
    setSelectedPlatforms((prev) =>
      prev.includes(plat) ? prev.filter((p) => p !== plat) : [...prev, plat],
    );
  }

  function toggleDevice(edgeRef: string) {
    setSelectedDeviceRefs((prev) =>
      prev.includes(edgeRef) ? prev.filter((x) => x !== edgeRef) : [...prev, edgeRef],
    );
  }

  async function handleLaunch(e: FormEvent) {
    e.preventDefault();
    if (effectiveCases.length === 0) {
      setErrorMsg("当前筛选条件下没有可执行的活跃测试用例。");
      return;
    }
    if (selectedPlatforms.length === 0 && selectedDeviceRefs.length === 0) {
      setErrorMsg("请至少勾选一个测试平台或一台本机设备。");
      return;
    }
    setSubmitting(true);
    setErrorMsg(null);
    try {
      const scopeLabel =
        moduleFilter !== "all"
          ? `${moduleFilter}`
          : requirementTitle
            ? requirementTitle
            : `${effectiveCases.length} 条用例`;
      const prioTag = priorityFilter !== "all" ? ` · ${priorityFilter}` : "";
      const batch = await adapter.testRuns.startBatch({
        name: `${scopeLabel}${prioTag}（${effectiveCases.length} 条）`,
        requirement_id: requirementId ?? null,
        test_case_ids: effectiveCases.map((c) => c.id),
        platforms: selectedPlatforms,
        device_refs: selectedDeviceRefs,
        mode,
        agent_id: selectedAgentId || null,
        data_plan_id: selectedDataPlanId || null,
        target_url: fallbackTargetUrl.trim() || undefined,
        target_app_bundle: targetAppBundle.trim() || null,
        stop_on_failure: stopOnFailure,
        max_steps: maxSteps,
        stream_fps: streamFps,
        dhash_threshold: dhashThreshold,
        hybrid_ui_tree: hybridUiTree,
      });
      onBatchStarted?.(batch);
      onClose();
    } catch (err) {
      setErrorMsg(formatError(err, "启动多平台/多设备批量自动化测试失败"));
    } finally {
      setSubmitting(false);
    }
  }

  const showMobileAppSection =
    primaryMobileDevice !== null ||
    selectedPlatforms.some((p) => p === "harmony" || p === "android");

  return (
    <div
      className="fixed inset-0 z-50 bg-slate-900/45 flex items-center justify-center p-4"
      role="dialog"
      aria-modal="true"
      aria-label="启动需求测试用例批量自动化执行"
      onClick={onClose}
    >
      <div
        className="w-full max-w-3xl max-h-[92vh] bg-white rounded-2xl shadow-2xl border border-slate-200 flex flex-col overflow-hidden"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="px-6 py-4 border-b border-slate-100 flex items-center justify-between gap-3">
          <div>
            <h3 className="text-base font-semibold text-slate-900 flex items-center gap-2">
              <Bot className="w-5 h-5 text-blue-600" />
              启动需求用例自动化批量测试（非阻塞后台队列 · ADK-Rust）
            </h3>
            <p className="text-xs text-slate-500 mt-0.5">
              提交后立即进入后台运行：跨设备通道并行、同设备严格串行，支持实时进度/截图查看、随时中止与失败重跑。
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭弹窗"
            className="rounded-lg border border-slate-200 p-1.5 text-slate-500 hover:bg-slate-50"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <form onSubmit={(e) => void handleLaunch(e)} className="flex-1 overflow-y-auto p-6 space-y-5">
          {errorMsg && (
            <div className="rounded-lg border border-rose-200 bg-rose-50 px-3.5 py-2.5 text-xs text-rose-700">
              {errorMsg}
            </div>
          )}

          {/* 1. 用例范围与按模块/优先级快速圈选 */}
          <div className="rounded-xl border border-slate-200 bg-slate-50/70 p-4 space-y-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="text-xs font-semibold text-slate-800">
                1. 待执行测试用例范围：本次将执行{" "}
                <span className="text-blue-700">{effectiveCases.length}</span> / {activeCases.length} 条活跃用例
              </span>
              <div className="flex items-center gap-1">
                {(["all", "P0", "P1", "P2"] as const).map((p) => (
                  <button
                    key={p}
                    type="button"
                    onClick={() => setPriorityFilter(p)}
                    className={`rounded-md px-2 py-0.5 text-[11px] font-medium ${
                      priorityFilter === p
                        ? "bg-blue-600 text-white"
                        : "bg-white border border-slate-200 text-slate-600 hover:bg-slate-100"
                    }`}
                  >
                    {p === "all" ? "全部优先级" : p}
                  </button>
                ))}
              </div>
            </div>

            {moduleOptions.length > 1 && (
              <div className="flex flex-wrap gap-1.5">
                <button
                  type="button"
                  onClick={() => setModuleFilter("all")}
                  className={`rounded-lg px-2.5 py-1 text-[11px] font-medium transition ${
                    moduleFilter === "all"
                      ? "bg-slate-900 text-white"
                      : "bg-white border border-slate-200 text-slate-600 hover:bg-slate-100"
                  }`}
                >
                  全部模块 ({activeCases.length})
                </button>
                {moduleOptions.map(([modName, count]) => (
                  <button
                    key={modName}
                    type="button"
                    onClick={() => setModuleFilter(modName)}
                    className={`rounded-lg px-2.5 py-1 text-[11px] font-medium transition ${
                      moduleFilter === modName
                        ? "bg-blue-600 text-white"
                        : "bg-white border border-slate-200 text-slate-600 hover:bg-slate-100"
                    }`}
                  >
                    {modName} ({count})
                  </button>
                ))}
              </div>
            )}

            <div className="flex flex-wrap gap-1.5 max-h-24 overflow-y-auto">
              {effectiveCases.slice(0, 24).map((c) => (
                <span
                  key={c.id}
                  className="inline-flex items-center gap-1 rounded-md border border-slate-200 bg-white px-2 py-0.5 text-[11px] text-slate-700"
                >
                  <span className="font-mono text-blue-700">{c.acceptance_id}</span>
                  <span className="font-medium max-w-[200px] truncate">{c.title}</span>
                  <span className="text-[10px] text-slate-400">({c.priority})</span>
                </span>
              ))}
              {effectiveCases.length > 24 && (
                <span className="text-[11px] text-slate-500 self-center">
                  ...等共 {effectiveCases.length} 条用例
                </span>
              )}
            </div>

            {/* 预检摘要条 */}
            <div className="flex flex-wrap items-center gap-2 pt-1 text-[11px]">
              {preflightSummary.webCasesMissingUrl > 0 ? (
                <span className={`inline-flex items-center gap-1 rounded border px-2 py-0.5 ${badgeClass("amber")}`}>
                  <AlertTriangle className="w-3 h-3" />
                  {preflightSummary.webCasesMissingUrl} 条 Web 用例缺少 target_url，建议填写下方兜底 URL
                </span>
              ) : (
                <span className={`inline-flex items-center gap-1 rounded border px-2 py-0.5 ${badgeClass("emerald")}`}>
                  <CheckCircle2 className="w-3 h-3" />
                  可执行条件预检通过
                </span>
              )}
              {preflightSummary.credCases > 0 && (
                <span className={`inline-flex items-center gap-1 rounded border px-2 py-0.5 ${badgeClass("blue")}`}>
                  <ShieldCheck className="w-3 h-3" />
                  含 {preflightSummary.credCases} 条加密账号占位符用例（执行期内存安全注入）
                </span>
              )}
            </div>
          </div>

          {/* 2. 多选测试平台 */}
          <div className="space-y-2">
            <span className="text-xs font-semibold text-slate-800">
              2. 目标测试平台（可多选，已选 {selectedPlatforms.length} 个）
            </span>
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
                    <DeviceMiniIcon platform={plat} />
                    {platformLabels[plat] ?? plat}
                  </button>
                );
              })}
            </div>
          </div>

          {/* 3. 多选本机在线设备 + 移动端目标 App 预拉起 */}
          <div className="space-y-2.5">
            <span className="text-xs font-semibold text-slate-800">
              3. 目标本机在线设备（多设备并行、单设备内串行 · 已选 {selectedDeviceRefs.length} 台，留空则按平台自动匹配）
            </span>
            {loadingDevices ? (
              <div className="py-4 text-center text-xs text-slate-400">正在扫描本机在线设备...</div>
            ) : devices.length === 0 ? (
              <div className="rounded-lg border border-amber-200 bg-amber-50 p-3 text-xs text-amber-800 flex items-center gap-2">
                <AlertTriangle className="w-4 h-4 shrink-0" />
                未检测到真机或桌面设备（Web 平台仍可直接通过本地 Chromium 执行）。
              </div>
            ) : (
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
                {devices.map((dev) => {
                  const checked = selectedDeviceRefs.includes(dev.edge_ref);
                  return (
                    <label
                      key={dev.edge_ref}
                      className={`flex items-start gap-2.5 rounded-lg border p-3 cursor-pointer transition ${
                        checked
                          ? "border-blue-400 bg-blue-50/70"
                          : "border-slate-200 bg-white hover:bg-slate-50"
                      }`}
                    >
                      <input
                        type="checkbox"
                        checked={checked}
                        onChange={() => toggleDevice(dev.edge_ref)}
                        className="mt-0.5"
                      />
                      <div className="min-w-0 flex-1 space-y-0.5">
                        <div className="flex items-center gap-1.5 text-xs font-medium text-slate-900">
                          <DeviceMiniIcon platform={dev.platform} />
                          <span className="truncate">{dev.display_name}</span>
                        </div>
                        <div className="text-[11px] text-slate-500">
                          {platformLabels[dev.platform] ?? dev.platform} · {dev.edge_ref}
                        </div>
                      </div>
                    </label>
                  );
                })}
              </div>
            )}

            {/* 移动端确定性预拉起目标应用包名 */}
            {showMobileAppSection && (
              <div className="rounded-xl border border-emerald-200 bg-emerald-50/40 p-3.5 space-y-2 text-xs">
                <div className="flex items-center justify-between gap-2">
                  <span className="font-semibold text-emerald-950 flex items-center gap-1.5">
                    <Package className="w-3.5 h-3.5 text-emerald-600" />
                    被测 App 包名（步骤 0 确定性预拉起，免去模型盲找入口）
                  </span>
                  {loadingApps && (
                    <span className="text-[11px] text-emerald-700 inline-flex items-center gap-1">
                      <Loader2 className="w-3 h-3 animate-spin" />
                      读取设备已安装应用...
                    </span>
                  )}
                </div>
                <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
                  <input
                    value={targetAppBundle}
                    onChange={(e) => setTargetAppBundle(e.target.value)}
                    placeholder="例如：com.yangcong345.math（留空由 Agent 自动选择）"
                    className="rounded-lg border border-emerald-200 bg-white px-3 py-1.5 text-xs font-mono"
                  />
                  {installedApps.length > 0 && (
                    <select
                      value={installedApps.includes(targetAppBundle) ? targetAppBundle : ""}
                      onChange={(e) => {
                        if (e.target.value) setTargetAppBundle(e.target.value);
                      }}
                      className="rounded-lg border border-emerald-200 bg-white px-2.5 py-1.5 text-xs font-mono"
                    >
                      <option value="">从设备已安装应用中选择（{installedApps.length} 项）...</option>
                      {installedApps.map((pkg) => (
                        <option key={pkg} value={pkg}>
                          {pkg}
                        </option>
                      ))}
                    </select>
                  )}
                </div>
              </div>
            )}
          </div>

          {/* 4. 执行感知模式：Skydive vs 屏幕截图 */}
          <div className="space-y-2">
            <span className="text-xs font-semibold text-slate-800">
              4. 真机/桌面视觉感知模式与失败策略
            </span>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
              <button
                type="button"
                onClick={() => setMode("realtime_stream")}
                className={`rounded-xl border p-3 text-left transition ${
                  mode === "realtime_stream"
                    ? "border-blue-500 bg-blue-50/70 ring-1 ring-blue-200"
                    : "border-slate-200 bg-white hover:bg-slate-50"
                }`}
              >
                <div className="flex items-center gap-1.5 text-xs font-semibold text-slate-900">
                  <Zap className="w-4 h-4 text-blue-600" />
                  Skydive 混合实时流（推荐・快）
                </div>
                <p className="mt-1 text-[11px] text-slate-500">
                  边缘持续流式采集 + 8x8 dHash 静止帧去重 + 按需原生控件树融合，低延迟推进多步用例。
                </p>
              </button>
              <button
                type="button"
                onClick={() => setMode("turn_based")}
                className={`rounded-xl border p-3 text-left transition ${
                  mode === "turn_based"
                    ? "border-blue-500 bg-blue-50/70 ring-1 ring-blue-200"
                    : "border-slate-200 bg-white hover:bg-slate-50"
                }`}
              >
                <div className="flex items-center gap-1.5 text-xs font-semibold text-slate-900">
                  <Camera className="w-4 h-4 text-emerald-600" />
                  屏幕截图 + 原生控件树（逐步精核）
                </div>
                <p className="mt-1 text-[11px] text-slate-500">
                  每步执行前后高清截屏并完整提取控件树，适合复杂页面高精度核验与证据留痕。
                </p>
              </button>
            </div>
          </div>

          {/* 5. Agent、造数账本与执行参数 */}
          <div className="rounded-xl border border-cyan-200 bg-cyan-50/40 p-3.5 space-y-2 text-xs">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="font-semibold text-cyan-950 flex items-center gap-1.5">
                <Database className="w-3.5 h-3.5 text-cyan-700" />
                关联阶段二测试数据造数账本（实造实体 ID、多角色加密账号自动注入测试上下文）
              </span>
              {(() => {
                const chosenPlan = dataPlans.find((p) => p.id === selectedDataPlanId);
                return chosenPlan?.feishu_doc_url ? (
                  <button
                    type="button"
                    onClick={() => void adapter.system.openExternalUrl(chosenPlan.feishu_doc_url!)}
                    className="inline-flex items-center gap-1 text-[11px] text-cyan-700 hover:underline"
                  >
                    查看飞书账本
                    <ExternalLink className="w-3 h-3" />
                  </button>
                ) : null;
              })()}
            </div>
            <select
              value={selectedDataPlanId}
              onChange={(e) => setSelectedDataPlanId(e.target.value)}
              className="w-full rounded-lg border border-cyan-200 bg-white px-3 py-1.5 text-xs"
            >
              <option value="">不关联造数账本（仅按用例自身描述执行）</option>
              {dataPlans.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}（{p.environment} · 就绪 {p.ready_items}/{p.total_items} 项 ·{" "}
                  {p.account_bindings.length} 个账号角色）
                </option>
              ))}
            </select>
          </div>

          <div className="grid grid-cols-1 sm:grid-cols-3 gap-3 text-xs">
            <label className="space-y-1">
              <span className="font-semibold text-slate-800">执行 Agent（自动挂载其 SKILL & MCP）</span>
              <select
                value={selectedAgentId}
                onChange={(e) => setSelectedAgentId(e.target.value)}
                className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-xs"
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
                  <div className="text-[11px] text-emerald-700 flex items-center gap-1 pt-0.5">
                    <Wrench className="w-3 h-3" />
                    运行时将动态装载 {ag.bound_skill_ids.length} 个 SKILL 与{" "}
                    {ag.bound_mcp_ids.length} 个 MCP 服务工具
                  </div>
                ) : null;
              })()}
            </label>
            <label className="space-y-1">
              <span className="font-semibold text-slate-800">单用例最大步数</span>
              <input
                type="number"
                min={1}
                max={40}
                value={maxSteps}
                onChange={(e) => setMaxSteps(Number(e.target.value))}
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-xs"
              />
            </label>
            <label className="space-y-1">
              <span className="font-semibold text-slate-800">Web 兜底 URL（可选）</span>
              <input
                value={fallbackTargetUrl}
                onChange={(e) => setFallbackTargetUrl(e.target.value)}
                placeholder="https://example.com"
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-xs font-mono"
              />
            </label>
          </div>

          {mode === "realtime_stream" && (
            <div className="grid grid-cols-1 sm:grid-cols-3 gap-3 text-xs rounded-lg border border-blue-100 bg-blue-50/40 p-3">
              <label className="space-y-1">
                <span className="font-medium text-slate-700">Skydive 采样帧率 (FPS)</span>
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
                <span className="font-medium text-slate-700">dHash 静止帧阈值 (bits)</span>
                <input
                  type="number"
                  min={1}
                  max={16}
                  value={dhashThreshold}
                  onChange={(e) => setDhashThreshold(Number(e.target.value))}
                  className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs"
                />
              </label>
              <label className="flex items-center gap-2 pt-5 text-slate-700 cursor-pointer">
                <input
                  type="checkbox"
                  checked={hybridUiTree}
                  onChange={(e) => setHybridUiTree(e.target.checked)}
                />
                融合原生控件树精确锚定
              </label>
            </div>
          )}

          <label className="flex items-center gap-2 text-xs text-slate-700 cursor-pointer">
            <input
              type="checkbox"
              checked={stopOnFailure}
              onChange={(e) => setStopOnFailure(e.target.checked)}
            />
            单设备快停模式：若某条用例执行失败，立即跳过该设备队列中剩余未测用例（默认继续跑完所有用例）
          </label>

          <div className="flex flex-wrap items-center justify-between gap-3 pt-2 border-t border-slate-100">
            <div className="text-xs text-slate-500 flex items-center gap-1.5">
              <ShieldCheck className="w-4 h-4 text-emerald-600" />
              完整传递前置条件、分步预期与断言 · 证据落盘 ~/ai-workbench/artifacts/
            </div>
            <div className="flex items-center gap-2">
              <button
                type="button"
                onClick={onClose}
                className="rounded-lg border border-slate-200 bg-white px-4 py-2 text-xs text-slate-700 hover:bg-slate-50"
              >
                取消
              </button>
              <button
                type="submit"
                disabled={submitting || effectiveCases.length === 0}
                className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-4 py-2 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
              >
                {submitting ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Play className="w-3.5 h-3.5" />}
                {submitting
                  ? "提交后台队列中..."
                  : `后台启动批量测试（${effectiveCases.length} 条）`}
              </button>
            </div>
          </div>
        </form>
      </div>
    </div>
  );
}
