import { useEffect, useMemo, useState, type FormEvent } from "react";
import {
  Bot,
  CheckCircle2,
  KeyRound,
  Laptop,
  Play,
  Plus,
  ShieldCheck,
  Smartphone,
  Globe,
  X,
  AlertTriangle,
} from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import { badgeClass } from "../../lib/labels";
import type {
  AgentItem,
  BatchRunDispatchResult,
  DeviceAgentMode,
  RegisteredDevice,
  TestCredentialItem,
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
  const [credentials, setCredentials] = useState<TestCredentialItem[]>([]);
  const [loading, setLoading] = useState(true);

  const [selectedAgentId, setSelectedAgentId] = useState<string>("");
  const [selectedDeviceIds, setSelectedDeviceIds] = useState<string[]>([]);
  const [selectedCredIds, setSelectedCredIds] = useState<string[]>([]);
  const [mode, setMode] = useState<DeviceAgentMode>("realtime_stream");
  const [maxSteps, setMaxSteps] = useState(12);

  // Quick-add encrypted test credential inside modal
  const [showAddCred, setShowAddCred] = useState(false);
  const [credLabel, setCredLabel] = useState("");
  const [credTarget, setCredTarget] = useState("");
  const [credUser, setCredUser] = useState("");
  const [credPass, setCredPass] = useState("");
  const [credNotes, setCredNotes] = useState("");
  const [credScope, setCredScope] = useState<"private" | "project">("private");
  const [savingCred, setSavingCred] = useState(false);

  const [submitting, setSubmitting] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [dispatchResult, setDispatchResult] = useState<BatchRunDispatchResult | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    setLoading(true);
    Promise.all([
      api.listAgents(projectId, controller.signal).catch(() => [] as AgentItem[]),
      api.listRegisteredDevices(projectId, controller.signal).catch(() => null),
      api.listTestCredentials(projectId, controller.signal).catch(() => [] as TestCredentialItem[]),
    ])
      .then(([agentList, devRes, credList]) => {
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
        setCredentials(credList);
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

  function toggleCred(id: string) {
    setSelectedCredIds((prev) =>
      prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id],
    );
  }

  async function handleQuickCreateCred(e: FormEvent) {
    e.preventDefault();
    setSavingCred(true);
    setErrorMsg(null);
    try {
      const created = await api.createTestCredential(projectId, {
        label: credLabel,
        target_scope: credTarget,
        username: credUser,
        password: credPass,
        notes: credNotes,
        visibility_scope: credScope,
      });
      setCredentials((prev) => [created, ...prev]);
      setSelectedCredIds((prev) => [...prev, created.id]);
      setCredLabel("");
      setCredTarget("");
      setCredUser("");
      setCredPass("");
      setCredNotes("");
      setShowAddCred(false);
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "保存加密测试账号失败");
    } finally {
      setSavingCred(false);
    }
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
        credential_ids: selectedCredIds,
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
              选择执行智能体、多台在线目标设备与加密测试账号，云端 Agent 将自动编排并带回每步实拍证据。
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
                已成功派发 {dispatchResult.started.length} 个云端 Agent 自动化测试任务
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
                    min={2}
                    max={40}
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

              {/* 4. 加密测试账号与密码配置 */}
              <div className="rounded-xl border border-indigo-200 bg-indigo-50/35 p-4 space-y-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div>
                    <div className="text-xs font-semibold text-indigo-950 flex items-center gap-1.5">
                      <KeyRound className="w-3.5 h-3.5 text-indigo-600" />
                      4. 测试账号与密码（AES-256-GCM 加密凭据，按需勾选）
                    </div>
                    <p className="text-[11px] text-indigo-800/80 mt-0.5">
                      密码仅在云端加密存储，模型上下文只能看到安全占位符{" "}
                      <code className="rounded bg-white px-1">{"{{CRED:id:password}}"}</code>
                      ，物理输入瞬间由安全网关解密代填，绝不泄露明文。
                    </p>
                  </div>
                  <button
                    type="button"
                    onClick={() => setShowAddCred((v) => !v)}
                    className="inline-flex items-center gap-1 rounded-lg border border-indigo-200 bg-white px-2.5 py-1.5 text-xs font-medium text-indigo-700 hover:bg-indigo-50"
                  >
                    <Plus className="w-3.5 h-3.5" />
                    {showAddCred ? "收起新增" : "新增加密测试账号"}
                  </button>
                </div>

                {showAddCred && (
                  <div className="rounded-lg border border-indigo-200 bg-white p-3.5 space-y-2.5 text-xs">
                    <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
                      <input
                        required
                        value={credLabel}
                        onChange={(e) => setCredLabel(e.target.value)}
                        placeholder="账号标签（如：测试环境普通用户）"
                        className="rounded-lg border border-slate-300 px-2.5 py-1.5"
                      />
                      <input
                        value={credTarget}
                        onChange={(e) => setCredTarget(e.target.value)}
                        placeholder="适用目标应用/域名（如：订单风控测试后台）"
                        className="rounded-lg border border-slate-300 px-2.5 py-1.5"
                      />
                      <input
                        required
                        value={credUser}
                        onChange={(e) => setCredUser(e.target.value)}
                        placeholder="测试账号用户名 / 手机号 / 邮箱"
                        className="rounded-lg border border-slate-300 px-2.5 py-1.5"
                      />
                      <input
                        required
                        type="password"
                        value={credPass}
                        onChange={(e) => setCredPass(e.target.value)}
                        placeholder="测试密码（仅密文存储，永不回显）"
                        className="rounded-lg border border-slate-300 px-2.5 py-1.5"
                      />
                    </div>
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex items-center gap-2 flex-1 min-w-[200px]">
                        <input
                          value={credNotes}
                          onChange={(e) => setCredNotes(e.target.value)}
                          placeholder="可选备注（如：角色为普通买家）"
                          className="flex-1 rounded-lg border border-slate-300 px-2.5 py-1.5"
                        />
                        <select
                          value={credScope}
                          onChange={(e) => setCredScope(e.target.value as "private" | "project")}
                          className="rounded-lg border border-slate-300 bg-white px-2.5 py-1.5"
                        >
                          <option value="private">仅本人可用</option>
                          <option value="project">项目共享</option>
                        </select>
                      </div>
                      <button
                        type="button"
                        disabled={savingCred || !credLabel.trim() || !credUser.trim() || !credPass}
                        onClick={(ev) => void handleQuickCreateCred(ev)}
                        className="rounded-lg bg-indigo-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-indigo-700 disabled:opacity-50"
                      >
                        {savingCred ? "加密保存中..." : "加密保存并勾选"}
                      </button>
                    </div>
                  </div>
                )}

                {credentials.length === 0 ? (
                  <div className="text-[11px] text-indigo-800/70">
                    当前项目尚未配置测试账号凭据；若被测业务无需登录可直接启动，否则请点击右上角「新增加密测试账号」。
                  </div>
                ) : (
                  <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
                    {credentials.map((c) => {
                      const checked = selectedCredIds.includes(c.id);
                      return (
                        <label
                          key={c.id}
                          className={`flex items-start gap-2 rounded-lg border p-2.5 cursor-pointer bg-white ${
                            checked ? "border-indigo-400 ring-1 ring-indigo-300" : "border-slate-200"
                          }`}
                        >
                          <input
                            type="checkbox"
                            checked={checked}
                            onChange={() => toggleCred(c.id)}
                            className="mt-0.5"
                          />
                          <div className="min-w-0 text-xs">
                            <div className="font-medium text-slate-900 flex items-center gap-1.5">
                              <span>{c.label}</span>
                              <span
                                className={`rounded-full border px-1.5 py-0.2 text-[10px] ${badgeClass(
                                  c.visibility_scope === "project" ? "blue" : "neutral",
                                )}`}
                              >
                                {c.visibility_scope === "project" ? "项目共享" : "私有"}
                              </span>
                            </div>
                            <div className="text-[11px] text-slate-500">
                              账号：{c.username} · 密码：{c.masked_password}
                              {c.target_scope ? ` · ${c.target_scope}` : ""}
                            </div>
                          </div>
                        </label>
                      );
                    })}
                  </div>
                )}
              </div>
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
