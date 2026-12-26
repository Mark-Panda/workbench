import { useCallback, useEffect, useMemo, useState, type FormEvent } from "react";
import {
  Smartphone,
  Laptop,
  Globe,
  RefreshCw,
  Search,
  ArrowRightLeft,
  ShieldCheck,
  CheckCircle2,
  XCircle,
  Power,
  Trash2,
  SlidersHorizontal,
  MonitorPlay,
  KeyRound,
  Wifi,
  Bot,
  Server,
  Radar,
  ArrowUpRight,
} from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import { badgeClass, formatDateTime } from "../../lib/labels";
import type {
  DeviceDiscoveryItem,
  DeviceListResponse,
  DevicePrivacyPolicy,
  EdgeAgentSummary,
  RegisteredDevice,
  TestPoolDevice,
} from "../../lib/types";
import { DeviceAgentDrawer } from "./DeviceAgentDrawer";
import { DeviceViewportDrawer } from "./DeviceViewportDrawer";

function DevicePlatformBadgeIcon({ platform }: { platform: string }) {
  if (platform === "harmony") {
    return (
      <span
        className="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-lg border border-rose-200 bg-rose-50 text-rose-600"
        title="HarmonyOS 鸿蒙真机"
      >
        <Smartphone className="w-4 h-4" />
      </span>
    );
  }
  if (platform === "android") {
    return (
      <span
        className="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-lg border border-emerald-200 bg-emerald-50 text-emerald-600"
        title="Android 真机"
      >
        <Smartphone className="w-4 h-4" />
      </span>
    );
  }
  if (platform === "ios") {
    return (
      <span
        className="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-lg border border-indigo-200 bg-indigo-50 text-indigo-600"
        title="iOS 真机"
      >
        <Smartphone className="w-4 h-4" />
      </span>
    );
  }
  if (platform.startsWith("desktop_")) {
    return (
      <span
        className="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-lg border border-blue-200 bg-blue-50 text-blue-600"
        title="宿主机桌面 PC"
      >
        <Laptop className="w-4 h-4" />
      </span>
    );
  }
  return (
    <span
      className="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-lg border border-slate-200 bg-slate-100 text-slate-600"
      title="Web 自动化浏览器槽位"
    >
      <Globe className="w-4 h-4" />
    </span>
  );
}

interface DeviceManagementFeatureProps {
  api: WorkbenchApiClient;
  tenantId: string;
  projectId: string;
  initialEdgeAgentId?: string | null;
  onClearEdgeAgentFilter?: () => void;
  onJumpToEdgeNode?: (agentId: string) => void;
}

const PLATFORM_LABELS: Record<string, string> = {
  desktop_macos: "macOS 宿主机",
  desktop_windows: "Windows 宿主机",
  desktop_linux: "Linux 宿主机",
  android: "Android 真机",
  ios: "iOS 真机",
  harmony: "HarmonyOS 真机",
  web: "Web 浏览器",
};

const VISIBILITY_LABELS: Record<string, string> = {
  owner_only: "仅本人私用",
  project: "项目共享",
  tenant: "租户共享",
};

const AGENT_MODE_LABELS: Record<string, string> = {
  desktop_gui: "桌面端节点",
  rack_daemon: "机架节点",
};

function defaultPrivacyPolicy(): DevicePrivacyPolicy {
  return {
    allowed_bundle_ids: [],
    blur_on_escape: true,
    clear_clipboard_on_release: true,
    force_stop_app_on_release: true,
    clear_app_data_on_release: false,
  };
}

export function DeviceManagementFeature({
  api,
  tenantId,
  projectId,
  initialEdgeAgentId,
  onClearEdgeAgentFilter,
  onJumpToEdgeNode,
}: DeviceManagementFeatureProps) {
  const [deviceList, setDeviceList] = useState<DeviceListResponse>({
    items: [],
    summary: { total: 0, ready_schedulable: 0, offline: 0, disabled: 0 },
  });
  const [discoveries, setDiscoveries] = useState<DeviceDiscoveryItem[]>([]);
  const [agents, setAgents] = useState<EdgeAgentSummary[]>([]);
  const [poolDevices, setPoolDevices] = useState<Record<string, TestPoolDevice>>({});
  const [viewportTarget, setViewportTarget] = useState<{
    device: TestPoolDevice;
    mode: "view_only" | "control";
  } | null>(null);
  const [agentTarget, setAgentTarget] = useState<TestPoolDevice | null>(null);
  const [loading, setLoading] = useState(true);
  const [scanning, setScanning] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);

  // Filters
  const [platformFilter, setPlatformFilter] = useState("all");
  const [agentFilter, setAgentFilter] = useState<string>(initialEdgeAgentId ?? "all");
  const [searchQuery, setSearchQuery] = useState("");

  // Edit device drawer/panel
  const [editingDevice, setEditingDevice] = useState<RegisteredDevice | null>(null);
  const [editName, setEditName] = useState("");
  const [editTags, setEditTags] = useState("");
  const [editScope, setEditScope] = useState<"owner_only" | "project" | "tenant">("owner_only");
  const [editPrivacy, setEditPrivacy] = useState<DevicePrivacyPolicy>(defaultPrivacyPolicy);
  const [confirmDeregisterId, setConfirmDeregisterId] = useState<string | null>(null);

  useEffect(() => {
    if (initialEdgeAgentId) {
      setAgentFilter(initialEdgeAgentId);
    }
  }, [initialEdgeAgentId]);

  const loadAll = useCallback(
    async (signal?: AbortSignal) => {
      setLoading(true);
      try {
        const [devResp, discResp, agentResp, poolResp] = await Promise.all([
          api.listRegisteredDevices(projectId, signal),
          api.listDeviceDiscoveries(tenantId, signal),
          api.listEdgeAgents(tenantId, signal),
          api.listTestPoolDevices(projectId, signal).catch(() => [] as TestPoolDevice[]),
        ]);
        if (signal?.aborted) return;
        setDeviceList(devResp);
        // 仅展示来自实时在线节点的待纳管发现
        setDiscoveries(discResp.filter((d) => d.present));
        setAgents(agentResp.filter((a) => a.status === "online"));
        const poolMap: Record<string, TestPoolDevice> = {};
        for (const p of poolResp) {
          poolMap[p.id] = p;
        }
        setPoolDevices(poolMap);
      } catch (err) {
        if (!signal?.aborted) {
          setFeedback({
            kind: "err",
            text: err instanceof ApiClientError ? err.message : "加载实时在线设备失败",
          });
        }
      } finally {
        if (!signal?.aborted) setLoading(false);
      }
    },
    [api, tenantId, projectId],
  );

  useEffect(() => {
    const controller = new AbortController();
    setEditingDevice(null);
    setConfirmDeregisterId(null);
    setViewportTarget(null);
    void loadAll(controller.signal);
    return () => controller.abort();
  }, [loadAll]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setEditingDevice(null);
        setConfirmDeregisterId(null);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  // 严格只保留生效中、实时在线可用的设备（断连/离线/已停用的一律不展示）
  const liveOnlineDevices = useMemo(() => {
    return deviceList.items.filter((d) => {
      const pool = poolDevices[d.id];
      const online =
        d.registry_state === "registered" &&
        (d.effective_online ?? (d.status === "ready" || d.status === "online")) &&
        (pool ? pool.tunnel_online : d.agent_status === "online");
      return online;
    });
  }, [deviceList.items, poolDevices]);

  const filteredDevices = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return liveOnlineDevices.filter((d) => {
      if (platformFilter !== "all" && d.platform !== platformFilter) return false;
      if (agentFilter !== "all" && d.edge_agent_id !== agentFilter) return false;
      if (!q) return true;
      const displayName = (d.standard_name || d.name).toLowerCase();
      return (
        displayName.includes(q) ||
        d.name.toLowerCase().includes(q) ||
        d.agent_hostname.toLowerCase().includes(q) ||
        d.masked_identity.toLowerCase().includes(q) ||
        d.tags.some((t) => t.toLowerCase().includes(q))
      );
    });
  }, [liveOnlineDevices, platformFilter, agentFilter, searchQuery]);

  async function handleScanDevices() {
    setScanning(true);
    setFeedback(null);
    try {
      const res = await api.scanActiveDevices(
        tenantId,
        projectId,
        agentFilter !== "all" ? agentFilter : null,
      );
      setFeedback({
        kind: res.online_agents > 0 ? "ok" : "err",
        text: res.message,
      });
      await loadAll();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "实时检测设备失败",
      });
    } finally {
      setScanning(false);
    }
  }

  async function handleConfirmDiscovery(disc: DeviceDiscoveryItem) {
    setBusyId(disc.discovery_id);
    setFeedback(null);
    try {
      const targetName = disc.suggested_name?.trim() || disc.display_name;
      await api.registerDevice(projectId, {
        discovery_id: disc.discovery_id,
        name: targetName,
        visibility_scope: "owner_only",
        privacy_policy: defaultPrivacyPolicy(),
      });
      setFeedback({
        kind: "ok",
        text: `已按规范命名纳管实时设备「${targetName}」（归属节点：${disc.agent_hostname}）。`,
      });
      await loadAll();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "确认纳管设备失败",
      });
    } finally {
      setBusyId(null);
    }
  }

  async function handleTransferDiscovery(disc: DeviceDiscoveryItem) {
    if (!disc.transfer_candidate_device_id) return;
    const existing = deviceList.items.find((d) => d.id === disc.transfer_candidate_device_id);
    if (!existing) {
      setFeedback({ kind: "err", text: "未找到原已注册设备，请刷新后重试。" });
      return;
    }
    setBusyId(disc.discovery_id);
    setFeedback(null);
    try {
      const updated = await api.transferDevice(
        projectId,
        existing.id,
        existing.etag,
        disc.discovery_id,
      );
      setFeedback({
        kind: "ok",
        text: `设备「${updated.standard_name || updated.name}」已实时切换至在线节点 ${updated.agent_hostname}（第 ${updated.binding_generation} 代）。`,
      });
      await loadAll();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "跨节点切换失败",
      });
    } finally {
      setBusyId(null);
    }
  }

  async function handleDismissDiscovery(disc: DeviceDiscoveryItem) {
    setBusyId(disc.discovery_id);
    setFeedback(null);
    try {
      await api.dismissDeviceDiscovery(tenantId, disc.discovery_id);
      setFeedback({ kind: "ok", text: `已忽略此次发现「${disc.suggested_name || disc.display_name}」。` });
      await loadAll();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "忽略发现失败",
      });
    } finally {
      setBusyId(null);
    }
  }

  async function handleToggleSchedule(dev: RegisteredDevice) {
    setBusyId(dev.id);
    setFeedback(null);
    try {
      await api.patchDevice(projectId, dev.id, dev.etag, { allow_schedule: !dev.allow_schedule });
      setFeedback({
        kind: "ok",
        text: `已将设备「${dev.standard_name || dev.name}」设为${!dev.allow_schedule ? "允许自动调度" : "暂停自动调度"}。`,
      });
      await loadAll();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "更新调度策略失败",
      });
    } finally {
      setBusyId(null);
    }
  }

  async function handleDisableDevice(dev: RegisteredDevice) {
    setBusyId(dev.id);
    setFeedback(null);
    try {
      await api.patchDevice(projectId, dev.id, dev.etag, { enabled: false });
      setFeedback({
        kind: "ok",
        text: `已停用设备「${dev.standard_name || dev.name}」（已移出生效在线设备视图）。`,
      });
      await loadAll();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "停用设备失败",
      });
    } finally {
      setBusyId(null);
    }
  }

  function openEditPanel(dev: RegisteredDevice) {
    setEditingDevice(dev);
    setEditName(dev.standard_name || dev.name);
    setEditTags(dev.tags.join(", "));
    const scope =
      dev.visibility_scope === "project" || dev.visibility_scope === "tenant"
        ? dev.visibility_scope
        : "owner_only";
    setEditScope(scope);
    const p = dev.privacy_policy ?? {};
    setEditPrivacy({
      allowed_bundle_ids: Array.isArray(p.allowed_bundle_ids) ? p.allowed_bundle_ids : [],
      blur_on_escape: p.blur_on_escape ?? true,
      clear_clipboard_on_release: p.clear_clipboard_on_release ?? true,
      force_stop_app_on_release: p.force_stop_app_on_release ?? true,
      clear_app_data_on_release: p.clear_app_data_on_release ?? false,
    });
  }

  async function handleSaveEdit(e: FormEvent) {
    e.preventDefault();
    if (!editingDevice) return;
    setBusyId(editingDevice.id);
    setFeedback(null);
    try {
      const tags = editTags
        .split(",")
        .map((t) => t.trim())
        .filter(Boolean);
      await api.patchDevice(projectId, editingDevice.id, editingDevice.etag, {
        name: editName.trim(),
        tags,
        visibility_scope: editScope,
        privacy_policy: editPrivacy,
      });
      setEditingDevice(null);
      setFeedback({ kind: "ok", text: "已更新设备命名与隐私策略。" });
      await loadAll();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "保存设备配置失败",
      });
    } finally {
      setBusyId(null);
    }
  }

  async function handleDeregister(dev: RegisteredDevice) {
    setBusyId(dev.id);
    setFeedback(null);
    try {
      await api.deregisterDevice(projectId, dev.id);
      setConfirmDeregisterId(null);
      setFeedback({ kind: "ok", text: `已注销设备「${dev.standard_name || dev.name}」。` });
      await loadAll();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "注销设备失败",
      });
    } finally {
      setBusyId(null);
    }
  }

  return (
    <div className="space-y-6">
      {/* 页头：突出「检测设备」与实时在线语义 */}
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div>
          <h2 className="text-xl font-semibold text-slate-900 flex items-center gap-2">
            <Smartphone className="w-5 h-5 text-blue-600" />
            实时生效设备管理
          </h2>
          <p className="text-sm text-slate-500 mt-1">
            仅展示当前实时在线、可直接投屏与 Agent 调度的有效设备（断连与历史离线设备自动隐藏）；统一按「用户-设备名称-型号-类型」规范命名并关联所属边缘节点。
          </p>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => void loadAll()}
            disabled={loading}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-2 text-xs font-medium text-slate-700 hover:bg-slate-50"
          >
            <RefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
            刷新列表
          </button>
          <button
            type="button"
            onClick={() => void handleScanDevices()}
            disabled={scanning}
            className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-2 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-60"
          >
            <Radar className={`w-3.5 h-3.5 ${scanning ? "animate-spin" : ""}`} />
            {scanning ? "正在检测硬件..." : "检测设备"}
          </button>
        </div>
      </div>

      {/* 顶部实时健康指标 */}
      <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
        <div className="rounded-xl border border-emerald-200 bg-emerald-50/40 p-4 flex items-center justify-between">
          <div>
            <div className="text-xs text-emerald-800">实时生效可用设备</div>
            <div className="text-2xl font-bold text-emerald-700 mt-1">
              {liveOnlineDevices.length}
            </div>
          </div>
          <Wifi className="w-7 h-7 text-emerald-500/70" />
        </div>
        <div className="rounded-xl border border-blue-200 bg-blue-50/40 p-4 flex items-center justify-between">
          <div>
            <div className="text-xs text-blue-800">在线边缘节点</div>
            <div className="text-2xl font-bold text-blue-700 mt-1">{agents.length}</div>
          </div>
          <Server className="w-7 h-7 text-blue-500/70" />
        </div>
        <div className="rounded-xl border border-amber-200 bg-amber-50/40 p-4 flex items-center justify-between">
          <div>
            <div className="text-xs text-amber-800">新检测到待纳管设备</div>
            <div className="text-2xl font-bold text-amber-700 mt-1">{discoveries.length}</div>
          </div>
          <Radar className="w-7 h-7 text-amber-500/70" />
        </div>
      </div>

      {feedback && (
        <div
          role="status"
          className={`rounded-lg border px-4 py-3 text-xs ${
            feedback.kind === "ok"
              ? "border-emerald-200 bg-emerald-50 text-emerald-800"
              : "border-rose-200 bg-rose-50 text-rose-800"
          }`}
        >
          {feedback.text}
        </div>
      )}

      {/* 实时检测到的待确认纳管队列 */}
      {discoveries.length > 0 && (
        <section className="rounded-xl border border-amber-200 bg-amber-50/50 p-4 space-y-3">
          <div className="flex items-center justify-between">
            <h3 className="text-xs font-semibold text-amber-900 flex items-center gap-1.5">
              <Radar className="w-4 h-4 text-amber-600" />
              边缘节点实时检出的新设备（{discoveries.length} 台待纳管）
            </h3>
            <span className="text-[11px] text-amber-700">
              确认纳管将自动采用「用户-设备名称-型号-类型」唯一规范命名
            </span>
          </div>
          <div className="space-y-2">
            {discoveries.map((disc) => (
              <div
                key={disc.discovery_id}
                className="rounded-lg border border-amber-200 bg-white p-3.5 flex flex-wrap sm:flex-nowrap items-center justify-between gap-3"
              >
                <div className="space-y-1 min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="font-semibold text-sm text-slate-900 break-all">
                      {disc.suggested_name || disc.display_name}
                    </span>
                    <span
                      className={`rounded-full border px-2 py-0.5 text-[11px] ${badgeClass("blue")}`}
                    >
                      {PLATFORM_LABELS[disc.platform] ?? disc.platform}
                    </span>
                    <span className="inline-flex items-center gap-1 rounded-full border border-emerald-200 bg-emerald-50 px-2 py-0.5 text-[11px] text-emerald-800">
                      <Server className="w-3 h-3" />
                      所属节点：{disc.agent_hostname}
                    </span>
                  </div>
                  <div className="text-xs text-slate-500">
                    硬件标识：{disc.masked_identity} · 就绪度：{disc.readiness} · 检出时间：
                    {formatDateTime(disc.seen_at)}
                  </div>
                </div>
                <div className="flex items-center gap-2 shrink-0">
                  {disc.transfer_candidate_device_id ? (
                    <button
                      type="button"
                      disabled={busyId === disc.discovery_id}
                      onClick={() => void handleTransferDiscovery(disc)}
                      className="inline-flex items-center gap-1 rounded-lg bg-amber-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-amber-700"
                    >
                      <ArrowRightLeft className="w-3.5 h-3.5" />
                      切换至当前节点
                    </button>
                  ) : (
                    <button
                      type="button"
                      disabled={busyId === disc.discovery_id || disc.readiness !== "ready"}
                      onClick={() => void handleConfirmDiscovery(disc)}
                      className="inline-flex items-center gap-1 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
                    >
                      <CheckCircle2 className="w-3.5 h-3.5" />
                      确认纳管
                    </button>
                  )}
                  <button
                    type="button"
                    disabled={busyId === disc.discovery_id}
                    onClick={() => void handleDismissDiscovery(disc)}
                    className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs text-slate-600 hover:bg-slate-50"
                  >
                    <XCircle className="w-3.5 h-3.5" />
                    忽略
                  </button>
                </div>
              </div>
            ))}
          </div>
        </section>
      )}

      {/* 编辑配置与隐私策略 */}
      {editingDevice && (
        <form
          onSubmit={handleSaveEdit}
          className="rounded-xl border border-slate-300 bg-white p-5 space-y-4 shadow-xs"
        >
          <div className="flex items-center justify-between">
            <h3 className="text-sm font-semibold text-slate-900 flex items-center gap-2">
              <ShieldCheck className="w-4 h-4 text-blue-600" />
              编辑设备命名与隐私策略：{editingDevice.standard_name || editingDevice.name}
            </h3>
            <button
              type="button"
              onClick={() => setEditingDevice(null)}
              className="text-xs text-slate-500 hover:text-slate-800"
            >
              关闭
            </button>
          </div>
          <div className="grid grid-cols-1 md:grid-cols-3 gap-4 text-xs">
            <label className="space-y-1">
              <span className="font-medium text-slate-700">规范设备名称（用户-名称-型号-类型）</span>
              <input
                required
                value={editName}
                onChange={(e) => setEditName(e.target.value)}
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm"
              />
            </label>
            <label className="space-y-1">
              <span className="font-medium text-slate-700">可见与共享范围</span>
              <select
                value={editScope}
                onChange={(e) =>
                  setEditScope(e.target.value as "owner_only" | "project" | "tenant")
                }
                className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
              >
                <option value="owner_only">仅本人私用</option>
                <option value="project">当前项目共享</option>
                <option value="tenant">租户共享池</option>
              </select>
            </label>
            <label className="space-y-1">
              <span className="font-medium text-slate-700">调度标签（逗号分隔）</span>
              <input
                value={editTags}
                onChange={(e) => setEditTags(e.target.value)}
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm"
              />
            </label>
          </div>
          <div className="rounded-lg bg-slate-50 border border-slate-200 p-4 space-y-2">
            <div className="text-xs font-medium text-slate-800">任务释放与隐私边界策略</div>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5 text-xs text-slate-700">
              <label className="flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={editPrivacy.blur_on_escape}
                  onChange={(e) =>
                    setEditPrivacy((prev) => ({ ...prev, blur_on_escape: e.target.checked }))
                  }
                />
                切出白名单应用时自动模糊画面并暂停远控
              </label>
              <label className="flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={editPrivacy.clear_clipboard_on_release}
                  onChange={(e) =>
                    setEditPrivacy((prev) => ({
                      ...prev,
                      clear_clipboard_on_release: e.target.checked,
                    }))
                  }
                />
                释放租约时自动清空剪贴板
              </label>
              <label className="flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={editPrivacy.force_stop_app_on_release}
                  onChange={(e) =>
                    setEditPrivacy((prev) => ({
                      ...prev,
                      force_stop_app_on_release: e.target.checked,
                    }))
                  }
                />
                释放租约时强制结束被测应用进程
              </label>
              <label className="flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={editPrivacy.clear_app_data_on_release}
                  onChange={(e) =>
                    setEditPrivacy((prev) => ({
                      ...prev,
                      clear_app_data_on_release: e.target.checked,
                    }))
                  }
                />
                释放租约时清理被测应用本地缓存数据
              </label>
            </div>
          </div>
          <div className="flex justify-end gap-2">
            <button
              type="button"
              onClick={() => setEditingDevice(null)}
              className="rounded-lg border border-slate-200 px-3 py-1.5 text-xs text-slate-700"
            >
              取消
            </button>
            <button
              type="submit"
              disabled={busyId === editingDevice.id}
              className="rounded-lg bg-blue-600 px-4 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
            >
              保存更改
            </button>
          </div>
        </form>
      )}

      {/* 筛选栏（平台 + 所属边缘节点 + 搜索）+ 实时生效设备列表 */}
      <div className="rounded-xl border border-slate-200 bg-white overflow-hidden">
        <div className="p-4 border-b border-slate-100 flex flex-wrap items-center justify-between gap-3">
          <div className="flex flex-wrap items-center gap-2">
            {(["all", "harmony", "android", "desktop_macos", "ios", "web"] as const).map((plat) => (
              <button
                key={plat}
                type="button"
                onClick={() => setPlatformFilter(plat)}
                className={`rounded-md px-2.5 py-1 text-xs font-medium transition ${
                  platformFilter === plat
                    ? "bg-blue-50 text-blue-700 border border-blue-200"
                    : "text-slate-600 hover:bg-slate-100 border border-transparent"
                }`}
              >
                {plat === "all" ? "全部平台" : PLATFORM_LABELS[plat]}
              </button>
            ))}

            {agents.length > 0 && (
              <select
                aria-label="按所属边缘节点筛选"
                value={agentFilter}
                onChange={(e) => {
                  setAgentFilter(e.target.value);
                  if (e.target.value === "all") onClearEdgeAgentFilter?.();
                }}
                className="rounded-md border border-slate-200 bg-slate-50 px-2.5 py-1 text-xs text-slate-700"
              >
                <option value="all">全部在线边缘节点（{agents.length}）</option>
                {agents.map((a) => (
                  <option key={a.id} value={a.id}>
                    节点：{a.hostname}
                  </option>
                ))}
              </select>
            )}
          </div>

          <div className="relative w-64">
            <Search className="w-3.5 h-3.5 text-slate-400 absolute left-3 top-1/2 -translate-y-1/2" />
            <input
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              placeholder="搜索用户、型号、设备或节点..."
              className="w-full rounded-lg border border-slate-200 bg-slate-50 pl-8 pr-3 py-1.5 text-xs focus:bg-white"
            />
          </div>
        </div>

        {loading ? (
          <div className="p-10 text-center text-xs text-slate-500">正在加载实时在线设备...</div>
        ) : filteredDevices.length === 0 ? (
          <div className="p-10 text-center space-y-2.5">
            <div className="text-sm font-medium text-slate-700">当前暂无实时在线的可用设备</div>
            <p className="text-xs text-slate-500 max-w-md mx-auto">
              断连与离线设备已自动过滤隐藏。请确保本地 AI Workbench 桌面端或机架边缘节点已在线连接，然后点击右上角「检测设备」立即扫描接入的物理真机或宿主机。
            </p>
            <div className="pt-1">
              <button
                type="button"
                onClick={() => void handleScanDevices()}
                disabled={scanning}
                className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-1.5 text-xs font-medium text-white hover:bg-blue-700"
              >
                <Radar className="w-3.5 h-3.5" />
                立即检测设备
              </button>
            </div>
          </div>
        ) : (
          <div className="divide-y divide-slate-100">
            {filteredDevices.map((dev) => {
              const pool = poolDevices[dev.id];
              const activeLease = pool?.active_lease ?? null;
              const canonicalName = dev.standard_name || dev.name;
              return (
                <div
                  key={dev.id}
                  className="p-4 flex flex-wrap items-center justify-between gap-4 hover:bg-slate-50/70"
                >
                  <div className="flex items-start gap-3 min-w-0 flex-1">
                    <DevicePlatformBadgeIcon platform={dev.platform} />
                    <div className="space-y-1.5 min-w-0">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-semibold text-sm text-slate-900">{canonicalName}</span>
                        <span
                          className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass("emerald")}`}
                        >
                          <Wifi className="w-3 h-3" />
                          实时在线可用
                        </span>
                        <span
                          className={`inline-flex items-center rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(
                            dev.platform === "harmony"
                              ? "rose"
                              : dev.platform === "android"
                                ? "emerald"
                                : dev.platform.startsWith("desktop_")
                                  ? "blue"
                                  : "neutral",
                          )}`}
                        >
                          {PLATFORM_LABELS[dev.platform] ?? dev.platform}
                        </span>
                        <span
                          className={`inline-flex items-center rounded-full border px-2 py-0.5 text-[11px] ${badgeClass("blue")}`}
                        >
                          {VISIBILITY_LABELS[dev.visibility_scope] ?? dev.visibility_scope}
                        </span>
                        {activeLease && (
                          <span
                            className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(
                              activeLease.state === "active"
                                ? activeLease.is_held_by_me
                                  ? "blue"
                                  : "amber"
                                : "rose",
                            )}`}
                          >
                            <KeyRound className="w-3 h-3" />
                            {activeLease.state === "active"
                              ? activeLease.is_held_by_me
                                ? "我已独占借用"
                                : `已被 ${activeLease.holder_display_name} 借用`
                              : "归还清理中"}
                          </span>
                        )}
                      </div>

                      {/* 清晰的边缘节点关联条与系统信息 */}
                      <div className="flex flex-wrap items-center gap-2 text-xs text-slate-600">
                        <button
                          type="button"
                          onClick={() => onJumpToEdgeNode?.(dev.edge_agent_id)}
                          className="inline-flex items-center gap-1 rounded-md border border-blue-200 bg-blue-50/70 px-2 py-0.5 text-[11px] font-medium text-blue-800 hover:bg-blue-100"
                          title="点击前往「边缘节点」查看该节点的完整拓扑"
                        >
                          <Server className="w-3 h-3 text-blue-600" />
                          所属边缘节点：{dev.agent_hostname}（
                          {AGENT_MODE_LABELS[dev.agent_mode ?? "desktop_gui"] ?? "边缘节点"}）
                          <ArrowUpRight className="w-3 h-3" />
                        </button>
                        {dev.os_version && (
                          <>
                            <span className="text-slate-400">·</span>
                            <span className="font-medium text-slate-700">
                              系统：{dev.os_version}
                            </span>
                          </>
                        )}
                        <span className="text-slate-400">·</span>
                        <span>硬件标识：{dev.masked_identity}</span>
                        <span className="text-slate-400">·</span>
                        <span>最近心跳：{formatDateTime(dev.last_seen_at)}</span>
                      </div>
                    </div>
                  </div>

                  <div className="flex flex-wrap items-center gap-1.5">
                    {pool && (
                      <>
                        <button
                          type="button"
                          onClick={() => setViewportTarget({ device: pool, mode: "view_only" })}
                          className="inline-flex items-center gap-1 rounded-md border border-slate-200 bg-white px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
                        >
                          <MonitorPlay className="w-3.5 h-3.5 text-blue-600" />
                          只读投屏
                        </button>
                        {pool.can_takeover && (
                          <>
                            <button
                              type="button"
                              onClick={() => setViewportTarget({ device: pool, mode: "control" })}
                              className="inline-flex items-center gap-1 rounded-md bg-blue-600 px-2.5 py-1.5 text-xs font-medium text-white hover:bg-blue-700"
                            >
                              <KeyRound className="w-3.5 h-3.5" />
                              {activeLease?.is_held_by_me ? "进入操控台" : "独占控制"}
                            </button>
                            <button
                              type="button"
                              onClick={() => setAgentTarget(pool)}
                              className="inline-flex items-center gap-1 rounded-md border border-indigo-200 bg-indigo-50 px-2.5 py-1.5 text-xs font-medium text-indigo-700 hover:bg-indigo-100"
                            >
                              <Bot className="w-3.5 h-3.5" />
                              Agent 驱动测试
                            </button>
                          </>
                        )}
                      </>
                    )}
                    <button
                      type="button"
                      disabled={busyId === dev.id}
                      onClick={() => openEditPanel(dev)}
                      className="inline-flex items-center gap-1 rounded-md border border-slate-200 bg-white px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
                    >
                      <SlidersHorizontal className="w-3.5 h-3.5" />
                      配置
                    </button>
                    <button
                      type="button"
                      disabled={busyId === dev.id}
                      onClick={() => void handleToggleSchedule(dev)}
                      className="rounded-md border border-slate-200 bg-white px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
                    >
                      {dev.allow_schedule ? "暂停调度" : "允许调度"}
                    </button>
                    <button
                      type="button"
                      disabled={busyId === dev.id}
                      onClick={() => void handleDisableDevice(dev)}
                      className="inline-flex items-center gap-1 rounded-md border border-slate-200 bg-white px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
                    >
                      <Power className="w-3.5 h-3.5" />
                      停用
                    </button>
                    {confirmDeregisterId === dev.id ? (
                      <div className="flex items-center gap-1">
                        <button
                          type="button"
                          disabled={busyId === dev.id}
                          onClick={() => void handleDeregister(dev)}
                          className="rounded-md bg-rose-600 px-2.5 py-1.5 text-xs font-medium text-white hover:bg-rose-700"
                        >
                          确认注销
                        </button>
                        <button
                          type="button"
                          onClick={() => setConfirmDeregisterId(null)}
                          className="rounded-md border border-slate-200 px-2 py-1.5 text-xs text-slate-600"
                        >
                          取消
                        </button>
                      </div>
                    ) : (
                      <button
                        type="button"
                        disabled={busyId === dev.id}
                        onClick={() => setConfirmDeregisterId(dev.id)}
                        className="inline-flex items-center gap-1 rounded-md border border-rose-200 bg-white px-2.5 py-1.5 text-xs text-rose-700 hover:bg-rose-50"
                      >
                        <Trash2 className="w-3.5 h-3.5" />
                        注销
                      </button>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>

      {viewportTarget && (
        <DeviceViewportDrawer
          api={api}
          projectId={projectId}
          device={viewportTarget.device}
          initialMode={viewportTarget.mode}
          onClose={() => {
            setViewportTarget(null);
            void loadAll();
          }}
          onLeaseChanged={() => {
            void loadAll();
          }}
        />
      )}
      {agentTarget && (
        <DeviceAgentDrawer
          api={api}
          projectId={projectId}
          device={agentTarget}
          onClose={() => {
            setAgentTarget(null);
            void loadAll();
          }}
        />
      )}
    </div>
  );
}
