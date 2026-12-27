import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  Server,
  Plus,
  RefreshCw,
  Copy,
  Check,
  ShieldOff,
  KeyRound,
  Smartphone,
  Radar,
  ArrowRight,
  Wifi,
} from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import { badgeClass, codingCliNames, formatDateTime } from "../../lib/labels";
import type {
  DeviceDiscoveryItem,
  EdgeAgentSummary,
  IssueEdgeTokenResult,
  RegisteredDevice,
} from "../../lib/types";

interface EdgeNodesFeatureProps {
  api: WorkbenchApiClient;
  tenantId: string;
  projectId: string | null;
  highlightedAgentId?: string | null;
  onInspectAgentDevices?: (agentId: string) => void;
}

const MODE_LABELS: Record<string, string> = {
  desktop_gui: "桌面端节点",
  rack_daemon: "机架常驻节点",
};

const SCOPE_LABELS: Record<string, string> = {
  owner_only: "仅本人私用",
  project: "项目共享",
  tenant: "租户共享",
};

const PLATFORM_LABELS: Record<string, string> = {
  android: "Android 真机",
  ios: "iOS 真机",
  harmony: "HarmonyOS 真机",
  desktop_macos: "macOS 宿主机",
  desktop_windows: "Windows 宿主机",
  desktop_linux: "Linux 宿主机",
  web: "Web 浏览器",
};

export function EdgeNodesFeature({
  api,
  tenantId,
  projectId,
  highlightedAgentId,
  onInspectAgentDevices,
}: EdgeNodesFeatureProps) {
  const [agents, setAgents] = useState<EdgeAgentSummary[]>([]);
  const [devices, setDevices] = useState<RegisteredDevice[]>([]);
  const [discoveries, setDiscoveries] = useState<DeviceDiscoveryItem[]>([]);
  const [showOfflineNodes, setShowOfflineNodes] = useState(false);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [scanningAgentId, setScanningAgentId] = useState<string | null>(null);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);

  const [showIssueForm, setShowIssueForm] = useState(false);
  const [hostname, setHostname] = useState("");
  const [osType, setOsType] = useState("macos");
  const [agentMode, setAgentMode] = useState<"desktop_gui" | "rack_daemon">("desktop_gui");
  const [visibilityScope, setVisibilityScope] = useState<"owner_only" | "project" | "tenant">(
    "owner_only",
  );

  const [issuedToken, setIssuedToken] = useState<IssueEdgeTokenResult | null>(null);
  const [copiedField, setCopiedField] = useState<string | null>(null);

  const loadAll = useCallback(
    async (signal?: AbortSignal) => {
      setLoading(true);
      try {
        const [agentItems, devResp, discItems] = await Promise.all([
          api.listEdgeAgents(tenantId, signal),
          projectId
            ? api.listRegisteredDevices(projectId, signal).catch(() => ({
                items: [] as RegisteredDevice[],
                summary: { total: 0, ready_schedulable: 0, offline: 0, disabled: 0 },
              }))
            : Promise.resolve({
                items: [] as RegisteredDevice[],
                summary: { total: 0, ready_schedulable: 0, offline: 0, disabled: 0 },
              }),
          api.listDeviceDiscoveries(tenantId, signal).catch(() => [] as DeviceDiscoveryItem[]),
        ]);
        if (!signal?.aborted) {
          setAgents(agentItems);
          setDevices(devResp.items.filter((d) => d.effective_online));
          setDiscoveries(discItems.filter((d) => d.present));
        }
      } catch (err) {
        if (!signal?.aborted) {
          setFeedback({
            kind: "err",
            text: err instanceof ApiClientError ? err.message : "加载边缘节点与挂载设备失败",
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
    setIssuedToken(null);
    void loadAll(controller.signal);
    return () => controller.abort();
  }, [loadAll]);

  async function handleIssue(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setFeedback(null);
    try {
      const res = await api.issueEdgeToken(tenantId, {
        hostname: hostname.trim(),
        os_type: osType,
        agent_mode: agentMode,
        visibility_scope: visibilityScope,
        project_id: visibilityScope === "project" ? projectId : null,
      });
      setIssuedToken(res);
      setHostname("");
      setShowIssueForm(false);
      setFeedback({
        kind: "ok",
        text: "配对令牌已签发。请立即复制并保存至本机系统钥匙串或边缘节点安全配置文件。",
      });
      await loadAll();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "签发边缘节点配对令牌失败",
      });
    } finally {
      setBusy(false);
    }
  }

  async function handleRevoke(agent: EdgeAgentSummary) {
    setBusy(true);
    setFeedback(null);
    try {
      await api.revokeEdgeAgent(tenantId, agent.id);
      setFeedback({
        kind: "ok",
        text: `已吊销边缘节点「${agent.hostname}」的配对凭据，其下挂载设备已同步下线。`,
      });
      await loadAll();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "吊销节点失败",
      });
    } finally {
      setBusy(false);
    }
  }

  async function handleScanAgent(agent: EdgeAgentSummary) {
    if (!projectId) {
      setFeedback({ kind: "err", text: "请先选择项目空间后再执行设备检测。" });
      return;
    }
    setScanningAgentId(agent.id);
    setFeedback(null);
    try {
      const res = await api.scanActiveDevices(tenantId, projectId, agent.id);
      setFeedback({ kind: "ok", text: `节点「${agent.hostname}」检测完成：${res.message}` });
      await loadAll();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "触发节点扫描失败",
      });
    } finally {
      setScanningAgentId(null);
    }
  }

  async function copyText(label: string, value: string) {
    try {
      await navigator.clipboard.writeText(value);
      setCopiedField(label);
      setTimeout(() => setCopiedField(null), 2000);
    } catch {
      setFeedback({ kind: "err", text: "浏览器剪贴板写入受限，请手动选择文本复制。" });
    }
  }

  const onlineAgents = agents.filter((a) => a.status === "online" || a.status === "paired");
  const visibleAgents = showOfflineNodes ? agents : onlineAgents;
  const hiddenCount = agents.length - onlineAgents.length;

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div>
          <h2 className="text-xl font-semibold text-slate-900 flex items-center gap-2">
            <Server className="w-5 h-5 text-blue-600" />
            边缘节点与设备拓扑管理
          </h2>
          <p className="text-sm text-slate-500 mt-1">
            每个边缘节点（本机桌面端或真机机柜）负责承载其 USB/本地接入的物理设备与宿主机；下方直接呈现「边缘节点 1 → N 挂载设备」实时关联，可一键触发硬件检测或跳转操控。
          </p>
        </div>
        <div className="flex items-center gap-2">
          {hiddenCount > 0 && (
            <button
              type="button"
              onClick={() => setShowOfflineNodes((v) => !v)}
              className="rounded-lg border border-slate-200 bg-white px-3 py-2 text-xs text-slate-600 hover:bg-slate-50"
            >
              {showOfflineNodes ? "隐藏已离线/吊销节点" : `查看已离线/吊销 (${hiddenCount})`}
            </button>
          )}
          <button
            type="button"
            onClick={() => void loadAll()}
            disabled={loading}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-2 text-xs font-medium text-slate-700 hover:bg-slate-50"
          >
            <RefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
            刷新
          </button>
          <button
            type="button"
            onClick={() => setShowIssueForm((v) => !v)}
            className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-2 text-xs font-medium text-white hover:bg-blue-700"
          >
            <Plus className="w-3.5 h-3.5" />
            签发配对令牌
          </button>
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

      {issuedToken && (
        <div className="rounded-xl border border-amber-300 bg-amber-50 p-5 space-y-3">
          <div className="flex items-center justify-between">
            <h3 className="text-sm font-semibold text-amber-900 flex items-center gap-1.5">
              <KeyRound className="w-4 h-4" />
              一次性节点配对凭据（关闭后不可再次查看）
            </h3>
            <button
              type="button"
              onClick={() => setIssuedToken(null)}
              className="text-xs text-amber-800 hover:underline"
            >
              我已保存，关闭卡片
            </button>
          </div>
          <div className="space-y-2 text-xs">
            <div className="flex items-center gap-2">
              <span className="w-20 shrink-0 text-amber-900 font-medium">节点 ID</span>
              <code className="flex-1 rounded bg-white border border-amber-200 px-2.5 py-1.5 font-mono text-slate-800 break-all">
                {issuedToken.agent_id}
              </code>
            </div>
            <div className="flex items-center gap-2">
              <span className="w-20 shrink-0 text-amber-900 font-medium">配对令牌</span>
              <code className="flex-1 rounded bg-white border border-amber-200 px-2.5 py-1.5 font-mono text-slate-800 break-all">
                {issuedToken.token}
              </code>
              <button
                type="button"
                onClick={() => void copyText("token", issuedToken.token)}
                className="inline-flex items-center gap-1 rounded-md border border-amber-300 bg-white px-2.5 py-1.5 text-amber-900 hover:bg-amber-100"
              >
                {copiedField === "token" ? (
                  <Check className="w-3.5 h-3.5" />
                ) : (
                  <Copy className="w-3.5 h-3.5" />
                )}
                复制
              </button>
            </div>
          </div>
        </div>
      )}

      {showIssueForm && (
        <form
          onSubmit={handleIssue}
          className="rounded-xl border border-blue-200 bg-white p-5 space-y-4 shadow-xs"
        >
          <div className="flex items-center justify-between">
            <h3 className="text-sm font-semibold text-slate-900">签发新边缘节点配对令牌</h3>
            <button
              type="button"
              onClick={() => setShowIssueForm(false)}
              className="text-xs text-slate-500 hover:text-slate-800"
            >
              取消
            </button>
          </div>
          <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-4 gap-4 text-xs">
            <label className="space-y-1">
              <span className="font-medium text-slate-700">节点主机名</span>
              <input
                required
                id="edge-node-hostname"
                value={hostname}
                onChange={(e) => setHostname(e.target.value)}
                placeholder="例如：macbook-qa-01"
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm"
              />
            </label>
            <label className="space-y-1">
              <span className="font-medium text-slate-700">操作系统</span>
              <select
                value={osType}
                onChange={(e) => setOsType(e.target.value)}
                className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
              >
                <option value="macos">macOS</option>
                <option value="linux">Linux</option>
                <option value="windows">Windows</option>
              </select>
            </label>
            <label className="space-y-1">
              <span className="font-medium text-slate-700">部署形态</span>
              <select
                value={agentMode}
                onChange={(e) => setAgentMode(e.target.value as "desktop_gui" | "rack_daemon")}
                className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
              >
                <option value="desktop_gui">桌面端节点（个人工作站）</option>
                <option value="rack_daemon">机架常驻节点（真机柜）</option>
              </select>
            </label>
            <label className="space-y-1">
              <span className="font-medium text-slate-700">默认归属范围</span>
              <select
                value={visibilityScope}
                onChange={(e) =>
                  setVisibilityScope(e.target.value as "owner_only" | "project" | "tenant")
                }
                className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
              >
                <option value="owner_only">仅本人私用（默认）</option>
                {projectId && <option value="project">绑定当前项目</option>}
                <option value="tenant">租户共享节点</option>
              </select>
            </label>
          </div>
          <div className="flex justify-end gap-2">
            <button
              type="button"
              onClick={() => setShowIssueForm(false)}
              className="rounded-lg border border-slate-200 px-3 py-1.5 text-xs text-slate-700"
            >
              取消
            </button>
            <button
              type="submit"
              disabled={busy}
              className="rounded-lg bg-blue-600 px-4 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
            >
              {busy ? "签发中..." : "立即签发"}
            </button>
          </div>
        </form>
      )}

      {loading ? (
        <div className="rounded-xl border border-slate-200 bg-white p-10 text-center text-xs text-slate-500">
          正在加载在线边缘节点与挂载设备拓扑...
        </div>
      ) : visibleAgents.length === 0 ? (
        <div className="rounded-xl border border-slate-200 bg-white p-10 text-center space-y-2">
          <div className="text-sm font-medium text-slate-700">当前无在线边缘节点</div>
          <p className="text-xs text-slate-500">
            启动本地桌面端或签发配对令牌接入机架节点后，该节点与其物理真机/宿主机将自动实时显示在此处。
          </p>
        </div>
      ) : (
        <div className="space-y-4">
          {visibleAgents.map((agent) => {
            const mountedDevices = devices.filter((d) => d.edge_agent_id === agent.id);
            const pendingDiscs = discoveries.filter((d) => d.edge_agent_id === agent.id);
            const isHighlighted = highlightedAgentId === agent.id;
            const statusBadge =
              agent.status === "online"
                ? { label: "在线运行中", tone: "emerald" as const }
                : agent.status === "paired"
                  ? { label: "已配对待连接", tone: "amber" as const }
                  : agent.status === "revoked"
                    ? { label: "已吊销", tone: "rose" as const }
                    : { label: "已离线", tone: "neutral" as const };
            return (
              <div
                key={agent.id}
                className={`rounded-xl border bg-white overflow-hidden transition ${
                  isHighlighted
                    ? "border-blue-500 ring-2 ring-blue-100"
                    : "border-slate-200"
                }`}
              >
                <div className="p-4 flex flex-wrap items-center justify-between gap-4 border-b border-slate-100 bg-slate-50/50">
                  <div className="space-y-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <Server className="w-4 h-4 text-blue-600" />
                      <span className="font-semibold text-sm text-slate-900">{agent.hostname}</span>
                      <span
                        className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(statusBadge.tone)}`}
                      >
                        {agent.status === "online" && <Wifi className="w-3 h-3" />}
                        {statusBadge.label}
                      </span>
                      <span
                        className={`inline-flex items-center rounded-full border px-2 py-0.5 text-[11px] ${badgeClass("neutral")}`}
                      >
                        {MODE_LABELS[agent.agent_mode] ?? agent.agent_mode}
                      </span>
                      <span
                        className={`inline-flex items-center rounded-full border px-2 py-0.5 text-[11px] ${badgeClass("blue")}`}
                      >
                        {SCOPE_LABELS[agent.visibility_scope] ?? agent.visibility_scope}
                      </span>
                      <span className="rounded-full bg-emerald-100 text-emerald-800 px-2 py-0.5 text-[11px] font-medium">
                        已挂载 {mountedDevices.length} 台实时设备
                      </span>
                    </div>
                    <div className="text-xs text-slate-500">
                      节点 ID：<code className="font-mono">{agent.id}</code> · 系统：{agent.os_type} ·
                      版本：{agent.app_version} · 最近心跳：{formatDateTime(agent.last_seen_at)}
                    </div>
                    {!!agent.coding_cli_inventory?.length && (
                      <p className="text-xs text-slate-600">
                        已登记的 Agent CLI：{agent.coding_cli_inventory.map((cli) => codingCliNames[cli.kind]).join("、")}（未验证 ACP 连接）
                      </p>
                    )}
                  </div>

                  <div className="flex flex-wrap items-center gap-2">
                    {agent.status === "online" && (
                      <button
                        type="button"
                        disabled={scanningAgentId === agent.id}
                        onClick={() => void handleScanAgent(agent)}
                        className="inline-flex items-center gap-1 rounded-md border border-blue-200 bg-blue-50 px-3 py-1.5 text-xs font-medium text-blue-700 hover:bg-blue-100 disabled:opacity-50"
                      >
                        <Radar
                          className={`w-3.5 h-3.5 ${scanningAgentId === agent.id ? "animate-spin" : ""}`}
                        />
                        {scanningAgentId === agent.id ? "检测中..." : "检测该节点设备"}
                      </button>
                    )}
                    {onInspectAgentDevices && mountedDevices.length > 0 && (
                      <button
                        type="button"
                        onClick={() => onInspectAgentDevices(agent.id)}
                        className="inline-flex items-center gap-1 rounded-md border border-slate-200 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50"
                      >
                        前往设备管理操控
                        <ArrowRight className="w-3.5 h-3.5" />
                      </button>
                    )}
                    {agent.status !== "revoked" && (
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => void handleRevoke(agent)}
                        className="inline-flex items-center gap-1 rounded-md border border-rose-200 bg-white px-3 py-1.5 text-xs text-rose-700 hover:bg-rose-50 disabled:opacity-50"
                      >
                        <ShieldOff className="w-3.5 h-3.5" />
                        吊销令牌
                      </button>
                    )}
                  </div>
                </div>

                {/* 内嵌：该边缘节点实时承载的设备拓扑列表 */}
                <div className="p-4 space-y-2">
                  <div className="text-xs font-medium text-slate-600 flex items-center gap-1.5">
                    <Smartphone className="w-3.5 h-3.5 text-slate-400" />
                    当前挂载的实时生效设备（{mountedDevices.length} 台
                    {pendingDiscs.length > 0 ? `，另有 ${pendingDiscs.length} 台新检出待纳管` : ""}）
                  </div>
                  {mountedDevices.length === 0 && pendingDiscs.length === 0 ? (
                    <div className="rounded-lg border border-dashed border-slate-200 px-3 py-2.5 text-xs text-slate-400">
                      该节点当前暂无实时在线挂载设备（如刚插上真机，请点击上方「检测该节点设备」）。
                    </div>
                  ) : (
                    <div className="grid grid-cols-1 md:grid-cols-2 gap-2.5">
                      {mountedDevices.map((dev) => (
                        <div
                          key={dev.id}
                          className="rounded-lg border border-emerald-200/80 bg-emerald-50/30 px-3 py-2.5 flex items-center justify-between gap-2 text-xs"
                        >
                          <div className="min-w-0 space-y-0.5">
                            <div className="font-semibold text-slate-900 truncate">
                              {dev.standard_name || dev.name}
                            </div>
                            <div className="text-[11px] text-slate-500">
                              {PLATFORM_LABELS[dev.platform] ?? dev.platform} · 标识{" "}
                              {dev.masked_identity}
                            </div>
                          </div>
                          {onInspectAgentDevices && (
                            <button
                              type="button"
                              onClick={() => onInspectAgentDevices(agent.id)}
                              className="shrink-0 rounded border border-emerald-300 bg-white px-2 py-1 text-[11px] font-medium text-emerald-800 hover:bg-emerald-50"
                            >
                              操控
                            </button>
                          )}
                        </div>
                      ))}
                      {pendingDiscs.map((disc) => (
                        <div
                          key={disc.discovery_id}
                          className="rounded-lg border border-amber-200 bg-amber-50/40 px-3 py-2.5 flex items-center justify-between gap-2 text-xs"
                        >
                          <div className="min-w-0 space-y-0.5">
                            <div className="font-medium text-amber-950 truncate">
                              [待纳管] {disc.suggested_name || disc.display_name}
                            </div>
                            <div className="text-[11px] text-amber-700">
                              {PLATFORM_LABELS[disc.platform] ?? disc.platform} · 请到「设备管理」确认纳管
                            </div>
                          </div>
                          {onInspectAgentDevices && (
                            <button
                              type="button"
                              onClick={() => onInspectAgentDevices(agent.id)}
                              className="shrink-0 rounded border border-amber-300 bg-white px-2 py-1 text-[11px] font-medium text-amber-800 hover:bg-amber-50"
                            >
                              去纳管
                            </button>
                          )}
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
