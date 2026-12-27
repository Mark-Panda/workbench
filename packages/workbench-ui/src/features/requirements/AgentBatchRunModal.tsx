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
} from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import type {
  AgentItem,
  BatchRunDispatchResult,
  DeviceAgentMode,
  RegisteredDevice,
} from "../../lib/types";

export interface BatchCaseOption {
  id: string;
  title: string;
  platform?: string;
}

interface AgentBatchRunModalProps {
  api: WorkbenchApiClient;
  projectId: string;
  prdDocumentId?: string | null;
  cases: BatchCaseOption[];
  onClose: () => void;
  onDispatched?: (result: BatchRunDispatchResult) => void;
}

const PLATFORM_LABEL: Record<string, string> = {
  harmony: "HarmonyOS 真机",
  android: "Android 真机",
  ios: "iOS 真机",
  desktop_macos: "macOS 宿主机",
  desktop_windows: "Windows 宿主机",
  desktop_linux: "Linux 宿主机",
  web: "Web 浏览器",
};

function DeviceMiniIcon({ platform }: { platform: string }) {
  if (platform === "harmony" || platform === "android" || platform === "ios") {
    return <Smartphone className="w-3.5 h-3.5 text-blue-600 shrink-0" />;
  }
  if (platform.startsWith("desktop_")) {
    return <Laptop className="w-3.5 h-3.5 text-indigo-600 shrink-0" />;
  }
  return <Globe className="w-3.5 h-3.5 text-slate-600 shrink-0" />;
}

export function AgentBatchRunModal({
  api,
  projectId,
  prdDocumentId,
  cases,
  onClose,
  onDispatched,
}: AgentBatchRunModalProps) {
  const [agents, setAgents] = useState<AgentItem[]>([]);
  const [devices, setDevices] = useState<RegisteredDevice[]>([]);
  const [loading, setLoading] = useState(true);

  const [selectedAgentId, setSelectedAgentId] = useState<string>("");
  const [selectedDeviceIds, setSelectedDeviceIds] = useState<string[]>([]);
  const [purpose, setPurpose] = useState<"trial" | "acceptance">("trial");
  const [mode, setMode] = useState<DeviceAgentMode>("realtime_stream");
  const [maxSteps, setMaxSteps] = useState(12);

  const [submitting, setSubmitting] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [dispatchResult, setDispatchResult] = useState<BatchRunDispatchResult | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    setLoading(true);
    Promise.all([
      api.listAgents(projectId, controller.signal).catch(() => [] as AgentItem[]),
      api.listRegisteredDevices(projectId, controller.signal).catch(() => null),
    ])
      .then(([agentList, devRes]) => {
        if (controller.signal.aborted) return;
        const enabledAgents = agentList.filter((a) => a.enabled);
        setAgents(enabledAgents);
        const preferred =
          enabledAgents.find((a) => a.id === "agt_builtin_cross_platform_runner") ??
          enabledAgents.find((a) => a.category === "test") ??
          enabledAgents[0];
        if (preferred) setSelectedAgentId(preferred.id);

        const onlineDevs = (devRes?.items ?? []).filter(
          (d) =>
            d.registry_state === "registered" &&
            (d.effective_online === true ||
              (d.agent_status === "online" && (d.status === "ready" || d.status === "online"))),
        );
        setDevices(onlineDevs);
        if (onlineDevs.length > 0) {
          setSelectedDeviceIds([onlineDevs[0].id]);
        }
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => controller.abort();
  }, [api, projectId]);

  const totalRunCount = useMemo(
    () => selectedDeviceIds.length * Math.max(cases.length, 1),
    [selectedDeviceIds.length, cases.length],
  );

  function toggleDevice(id: string) {
    setSelectedDeviceIds((prev) =>
      prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id],
    );
  }

  async function handleLaunch(e: FormEvent) {
    e.preventDefault();
    if (selectedDeviceIds.length === 0) {
      setErrorMsg("请至少勾选一台当前实时在线的目标设备。");
      return;
    }
    setSubmitting(true);
    setErrorMsg(null);
    try {
      const res = await api.startBatchDeviceAgentRuns(projectId, {
        agent_id: selectedAgentId || null,
        test_case_ids: cases.map((c) => c.id),
        device_ids: selectedDeviceIds,
        mode,
        max_steps: maxSteps,
        purpose,
        prd_document_id: prdDocumentId ?? null,
      });
      setDispatchResult(res);
      onDispatched?.(res);
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "发起多设备 Agent 自动化测试失败");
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
              发起多设备 Agent 自动化测试
            </h3>
            <p className="text-xs text-slate-500 mt-0.5">
              选择执行智能体与在线设备。同一设备的用例排队串行执行。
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

        <form onSubmit={handleLaunch} className="flex-1 overflow-y-auto p-6 space-y-5">
          {errorMsg && (
            <div className="rounded-lg border border-rose-200 bg-rose-50 px-3.5 py-2.5 text-xs text-rose-700">
              {errorMsg}
            </div>
          )}

          {dispatchResult && (
            <div className="rounded-xl border border-emerald-200 bg-emerald-50/80 p-4 space-y-2 text-xs text-emerald-900">
              <div className="font-semibold flex items-center gap-1.5">
                <CheckCircle2 className="w-4 h-4 text-emerald-600" />
                已提交 {dispatchResult.started.length} 个云端 Agent 自动化测试任务
                {dispatchResult.errors.length > 0
                  ? `（${dispatchResult.errors.length} 项因设备占用或策略限制未派发）`
                  : ""}
              </div>
              <div className="space-y-1 text-[11px]">
                {dispatchResult.started.map((r) => (
                  <div key={r.id} className="font-mono">
                    ✓ {r.id} · {r.test_case_title || r.goal.slice(0, 32)} → 设备 {r.device_id}
                  </div>
                ))}
                {dispatchResult.errors.map((e, i) => (
                  <div key={i} className="text-amber-800">
                    ⚠ 设备 {e.device_id}：{e.reason}
                  </div>
                ))}
              </div>
              <p className="text-[11px] text-emerald-700">
                可前往左侧「测试运行与报告」实时查看步骤轨迹与实拍证明截图。
              </p>
            </div>
          )}

          {loading ? (
            <div className="py-10 text-center text-xs text-slate-500">
              正在加载在线设备、Agent 与加密测试凭据...
            </div>
          ) : (
            <>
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
                      <span className="font-medium">{c.title}</span>
                      {c.platform && (
                        <span className="text-[10px] text-slate-400">({c.platform})</span>
                      )}
                    </span>
                  ))}
                </div>
              </div>

              {/* 2. 执行 Agent 与驱动模式 */}
              <div className="grid grid-cols-1 sm:grid-cols-3 gap-3 text-xs">
                <label className="space-y-1">
                  <span className="font-semibold text-slate-800">2. 选择执行 Agent</span>
                  <select
                    value={selectedAgentId}
                    onChange={(e) => setSelectedAgentId(e.target.value)}
                    className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-xs"
                  >
                    {agents.map((a) => (
                      <option key={a.id} value={a.id}>
                        {a.name}
                      </option>
                    ))}
                  </select>
                </label>

                <label className="space-y-1">
                  <span className="font-semibold text-slate-800">感知与驱动模式</span>
                  <select
                    value={mode}
                    onChange={(e) => setMode(e.target.value as DeviceAgentMode)}
                    className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-xs"
                  >
                    <option value="realtime_stream">Skydive 混合实时流（推荐・快）</option>
                    <option value="turn_based">图片 + 原生控件树（逐步精核）</option>
                  </select>
                </label>

                <label className="space-y-1">
                  <span className="font-semibold text-slate-800">单用例最大步数</span>
                  <input
                    type="number"
                    min={1}
                    max={30}
                    value={maxSteps}
                    onChange={(e) => setMaxSteps(Number(e.target.value))}
                    className="w-full rounded-lg border border-slate-300 px-3 py-2 text-xs"
                  />
                </label>
              </div>

              {/* 3. 多选实时在线设备 */}
              <div className="space-y-2">
                <div className="flex items-center justify-between">
                  <span className="text-xs font-semibold text-slate-800">
                    3. 选择目标执行设备（可多选，仅显示当前实时在线设备 · 已选{" "}
                    {selectedDeviceIds.length} 台）
                  </span>
                </div>
                {devices.length === 0 ? (
                  <div className="rounded-lg border border-amber-200 bg-amber-50 p-3 text-xs text-amber-800 flex items-center gap-2">
                    <AlertTriangle className="w-4 h-4 shrink-0" />
                    当前暂无实时在线设备，请先前往「设备管理」点击「检测设备」纳管您的真机或宿主机。
                  </div>
                ) : (
                  <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
                    {devices.map((dev) => {
                      const checked = selectedDeviceIds.includes(dev.id);
                      return (
                        <label
                          key={dev.id}
                          className={`flex items-start gap-2.5 rounded-lg border p-3 cursor-pointer transition ${
                            checked
                              ? "border-blue-400 bg-blue-50/70"
                              : "border-slate-200 bg-white hover:bg-slate-50"
                          }`}
                        >
                          <input
                            type="checkbox"
                            checked={checked}
                            onChange={() => toggleDevice(dev.id)}
                            className="mt-0.5"
                          />
                          <div className="min-w-0 flex-1 space-y-0.5">
                            <div className="flex items-center gap-1.5 text-xs font-medium text-slate-900">
                              <DeviceMiniIcon platform={dev.platform} />
                              <span className="truncate">{dev.standard_name || dev.name}</span>
                            </div>
                            <div className="text-[11px] text-slate-500">
                              {PLATFORM_LABEL[dev.platform] ?? dev.platform}
                              {dev.os_version ? ` · ${dev.os_version}` : ""} · 节点{" "}
                              {dev.agent_hostname}
                            </div>
                          </div>
                        </label>
                      );
                    })}
                  </div>
                )}
              </div>

              <label className="block space-y-1 text-xs">
                <span className="font-semibold text-slate-800">4. 运行用途</span>
                <select
                  value={purpose}
                  onChange={(e) => setPurpose(e.target.value as "trial" | "acceptance")}
                  className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2"
                >
                  <option value="trial">试跑</option>
                  <option value="acceptance">正式验收（仅限已评审用例）</option>
                </select>
                <span className="block text-slate-500">
                  正式模式记录冻结用例和逐项预期；当前设备记录不能直接用于发布放行。真机暂不支持安全的凭据代填。
                </span>
              </label>
            </>
          )}

          <div className="flex flex-wrap items-center justify-between gap-3 pt-2 border-t border-slate-100">
            <div className="text-xs text-slate-500 flex items-center gap-1.5">
              <ShieldCheck className="w-4 h-4 text-emerald-600" />
              预计派发 <strong className="text-slate-900">{totalRunCount}</strong> 个设备执行任务（
              {selectedDeviceIds.length} 台设备 × {cases.length} 条用例）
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
                disabled={submitting || selectedDeviceIds.length === 0 || loading}
                className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-4 py-2 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
              >
                <Play className="w-3.5 h-3.5" />
                {submitting ? "正在派发到设备..." : "启动多设备 Agent 自动化测试"}
              </button>
            </div>
          </div>
        </form>
      </div>
    </div>
  );
}
