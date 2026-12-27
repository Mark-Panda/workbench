import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  Bot,
  Camera,
  Play,
  Square,
  X,
  Zap,
  CheckCircle2,
  AlertTriangle,
  Loader2,
  FileCheck2,
  Plus,
  Smartphone,
} from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import { badgeClass, formatDateTime } from "../../lib/labels";
import type {
  AgentItem,
  DeviceAgentMode,
  DeviceAgentRun,
  DeviceTestCaseItem,
  TestPoolDevice,
} from "../../lib/types";

interface DeviceAgentDrawerProps {
  api: WorkbenchApiClient;
  projectId: string;
  device?: TestPoolDevice;
  preselectedAgentId?: string | null;
  onClose: () => void;
}

function formatTestCaseSteps(tc: DeviceTestCaseItem): string {
  const parts: string[] = [];
  if (tc.preconditions?.trim()) {
    parts.push(`前置条件：${tc.preconditions.trim()}`);
  }
  const spec = tc.steps_spec;
  if (Array.isArray(spec)) {
    const lines = spec
      .map((item, idx) => {
        if (typeof item === "string") return `${idx + 1}) ${item.trim()}`;
        if (item && typeof item === "object") {
          const rec = item as Record<string, unknown>;
          const action = String(rec.action ?? rec.step ?? rec.description ?? "").trim();
          const expected = String(rec.expected ?? "").trim();
          if (!action && !expected) return "";
          return expected ? `${idx + 1}) ${action}（预期：${expected}）` : `${idx + 1}) ${action}`;
        }
        return "";
      })
      .filter(Boolean);
    if (lines.length > 0) parts.push(lines.join("；"));
  } else if (typeof spec === "string") {
    parts.push(spec.trim());
  } else if (spec && typeof spec === "object") {
    const rec = spec as Record<string, unknown>;
    const summary = String(rec.goal ?? rec.summary ?? "").trim();
    if (summary) parts.push(summary);
  }
  return parts.join("。");
}

export function DeviceAgentDrawer({
  api,
  projectId,
  device,
  preselectedAgentId,
  onClose,
}: DeviceAgentDrawerProps) {
  const [devices, setDevices] = useState<TestPoolDevice[]>(device ? [device] : []);
  const [selectedDeviceId, setSelectedDeviceId] = useState<string>(device?.id ?? "");
  const [agents, setAgents] = useState<AgentItem[]>([]);
  const [selectedAgentId, setSelectedAgentId] = useState<string>(preselectedAgentId ?? "");
  const [testCases, setTestCases] = useState<DeviceTestCaseItem[]>([]);
  const [selectedCaseId, setSelectedCaseId] = useState<string>("");

  // Quick create test case state
  const [showNewCase, setShowNewCase] = useState(false);
  const [newCaseTitle, setNewCaseTitle] = useState("");
  const [newCaseSteps, setNewCaseSteps] = useState("");
  const [creatingCase, setCreatingCase] = useState(false);

  const [mode, setMode] = useState<DeviceAgentMode>("realtime_stream");
  const [hybridUiTreeMode, setHybridUiTreeMode] = useState<"auto" | "on" | "off">("auto");
  const [goal, setGoal] = useState("");
  const [maxSteps, setMaxSteps] = useState(12);
  const [streamFps, setStreamFps] = useState(4);
  const [dhashThreshold, setDhashThreshold] = useState(4);
  const [busy, setBusy] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [activeRun, setActiveRun] = useState<DeviceAgentRun | null>(null);
  const [recentRuns, setRecentRuns] = useState<DeviceAgentRun[]>([]);
  const [artifactUrls, setArtifactUrls] = useState<Record<string, string>>({});

  const currentDevice =
    device ?? devices.find((d) => d.id === selectedDeviceId) ?? devices[0] ?? null;

  const loadMetadata = useCallback(
    async (signal?: AbortSignal) => {
      try {
        const [agentList, caseList, poolDevices, runs] = await Promise.all([
          api.listAgents(projectId, signal),
          api.listDeviceTestCases(projectId, signal),
          device ? Promise.resolve([device]) : api.listTestPoolDevices(projectId, signal),
          api.listDeviceAgentRuns(projectId, signal),
        ]);
        if (signal?.aborted) return;

        setAgents(agentList.filter((a) => a.enabled));
        setTestCases(caseList);
        setDevices(poolDevices);

        if (!selectedDeviceId && poolDevices.length > 0) {
          const online = poolDevices.find((d) => d.tunnel_online) ?? poolDevices[0];
          setSelectedDeviceId(online.id);
        }
        if (!selectedAgentId && !preselectedAgentId && agentList.length > 0) {
          const testAgent = agentList.find((a) => a.category === "test") ?? agentList[0];
          setSelectedAgentId(testAgent.id);
        }

        const filtered = device
          ? runs.filter((r) => r.device_id === device.id)
          : preselectedAgentId
            ? runs.filter((r) => r.agent_id === preselectedAgentId)
            : runs;
        setRecentRuns(filtered);
      } catch {
        // ignore transient metadata load error
      }
    },
    [api, projectId, device, preselectedAgentId, selectedDeviceId, selectedAgentId],
  );

  useEffect(() => {
    const controller = new AbortController();
    void loadMetadata(controller.signal);
    return () => controller.abort();
  }, [loadMetadata]);

  const runPending = activeRun?.status === "queued" || activeRun?.status === "running";

  // 排队和执行共用同一运行 ID，持续查询直到终态。
  useEffect(() => {
    if (!activeRun || !runPending) {
      return;
    }
    const timer = window.setInterval(() => {
      void api
        .getDeviceAgentRun(projectId, activeRun.id)
        .then((updated) => {
          setActiveRun(updated);
          if (updated.status !== "queued" && updated.status !== "running") {
            void loadMetadata();
          }
        })
        .catch(() => {
          // transient poll failure
        });
    }, 1200);
    return () => window.clearInterval(timer);
  }, [api, projectId, activeRun, loadMetadata, runPending]);

  // 自动按授权接口拉取步骤截图 Blob
  useEffect(() => {
    if (!activeRun?.steps) {
      return;
    }
    const ids: string[] = [];
    for (const st of activeRun.steps) {
      if (st.before_artifact_id && !artifactUrls[st.before_artifact_id]) {
        ids.push(st.before_artifact_id);
      }
      if (st.after_artifact_id && !artifactUrls[st.after_artifact_id]) {
        ids.push(st.after_artifact_id);
      }
    }
    if (ids.length === 0) return;
    for (const id of ids) {
      void api
        .fetchDeviceAgentArtifactBlobUrl(projectId, activeRun.id, id)
        .then((url) => {
          setArtifactUrls((prev) => ({ ...prev, [id]: url }));
        })
        .catch(() => {
          // ignore single artifact fetch failure
        });
    }
  }, [api, projectId, activeRun, artifactUrls]);

  function handleSelectTestCase(caseId: string) {
    setSelectedCaseId(caseId);
    const tc = testCases.find((c) => c.id === caseId);
    if (tc) {
      const synthesized = formatTestCaseSteps(tc);
      if (synthesized) {
        setGoal(synthesized);
      }
    }
  }

  async function handleCreateQuickCase() {
    if (!newCaseTitle.trim() || !newCaseSteps.trim()) {
      setErrorMsg("请填写测试用例标题与步骤内容");
      return;
    }
    setCreatingCase(true);
    setErrorMsg(null);
    try {
      const stepLines = newCaseSteps
        .split("\n")
        .map((s) => s.trim())
        .filter(Boolean);
      const created = await api.createDeviceTestCase(projectId, {
        title: newCaseTitle.trim(),
        platform: currentDevice?.platform ?? "android",
        steps_spec: stepLines,
        tags: ["agent-driven"],
        visibility_scope: "project",
      });
      setTestCases((prev) => [created, ...prev]);
      setSelectedCaseId(created.id);
      setGoal(formatTestCaseSteps(created));
      setNewCaseTitle("");
      setNewCaseSteps("");
      setShowNewCase(false);
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "创建测试用例失败");
    } finally {
      setCreatingCase(false);
    }
  }

  async function handleStart(e: FormEvent) {
    e.preventDefault();
    const targetDeviceId = currentDevice?.id ?? selectedDeviceId;
    if (!targetDeviceId) {
      setErrorMsg("请先选择一台在线物理真机或宿主机 PC");
      return;
    }
    if (!goal.trim() && !selectedCaseId) {
      setErrorMsg("请选择一个云端测试用例或填写测试目标指令");
      return;
    }
    setBusy(true);
    setErrorMsg(null);
    try {
      const started = await api.startDeviceAgentRun(projectId, {
        device_id: targetDeviceId,
        agent_id: selectedAgentId || null,
        test_case_id: selectedCaseId || null,
        goal: goal.trim(),
        mode,
        max_steps: maxSteps,
        stream_fps: streamFps,
        dhash_threshold: dhashThreshold,
        hybrid_ui_tree:
          mode === "realtime_stream"
            ? hybridUiTreeMode === "auto"
              ? null
              : hybridUiTreeMode === "on"
            : null,
      });
      setActiveRun(started);
      void loadMetadata();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "启动云端 Agent 驱动测试失败");
    } finally {
      setBusy(false);
    }
  }

  async function handleCancel() {
    if (!activeRun) return;
    try {
      await api.cancelDeviceAgentRun(projectId, activeRun.id);
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "取消任务失败");
    }
  }

  async function handleInspectRun(runId: string) {
    setErrorMsg(null);
    try {
      const detail = await api.getDeviceAgentRun(projectId, runId);
      setActiveRun(detail);
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "加载执行详情失败");
    }
  }

  const selectedAgentObj = agents.find((a) => a.id === selectedAgentId);

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label="云端 Agent 驱动真机/PC 执行测试用例"
      className="fixed inset-0 z-50 bg-slate-900/50 flex items-center justify-end"
    >
      <div className="w-full max-w-4xl h-full bg-white shadow-2xl flex flex-col overflow-hidden">
        <div className="px-5 py-4 border-b border-slate-200 flex items-center justify-between gap-3">
          <div className="space-y-0.5">
            <div className="flex items-center gap-2">
              <Bot className="w-5 h-5 text-blue-600" />
              <h3 className="text-base font-semibold text-slate-900">
                云端 Agent 驱动测试
                {selectedAgentObj ? ` · ${selectedAgentObj.name}` : ""}
                {currentDevice ? ` → ${currentDevice.name}` : ""}
              </h3>
            </div>
            <p className="text-xs text-slate-500">
              绑定云端智能体人设与项目测试用例，在云端完成视觉推理规划；自动获取独占设备租约并在结束后归还与清理。
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭云端 Agent 测试抽屉"
            className="rounded-lg border border-slate-200 p-1.5 text-slate-500 hover:bg-slate-100"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <div className="flex-1 min-h-0 overflow-y-auto p-5 space-y-5">
          {errorMsg && (
            <div
              role="alert"
              className="rounded-lg border border-rose-200 bg-rose-50 px-4 py-2.5 text-xs text-rose-700"
            >
              {errorMsg}
            </div>
          )}

          {/* 发起表单 */}
          <form
            onSubmit={handleStart}
            className="rounded-xl border border-slate-200 bg-slate-50/70 p-4 space-y-4"
          >
            {/* 云端 Agent + 目标设备 + 测试用例绑定区 */}
            <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
              <label className="space-y-1 text-xs">
                <span className="font-medium text-slate-700 flex items-center gap-1">
                  <Bot className="w-3.5 h-3.5 text-blue-600" />
                  云端执行 Agent（来自 Agent 智能体中心）
                </span>
                <select
                  value={selectedAgentId}
                  onChange={(e) => setSelectedAgentId(e.target.value)}
                  className="w-full rounded-lg border border-slate-300 bg-white px-2.5 py-2 text-xs"
                >
                  <option value="">默认系统视觉规划器（未绑定自定义 Agent）</option>
                  {agents.map((a) => (
                    <option key={a.id} value={a.id}>
                      {a.name}（{a.category} · v{a.version}）
                    </option>
                  ))}
                </select>
              </label>

              {!device ? (
                <label className="space-y-1 text-xs">
                  <span className="font-medium text-slate-700 flex items-center gap-1">
                    <Smartphone className="w-3.5 h-3.5 text-emerald-600" />
                    目标执行设备（物理真机 / 宿主机 PC）
                  </span>
                  <select
                    value={selectedDeviceId}
                    onChange={(e) => setSelectedDeviceId(e.target.value)}
                    className="w-full rounded-lg border border-slate-300 bg-white px-2.5 py-2 text-xs"
                  >
                    <option value="">请选择在线设备...</option>
                    {devices.map((d) => (
                      <option key={d.id} value={d.id}>
                        {d.name}（{d.platform} · {d.tunnel_online ? "在线" : "离线"}）
                      </option>
                    ))}
                  </select>
                </label>
              ) : (
                <div className="space-y-1 text-xs">
                  <span className="font-medium text-slate-700 flex items-center gap-1">
                    <Smartphone className="w-3.5 h-3.5 text-emerald-600" />
                    目标执行设备
                  </span>
                  <div className="rounded-lg border border-slate-200 bg-white px-2.5 py-2 text-xs text-slate-800">
                    {device.name}（{device.platform}）
                  </div>
                </div>
              )}
            </div>

            {/* 关联云端测试用例 */}
            <div className="space-y-2">
              <div className="flex items-center justify-between gap-2">
                <label
                  htmlFor="device-agent-testcase"
                  className="text-xs font-medium text-slate-700 flex items-center gap-1"
                >
                  <FileCheck2 className="w-3.5 h-3.5 text-indigo-600" />
                  绑定云端测试用例（自动加载用例步骤供 Agent 执行）
                </label>
                <button
                  type="button"
                  onClick={() => setShowNewCase((v) => !v)}
                  className="inline-flex items-center gap-1 text-[11px] font-medium text-blue-600 hover:text-blue-700"
                >
                  <Plus className="w-3 h-3" />
                  {showNewCase ? "收起新建" : "新建测试用例"}
                </button>
              </div>
              <select
                id="device-agent-testcase"
                value={selectedCaseId}
                onChange={(e) => handleSelectTestCase(e.target.value)}
                className="w-full rounded-lg border border-slate-300 bg-white px-2.5 py-2 text-xs"
              >
                <option value="">自定义自由指令（不绑定用例）</option>
                {testCases.map((tc) => (
                  <option key={tc.id} value={tc.id}>
                    [{tc.platform}] {tc.title}
                  </option>
                ))}
              </select>

              {showNewCase && (
                <div className="rounded-lg border border-blue-200 bg-blue-50/50 p-3 space-y-2 text-xs">
                  <input
                    value={newCaseTitle}
                    onChange={(e) => setNewCaseTitle(e.target.value)}
                    placeholder="用例标题，例如：TC-BILI-HD 哔哩哔哩搜索与播放验证"
                    className="w-full rounded border border-slate-300 bg-white px-2.5 py-1.5 text-xs"
                  />
                  <textarea
                    rows={3}
                    value={newCaseSteps}
                    onChange={(e) => setNewCaseSteps(e.target.value)}
                    placeholder="每行一步测试步骤，例如：&#10;点击热门榜单并上滑浏览&#10;搜索 Rust 并进入一条视频播放页"
                    className="w-full rounded border border-slate-300 bg-white px-2.5 py-1.5 text-xs"
                  />
                  <div className="flex justify-end">
                    <button
                      type="button"
                      disabled={creatingCase}
                      onClick={() => void handleCreateQuickCase()}
                      className="rounded-md bg-blue-600 px-3 py-1.5 text-[11px] font-medium text-white hover:bg-blue-700 disabled:opacity-50"
                    >
                      {creatingCase ? "保存中..." : "保存到云端测试用例库"}
                    </button>
                  </div>
                </div>
              )}
            </div>

            <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
              <button
                type="button"
                onClick={() => setMode("turn_based")}
                className={`rounded-xl border p-3.5 text-left transition ${
                  mode === "turn_based"
                    ? "border-blue-500 bg-blue-50/70 ring-1 ring-blue-500"
                    : "border-slate-200 bg-white hover:bg-slate-50"
                }`}
              >
                <div className="flex items-center gap-2 text-xs font-semibold text-slate-900">
                  <Camera className="w-4 h-4 text-blue-600" />
                  图片 + 控件树模式（turn_based）
                </div>
                <p className="text-[11px] text-slate-500 mt-1">
                  每步采集高清截图并同步剪枝 UI 控件树（Android uiautomator / macOS 原生 AXUIElement），适合精准控件与表单定位。
                </p>
              </button>
              <button
                type="button"
                onClick={() => setMode("realtime_stream")}
                className={`rounded-xl border p-3.5 text-left transition ${
                  mode === "realtime_stream"
                    ? "border-blue-500 bg-blue-50/70 ring-1 ring-blue-500"
                    : "border-slate-200 bg-white hover:bg-slate-50"
                }`}
              >
                <div className="flex items-center gap-2 text-xs font-semibold text-slate-900">
                  <Zap className="w-4 h-4 text-amber-600" />
                  Skydive 实时流 / 混合感知模式（realtime_stream）
                </div>
                <p className="text-[11px] text-slate-500 mt-1">
                  边缘持续抽取硬件帧流并本地 8x8 dHash 去重，PC 默认按需叠加原生 AXUIElement 零偏移定位，移动端遇阻塞自动触发 uiautomator 兜底；PC 浏览器强制单标签页复用。
                </p>
              </button>
            </div>

            <div className="space-y-1">
              <label htmlFor="device-agent-goal" className="text-xs font-medium text-slate-700">
                执行目标指令（选择测试用例后可留空或按需微调）
              </label>
              <textarea
                id="device-agent-goal"
                rows={3}
                value={goal}
                onChange={(e) => setGoal(e.target.value)}
                placeholder="输入测试目标，或在上方选择一个已保存的云端测试用例..."
                className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-xs"
              />
            </div>

            <div className="flex flex-wrap items-end justify-between gap-3">
              <div className="flex flex-wrap items-center gap-3 text-xs">
                <label className="space-y-1">
                  <span className="text-slate-600 block">最大步数</span>
                  <input
                    type="number"
                    min={1}
                    max={20}
                    value={maxSteps}
                    onChange={(e) => setMaxSteps(Number(e.target.value) || 12)}
                    className="w-20 rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 text-xs"
                  />
                </label>
                {mode === "realtime_stream" && (
                  <>
                    <label className="space-y-1">
                      <span className="text-slate-600 block">流采帧率 (fps)</span>
                      <input
                        type="number"
                        min={1}
                        max={10}
                        value={streamFps}
                        onChange={(e) => setStreamFps(Number(e.target.value) || 4)}
                        className="w-20 rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 text-xs"
                      />
                    </label>
                    <label className="space-y-1">
                      <span className="text-slate-600 block">dHash 变化阈值</span>
                      <input
                        type="number"
                        min={1}
                        max={32}
                        value={dhashThreshold}
                        onChange={(e) => setDhashThreshold(Number(e.target.value) || 4)}
                        className="w-20 rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 text-xs"
                      />
                    </label>
                    <label className="space-y-1">
                      <span className="text-slate-600 block">混合控件树锚定</span>
                      <select
                        value={hybridUiTreeMode}
                        onChange={(e) =>
                          setHybridUiTreeMode(e.target.value as "auto" | "on" | "off")
                        }
                        className="rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 text-xs"
                      >
                        <option value="auto">智能混合（PC自动/移动按需）</option>
                        <option value="on">全程附带纯控件树</option>
                        <option value="off">纯视觉（关闭控件树）</option>
                      </select>
                    </label>
                  </>
                )}
              </div>

              <div className="flex items-center gap-2">
                {runPending && (
                  <button
                    type="button"
                    onClick={() => void handleCancel()}
                    className="inline-flex items-center gap-1 rounded-lg border border-rose-200 bg-rose-50 px-3 py-2 text-xs font-medium text-rose-700 hover:bg-rose-100"
                  >
                    <Square className="w-3.5 h-3.5" />
                    停止任务
                  </button>
                )}
                <button
                  type="submit"
                  disabled={busy || runPending}
                  className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-4 py-2 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
                >
                  {busy ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin" />
                  ) : (
                    <Play className="w-3.5 h-3.5" />
                  )}
                  启动云端 Agent 驱动测试用例
                </button>
              </div>
            </div>
          </form>

          {/* 当前运行轨迹 */}
          {activeRun && (
            <section className="rounded-xl border border-slate-200 bg-white p-4 space-y-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="font-semibold text-sm text-slate-900">
                    运行实例 {activeRun.id}
                  </span>
                  {activeRun.agent_name && (
                    <span className="inline-flex items-center gap-1 rounded-full border border-indigo-200 bg-indigo-50 px-2 py-0.5 text-[11px] font-medium text-indigo-800">
                      <Bot className="w-3 h-3" />
                      Agent：{activeRun.agent_name}
                    </span>
                  )}
                  {activeRun.test_case_title && (
                    <span className="inline-flex items-center gap-1 rounded-full border border-teal-200 bg-teal-50 px-2 py-0.5 text-[11px] font-medium text-teal-800">
                      <FileCheck2 className="w-3 h-3" />
                      用例：{activeRun.test_case_title}
                    </span>
                  )}
                  <span
                    className={`inline-flex rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(
                      activeRun.mode === "realtime_stream" ? "amber" : "blue",
                    )}`}
                  >
                    {activeRun.mode === "realtime_stream"
                      ? (activeRun.steps ?? []).some((s) => s.ui_nodes_count > 0)
                        ? "Skydive 混合流 + 原生控件树"
                        : "Skydive 实时流"
                      : "图片 + 控件树"}
                  </span>
                  <span
                    className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(
                      activeRun.acceptance_outcome === "passed"
                        ? "emerald"
                        : runPending
                          ? "blue"
                          : activeRun.acceptance_outcome === "failed" ? "rose" : "amber",
                    )}`}
                  >
                    {runPending && <Loader2 className="w-3 h-3 animate-spin" />}
                    {activeRun.acceptance_outcome === "passed" && <CheckCircle2 className="w-3 h-3" />}
                    {activeRun.acceptance_outcome === "failed" && <AlertTriangle className="w-3 h-3" />}
                    {activeRun.status === "needs_reconciliation" ? "动作结果待核对"
                      : activeRun.status === "queued" ? "排队中"
                      : activeRun.status === "running" ? "运行中"
                      : activeRun.status === "cancelled" ? "已取消"
                      : activeRun.acceptance_outcome === "passed" ? "验收通过"
                      : activeRun.acceptance_outcome === "failed" ? "验收未通过" : "验收未判定"}
                  </span>
                </div>
                <div className="text-[11px] text-slate-500">
                  云端模型：{activeRun.model_name ?? "-"}
                  {activeRun.mode === "realtime_stream" && (
                    <>
                      {" "}
                      · 观测关键帧 {activeRun.stream_frames_observed} · dHash 跳过静态帧{" "}
                      {activeRun.stream_frames_skipped_static}
                    </>
                  )}
                </div>
              </div>

              {activeRun.verdict && (
                <div className="rounded-lg border border-slate-200 bg-slate-50 px-3 py-2 text-xs text-slate-900">
                  执行摘要：{activeRun.verdict}
                </div>
              )}

              <div className="space-y-3">
                {(activeRun.steps ?? []).length === 0 ? (
                  <div className="text-xs text-slate-400 text-center py-6">
                    {activeRun.status === "running"
                      ? "正在通过隧道采集真机/PC 画面并由云端 Agent 规划首步动作..."
                      : activeRun.status === "queued" ? "等待设备空闲及上次使用洗消完成…" : "暂无步骤轨迹"}
                  </div>
                ) : (
                  (activeRun.steps ?? []).map((st) => (
                    <div
                      key={st.id}
                      className="rounded-lg border border-slate-200 bg-slate-50/50 p-3 space-y-2 text-xs"
                    >
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="flex items-center gap-2 font-medium text-slate-900">
                          <span>步骤 #{st.step_index}</span>
                          <span className="rounded bg-blue-100 text-blue-800 px-1.5 py-0.5 font-mono text-[11px]">
                            {st.action_type}
                          </span>
                          {st.ui_nodes_count > 0 && (
                            <span className="text-[11px] text-slate-500">
                              控件树 {st.ui_nodes_count} 节点
                            </span>
                          )}
                          {st.dhash_hex && (
                            <span className="font-mono text-[10px] text-slate-500">
                              dHash={st.dhash_hex.slice(0, 8)} Δ{st.changed_bits}b
                            </span>
                          )}
                        </div>
                        <span className="text-[11px] text-slate-400">{st.duration_ms} ms</span>
                      </div>
                      <p className="text-slate-700">云端推理：{st.thought}</p>
                      <div
                        className={`rounded px-2.5 py-1 text-[11px] ${
                          st.receipt_ok
                            ? "bg-emerald-50 text-emerald-800 border border-emerald-200"
                            : "bg-rose-50 text-rose-800 border border-rose-200"
                        }`}
                      >
                        边缘回执：{st.receipt_summary}
                      </div>
                      {(st.before_artifact_id || st.after_artifact_id) && (
                        <div className="grid grid-cols-2 gap-2 pt-1">
                          {st.before_artifact_id && artifactUrls[st.before_artifact_id] && (
                            <div className="space-y-1">
                              <div className="text-[10px] text-slate-500">执行前画面</div>
                              <img
                                src={artifactUrls[st.before_artifact_id]}
                                alt={`步骤 ${st.step_index} 执行前`}
                                className="rounded border border-slate-200 max-h-40 object-contain bg-slate-900"
                              />
                            </div>
                          )}
                          {st.after_artifact_id && artifactUrls[st.after_artifact_id] && (
                            <div className="space-y-1">
                              <div className="text-[10px] text-slate-500">执行后画面</div>
                              <img
                                src={artifactUrls[st.after_artifact_id]}
                                alt={`步骤 ${st.step_index} 执行后`}
                                className="rounded border border-slate-200 max-h-40 object-contain bg-slate-900"
                              />
                            </div>
                          )}
                        </div>
                      )}
                    </div>
                  ))
                )}
              </div>
            </section>
          )}

          {/* 历史私有任务记录 */}
          {recentRuns.length > 0 && (
            <section className="rounded-xl border border-slate-200 bg-white overflow-hidden">
              <div className="px-4 py-2.5 border-b border-slate-100 text-xs font-semibold text-slate-800">
                近期云端 Agent 驱动记录（默认仅本人可见）
              </div>
              <div className="divide-y divide-slate-100">
                {recentRuns.map((r) => (
                  <button
                    key={r.id}
                    type="button"
                    onClick={() => void handleInspectRun(r.id)}
                    className="w-full px-4 py-2.5 text-left hover:bg-slate-50 flex items-center justify-between gap-3 text-xs"
                  >
                    <div className="min-w-0 space-y-0.5">
                      <div className="font-medium text-slate-800 truncate">
                        {r.test_case_title ? `[${r.test_case_title}] ` : ""}
                        {r.goal}
                      </div>
                      <div className="text-[11px] text-slate-500">
                        {r.agent_name ? `Agent：${r.agent_name} · ` : ""}
                        {r.mode === "realtime_stream" ? "Skydive 实时流" : "图片 + 控件树"} ·{" "}
                        {r.status} · {formatDateTime(r.started_at)}
                      </div>
                    </div>
                    <span className="text-blue-600 shrink-0">查看轨迹</span>
                  </button>
                ))}
              </div>
            </section>
          )}
        </div>
      </div>
    </div>
  );
}
