import { useEffect, useMemo, useState, type FormEvent } from "react";
import {
  Bot,
  CheckCircle2,
  Laptop,
  Play,
  ShieldCheck,
  Smartphone,
  Globe,
  X,
  AlertTriangle,
  Zap,
  Camera,
  Loader2,
} from "lucide-react";
import { formatError, platformLabels } from "../../lib/labels";
import type {
  AgentItem,
  BatchExecuteResult,
  DeviceAgentMode,
  LocalDeviceSummary,
  TestCaseItem,
} from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";

interface AgentBatchRunModalProps {
  requirementId?: string | null;
  cases: TestCaseItem[];
  agents: AgentItem[];
  onClose: () => void;
  onDispatched?: (result: BatchExecuteResult) => void;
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

export function AgentBatchRunModal({
  requirementId,
  cases,
  agents,
  onClose,
  onDispatched,
}: AgentBatchRunModalProps) {
  const adapter = usePlatformAdapter();
  const enabledAgents = useMemo(() => agents.filter((a) => a.enabled), [agents]);

  const [devices, setDevices] = useState<LocalDeviceSummary[]>([]);
  const [loading, setLoading] = useState(true);

  const [selectedAgentId, setSelectedAgentId] = useState<string>(
    enabledAgents.find((a) => a.category === "test")?.id ?? enabledAgents[0]?.id ?? "",
  );
  const [selectedPlatforms, setSelectedPlatforms] = useState<string[]>(() => {
    const uniq = Array.from(new Set(cases.map((c) => c.platform).filter(Boolean)));
    return uniq.length > 0 ? uniq : ["web"];
  });
  const [selectedDeviceRefs, setSelectedDeviceRefs] = useState<string[]>([]);
  const [mode, setMode] = useState<DeviceAgentMode>("realtime_stream");
  const [maxSteps, setMaxSteps] = useState(8);
  const [streamFps, setStreamFps] = useState(3);
  const [dhashThreshold, setDhashThreshold] = useState(4);
  const [hybridUiTree, setHybridUiTree] = useState(true);
  const [fallbackTargetUrl, setFallbackTargetUrl] = useState(
    cases.find((c) => c.target_url)?.target_url ?? "",
  );

  const [submitting, setSubmitting] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [dispatchResult, setDispatchResult] = useState<BatchExecuteResult | null>(null);

  useEffect(() => {
    let active = true;
    setLoading(true);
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
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [adapter]);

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
    if (selectedPlatforms.length === 0 && selectedDeviceRefs.length === 0) {
      setErrorMsg("请至少勾选一个测试平台或一台本机设备。");
      return;
    }
    setSubmitting(true);
    setErrorMsg(null);
    try {
      const res = await adapter.testRuns.executeBatch({
        requirement_id: requirementId ?? null,
        test_case_ids: cases.map((c) => c.id),
        platforms: selectedPlatforms,
        device_refs: selectedDeviceRefs,
        mode,
        agent_id: selectedAgentId || null,
        target_url: fallbackTargetUrl.trim() || undefined,
        max_steps: maxSteps,
        stream_fps: streamFps,
        dhash_threshold: dhashThreshold,
        hybrid_ui_tree: hybridUiTree,
      });
      setDispatchResult(res);
      onDispatched?.(res);
    } catch (err) {
      setErrorMsg(formatError(err, "发起多平台/多设备批量测试失败"));
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <div
      className="fixed inset-0 z-50 bg-slate-900/45 flex items-center justify-center p-4"
      onClick={onClose}
    >
      <div
        className="w-full max-w-3xl max-h-[90vh] bg-white rounded-2xl shadow-2xl border border-slate-200 flex flex-col overflow-hidden"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="px-6 py-4 border-b border-slate-100 flex items-center justify-between gap-3">
          <div>
            <h3 className="text-base font-semibold text-slate-900 flex items-center gap-2">
              <Bot className="w-5 h-5 text-blue-600" />
              多平台 / 多设备批量自动化执行（ADK-Rust）
            </h3>
            <p className="text-xs text-slate-500 mt-0.5">
              支持多选测试平台与在线设备，自由切换 Skydive 混合实时流或屏幕截图模式；同设备串行安全执行。
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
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

          {dispatchResult && (
            <div className="rounded-xl border border-emerald-200 bg-emerald-50/80 p-4 space-y-2 text-xs text-emerald-900">
              <div className="font-semibold flex items-center gap-1.5">
                <CheckCircle2 className="w-4 h-4 text-emerald-600" />
                批量执行完成：产出 {dispatchResult.runs.length} 份测试报告
                {dispatchResult.errors.length > 0 ? `（${dispatchResult.errors.length} 项异常）` : ""}
              </div>
              <div className="space-y-1 text-[11px]">
                {dispatchResult.runs.map((d) => (
                  <div key={d.run.id} className="font-mono">
                    [{d.run.status}] {d.run.name} → {d.run.device_name || d.run.platform}：{d.run.verdict}
                  </div>
                ))}
                {dispatchResult.errors.map((e, i) => (
                  <div key={i} className="text-amber-800">
                    ⚠ {e.target}：{e.reason}
                  </div>
                ))}
              </div>
            </div>
          )}

          {/* 1. 待执行用例 */}
          <div className="rounded-xl border border-slate-200 bg-slate-50/70 p-4 space-y-2">
            <div className="text-xs font-semibold text-slate-800">
              1. 已选定测试用例（{cases.length} 条）
            </div>
            <div className="flex flex-wrap gap-1.5 max-h-24 overflow-y-auto">
              {cases.map((c) => (
                <span
                  key={c.id}
                  className="inline-flex items-center gap-1 rounded-md border border-slate-200 bg-white px-2 py-1 text-[11px] text-slate-700"
                >
                  <span className="font-mono text-blue-700">{c.acceptance_id}</span>
                  <span className="font-medium">{c.title}</span>
                  <span className="text-[10px] text-slate-400">({platformLabels[c.platform] ?? c.platform})</span>
                </span>
              ))}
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

          {/* 3. 执行感知模式：Skydive vs 屏幕截图 */}
          <div className="space-y-2">
            <span className="text-xs font-semibold text-slate-800">
              3. 真机/桌面视觉感知模式（ADK-Rust Agent-Loop）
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
                  边缘持续流式采集 + 8x8 dHash 静止帧去重 + 按需原生控件树融合，更低延迟、自动过滤无效帧。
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
                  每步执行前后逐帧高清截屏并完整提取控件树，适合复杂页面高精度定位与审计留痕。
                </p>
              </button>
            </div>
          </div>

          {/* 4. Agent 与执行参数 */}
          <div className="grid grid-cols-1 sm:grid-cols-3 gap-3 text-xs">
            <label className="space-y-1">
              <span className="font-semibold text-slate-800">执行 Agent</span>
              <select
                value={selectedAgentId}
                onChange={(e) => setSelectedAgentId(e.target.value)}
                className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-xs"
              >
                <option value="">默认模型</option>
                {enabledAgents.map((a) => (
                  <option key={a.id} value={a.id}>
                    {a.name}
                  </option>
                ))}
              </select>
            </label>
            <label className="space-y-1">
              <span className="font-semibold text-slate-800">单用例最大步数</span>
              <input
                type="number"
                min={1}
                max={20}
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
              <label className="flex items-center gap-2 pt-5 text-slate-700">
                <input
                  type="checkbox"
                  checked={hybridUiTree}
                  onChange={(e) => setHybridUiTree(e.target.checked)}
                />
                融合原生控件树精确锚定
              </label>
            </div>
          )}

          {/* 5. 多选本机在线设备 */}
          <div className="space-y-2">
            <span className="text-xs font-semibold text-slate-800">
              4. 目标本机设备（可多选 · 已选 {selectedDeviceRefs.length} 台，留空则按所选平台自动匹配）
            </span>
            {loading ? (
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
          </div>

          <div className="flex flex-wrap items-center justify-between gap-3 pt-2 border-t border-slate-100">
            <div className="text-xs text-slate-500 flex items-center gap-1.5">
              <ShieldCheck className="w-4 h-4 text-emerald-600" />
              底层引擎：adk-rust 3.1 · 证据落盘 ~/ai-workbench/artifacts/
            </div>
            <div className="flex items-center gap-2">
              <button
                type="button"
                onClick={onClose}
                className="rounded-lg border border-slate-200 bg-white px-4 py-2 text-xs text-slate-700 hover:bg-slate-50"
              >
                关闭
              </button>
              <button
                type="submit"
                disabled={submitting}
                className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-4 py-2 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
              >
                {submitting ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Play className="w-3.5 h-3.5" />}
                {submitting ? "正在执行批量自动化测试..." : "启动批量自动化测试"}
              </button>
            </div>
          </div>
        </form>
      </div>
    </div>
  );
}
