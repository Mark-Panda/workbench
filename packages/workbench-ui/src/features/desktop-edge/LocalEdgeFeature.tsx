import { useCallback, useEffect, useState } from "react";
import {
  Laptop,
  RefreshCw,
  ShieldAlert,
  Stethoscope,
  Moon,
  FolderLock,
  Link2,
  Trash2,
} from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import { badgeClass, formatDateTime } from "../../lib/labels";
import type { EdgeAgentSummary } from "../../lib/types";
import type {
  AuthorizedCodeWorkspace,
  DependencyHealthItem,
  LocalDeviceSummary,
  TunnelRuntimeMetrics,
} from "../../platform/PlatformAdapter";
import { usePlatformAdapter } from "../../platform/PlatformContext";
import { CodingCliInventory } from "./CodingCliInventory";

interface LocalEdgeFeatureProps {
  api: WorkbenchApiClient;
  tenantId: string;
  projectId: string | null;
}

export function LocalEdgeFeature({ api, tenantId, projectId }: LocalEdgeFeatureProps) {
  const adapter = usePlatformAdapter();
  const edge = adapter.localEdge;

  const [metrics, setMetrics] = useState<TunnelRuntimeMetrics | null>(null);
  const [devices, setDevices] = useState<LocalDeviceSummary[]>([]);
  const [doctor, setDoctor] = useState<DependencyHealthItem[]>([]);
  const [workspaces, setWorkspaces] = useState<AuthorizedCodeWorkspace[]>([]);
  const [cloudAgents, setCloudAgents] = useState<EdgeAgentSummary[]>([]);
  const [isolationMode, setIsolationMode] = useState<"git_worktree" | "snapshot" | "read_only">(
    "git_worktree",
  );
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const loadAll = useCallback(
    async (signal?: AbortSignal) => {
      if (!edge) {
        return;
      }
      setLoading(true);
      setErrorMsg(null);
      try {
        const [st, devs, ws, agents] = await Promise.all([
          edge.getRuntimeStatus(),
          edge.listLocalDevices(),
          edge.listAuthorizedWorkspaces(),
          api.listEdgeAgents(tenantId, signal),
        ]);
        if (!signal?.aborted) {
          setMetrics(st);
          setDevices(devs);
          setWorkspaces(ws);
          setCloudAgents(agents);
        }
      } catch (err) {
        if (!signal?.aborted) {
          setErrorMsg(err instanceof Error ? err.message : "读取本机边缘状态失败");
        }
      } finally {
        if (!signal?.aborted) {
          setLoading(false);
        }
      }
    },
    [api, edge, tenantId],
  );

  useEffect(() => {
    const controller = new AbortController();
    void loadAll(controller.signal);
    return () => controller.abort();
  }, [loadAll]);

  if (!edge) {
    return (
      <div className="rounded-xl border border-slate-200 bg-white p-8 text-center text-sm text-slate-500">
        当前为 Web 浏览器运行环境，本机边缘控制仅在 AI Workbench 桌面端可用。
      </div>
    );
  }

  async function handleRunDoctor() {
    if (!edge) return;
    setBusy(true);
    setErrorMsg(null);
    try {
      const items = await edge.runEnvironmentDoctor();
      setDoctor(items);
      setNotice("已完成本机工具链与运行环境检测。");
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "环境检测失败");
    } finally {
      setBusy(false);
    }
  }

  async function handleToggleSleep() {
    if (!edge || !metrics) return;
    setBusy(true);
    setErrorMsg(null);
    try {
      const active = await edge.setPreventHostSleep(!metrics.prevent_sleep);
      setMetrics({ ...metrics, prevent_sleep: active });
      setNotice(active ? "已开启防休眠锁（长时巡航期间保持唤醒）。" : "已释放系统防休眠锁。");
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "切换防休眠锁失败");
    } finally {
      setBusy(false);
    }
  }

  async function handlePairDesktop() {
    if (!edge || !metrics) return;
    setBusy(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      const issued = await api.issueEdgeToken(tenantId, {
        hostname: metrics.hostname,
        os_type: metrics.os_type,
        agent_mode: "desktop_gui",
        visibility_scope: "owner_only",
        project_id: projectId,
      });
      if (adapter.auth.setEdgeAgentToken) {
        await adapter.auth.setEdgeAgentToken(issued.token);
      }
      setNotice(`已签发个人桌面边缘节点（${issued.agent_id}），令牌已安全存入系统钥匙串，不落明文文件。`);
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "配对桌面边缘节点失败");
    } finally {
      setBusy(false);
    }
  }

  async function handleRevokeAgent(agentId: string) {
    setBusy(true);
    setErrorMsg(null);
    try {
      await api.revokeEdgeAgent(tenantId, agentId);
      if (adapter.auth.setEdgeAgentToken) {
        await adapter.auth.setEdgeAgentToken(null);
      }
      setNotice(`已逻辑吊销节点 ${agentId} 并清理本机钥匙串令牌（历史记录继续保留）。`);
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "吊销边缘节点失败");
    } finally {
      setBusy(false);
    }
  }

  async function handleToggleDeviceSchedule(dev: LocalDeviceSummary) {
    if (!edge) return;
    setBusy(true);
    setErrorMsg(null);
    try {
      await edge.updateDevicePolicy({
        edgeRef: dev.edge_ref,
        allowSchedule: !dev.allow_schedule,
        visibilityScope: "owner_only",
        privacyPolicy: dev.privacy_policy,
      });
      setNotice(`已更新本地设备 ${dev.display_name} 的调度策略（收紧即时生效）。`);
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "更新设备策略失败");
    } finally {
      setBusy(false);
    }
  }

  async function handleOwnerRevoke(dev: LocalDeviceSummary) {
    if (!edge) return;
    setBusy(true);
    setErrorMsg(null);
    try {
      const res = await edge.ownerForceRevoke(dev.edge_ref, "机主手动收回本地控制权");
      setNotice(
        `已强制切断 ${dev.display_name} 远端调度并完成本地洗消（hygiene=${res.hygiene_applied ? "完成" : "待处理"}）。`,
      );
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "紧急收回设备失败");
    } finally {
      setBusy(false);
    }
  }

  async function handlePickWorkspace() {
    if (!edge) return;
    setBusy(true);
    setErrorMsg(null);
    try {
      const added = await edge.pickAndAuthorizeCodeDirectory(isolationMode);
      if (added) {
        setNotice(`已通过系统目录选择器登记本机工作区（${added.isolation_mode}）。`);
        await loadAll();
      }
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "授权本机代码目录失败");
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-xl font-semibold text-slate-900">本机边缘控制台</h2>
          <p className="text-sm text-slate-500 mt-0.5">
            桌面端零本地模型、零云端模型密钥；仅执行本机硬件发现、隐私保护、代码目录隔离与钥匙串安全配对。
          </p>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            disabled={busy}
            onClick={() => void handlePairDesktop()}
            className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-2 text-sm font-medium text-white hover:bg-blue-700 disabled:opacity-50"
          >
            <Link2 className="w-4 h-4" />
            配对本机节点
          </button>
          <button
            type="button"
            disabled={busy}
            onClick={() => void handleRunDoctor()}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-2 text-sm text-slate-700 hover:bg-slate-50"
          >
            <Stethoscope className="w-4 h-4" />
            环境医生
          </button>
          <button
            type="button"
            onClick={() => void loadAll()}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-2 text-sm text-slate-700 hover:bg-slate-50"
          >
            <RefreshCw className="w-4 h-4" />
            刷新
          </button>
        </div>
      </div>

      {notice && (
        <div className="rounded-lg border border-emerald-200 bg-emerald-50 px-4 py-3 text-sm text-emerald-800">
          {notice}
        </div>
      )}
      {errorMsg && (
        <div
          role="alert"
          className="rounded-lg border border-rose-200 bg-rose-50 px-4 py-3 text-sm text-rose-700"
        >
          {errorMsg}
        </div>
      )}

      {metrics && (
        <CodingCliInventory
          key={`${tenantId}:${adapter.apiBaseUrl}`}
          edge={edge}
          tenantId={tenantId}
          paired={metrics.edge_agent_paired}
          nodes={cloudAgents}
          reload={loadAll}
        />
      )}

      {loading && !metrics ? (
        <div className="rounded-xl border border-slate-200 bg-white p-8 text-center text-sm text-slate-500">
          正在读取本机边缘状态...
        </div>
      ) : (
        <>
          {metrics && (
            <div className="grid grid-cols-1 md:grid-cols-4 gap-4">
              <div className="rounded-xl border border-slate-200 bg-white p-4 space-y-1">
                <div className="text-xs text-slate-500">本机节点状态</div>
                <div className="text-sm font-semibold text-slate-900 flex items-center gap-2">
                  <Laptop className="w-4 h-4 text-blue-600" />
                  {metrics.state === "connected"
                    ? "已连接隧道网关（实时在线）"
                    : metrics.state === "reconnecting"
                      ? "隧道重连中..."
                      : metrics.edge_agent_paired
                        ? "已配对待命"
                        : "仅本机未配对"}
                </div>
                <div className="text-xs text-slate-500">
                  {metrics.hostname} ({metrics.os_type})
                </div>
              </div>
              <div className="rounded-xl border border-slate-200 bg-white p-4 space-y-1">
                <div className="text-xs text-slate-500">本地待补传证据</div>
                <div className="text-lg font-semibold text-slate-900">{metrics.pending_spool} 项</div>
                <div className="text-xs text-slate-500">断网自动缓存，恢复后续签上传</div>
              </div>
              <div className="rounded-xl border border-slate-200 bg-white p-4 space-y-1">
                <div className="text-xs text-slate-500">系统钥匙串保护</div>
                <div className="text-sm font-semibold text-emerald-700">
                  {metrics.edge_agent_paired ? "令牌已受系统钥匙串保护" : "未写入节点令牌"}
                </div>
                <div className="text-xs text-slate-500">零明文落盘，不进入模型上下文</div>
              </div>
              <div className="rounded-xl border border-slate-200 bg-white p-4 flex flex-col justify-between">
                <div className="text-xs text-slate-500">防系统休眠锁</div>
                <div className="flex items-center justify-between pt-2">
                  <span className="text-sm font-medium text-slate-800 inline-flex items-center gap-1.5">
                    <Moon className="w-4 h-4 text-slate-500" />
                    {metrics.prevent_sleep ? "已开启" : "未开启"}
                  </span>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => void handleToggleSleep()}
                    className="rounded-md border border-slate-200 bg-slate-50 px-2.5 py-1 text-xs font-medium text-slate-700 hover:bg-slate-100"
                  >
                    {metrics.prevent_sleep ? "关闭" : "开启"}
                  </button>
                </div>
              </div>
            </div>
          )}

          {/* 本机发现设备清单 */}
          <section className="rounded-xl border border-slate-200 bg-white overflow-hidden">
            <div className="px-5 py-3.5 border-b border-slate-100 flex items-center justify-between">
              <h3 className="text-sm font-semibold text-slate-900">
                本机已发现设备与执行槽位（{devices.length}）
              </h3>
              <span className="text-xs text-slate-500">仅展示脱敏标识，未授权设备不可调度</span>
            </div>
            <div className="divide-y divide-slate-100">
              {devices.map((dev) => {
                const tone =
                  dev.readiness === "ready"
                    ? "emerald"
                    : dev.readiness === "needs_authorization"
                      ? "amber"
                      : "rose";
                const readinessLabel =
                  dev.readiness === "ready"
                    ? "已就绪"
                    : dev.readiness === "needs_authorization"
                      ? "等待授权"
                      : "暂不可用";
                return (
                  <div
                    key={dev.edge_ref}
                    className="px-5 py-4 flex flex-wrap items-center justify-between gap-4"
                  >
                    <div className="space-y-1">
                      <div className="flex items-center gap-2 flex-wrap">
                        <span className="text-sm font-medium text-slate-900">{dev.display_name}</span>
                        <span className="font-mono text-xs text-slate-500">{dev.masked_identity}</span>
                        <span
                          className={`inline-flex rounded-full border px-2 py-0.5 text-xs font-medium ${badgeClass(tone)}`}
                        >
                          {readinessLabel}
                        </span>
                        <span className="inline-flex rounded-full border border-slate-200 bg-slate-50 px-2 py-0.5 text-xs text-slate-600">
                          {dev.allow_schedule ? "允许调度" : "已停止调度"}
                        </span>
                      </div>
                      <p className="text-xs text-slate-500">
                        {dev.readiness_reason} · 会话 {dev.attach_session_id}
                      </p>
                    </div>
                    <div className="flex items-center gap-2">
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => void handleToggleDeviceSchedule(dev)}
                        className="rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
                      >
                        {dev.allow_schedule ? "本地停用调度" : "允许本地调度"}
                      </button>
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => void handleOwnerRevoke(dev)}
                        className="inline-flex items-center gap-1 rounded-lg border border-rose-200 bg-rose-50 px-3 py-1.5 text-xs font-medium text-rose-700 hover:bg-rose-100"
                      >
                        <ShieldAlert className="w-3.5 h-3.5" />
                        机主紧急收回
                      </button>
                    </div>
                  </div>
                );
              })}
            </div>
          </section>

          {/* 本机代码工作区隔离授权 */}
          <section className="rounded-xl border border-slate-200 bg-white p-5 space-y-4">
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div>
                <h3 className="text-sm font-semibold text-slate-900 flex items-center gap-1.5">
                  <FolderLock className="w-4 h-4 text-slate-500" />
                  本机代码目录安全授权
                </h3>
                <p className="text-xs text-slate-500 mt-0.5">
                  仅允许通过系统原生目录选择器登记，自动规范路径、校验 Git 仓库与 `.aiignore` 规则。
                </p>
              </div>
              <div className="flex items-center gap-2">
                <select
                  aria-label="隔离模式"
                  value={isolationMode}
                  onChange={(e) =>
                    setIsolationMode(e.target.value as "git_worktree" | "snapshot" | "read_only")
                  }
                  className="rounded-lg border border-slate-200 bg-slate-50 px-2.5 py-1.5 text-xs text-slate-700"
                >
                  <option value="git_worktree">Git Worktree 影子分支</option>
                  <option value="snapshot">快照隔离</option>
                  <option value="read_only">严格只读</option>
                </select>
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => void handlePickWorkspace()}
                  className="rounded-lg bg-slate-900 px-3 py-1.5 text-xs font-medium text-white hover:bg-slate-800 disabled:opacity-50"
                >
                  选择并授权目录
                </button>
              </div>
            </div>
            {workspaces.length === 0 ? (
              <p className="text-xs text-slate-500">尚未登记本机代码目录。</p>
            ) : (
              <div className="divide-y divide-slate-100 border border-slate-200 rounded-lg">
                {workspaces.map((ws) => (
                  <div
                    key={ws.workspace_path}
                    className="px-4 py-2.5 flex items-center justify-between text-xs"
                  >
                    <span className="font-mono text-slate-800 truncate">{ws.workspace_path}</span>
                    <span className="text-slate-500 shrink-0 ml-3">
                      {ws.isolation_mode}
                      {ws.git_branch ? ` · 分支 ${ws.git_branch}` : ""} · .aiignore {ws.aiignore_count} 条
                    </span>
                  </div>
                ))}
              </div>
            )}
          </section>

          {/* 环境医生结果 */}
          {doctor.length > 0 && (
            <section className="rounded-xl border border-slate-200 bg-white overflow-hidden">
              <div className="px-5 py-3 border-b border-slate-100 text-sm font-semibold text-slate-900">
                本机环境医生诊断结果
              </div>
              <div className="divide-y divide-slate-100">
                {doctor.map((item) => (
                  <div
                    key={item.id}
                    className="px-5 py-3 flex items-center justify-between gap-4 text-xs"
                  >
                    <div>
                      <span className="font-medium text-slate-900">{item.name}</span>
                      <p className="text-slate-500 mt-0.5">{item.detail}</p>
                    </div>
                    <span
                      className={`inline-flex rounded-full border px-2 py-0.5 font-medium ${badgeClass(
                        item.status === "ok"
                          ? "emerald"
                          : item.status === "needs_authorization"
                            ? "amber"
                            : item.status === "optional_missing"
                              ? "neutral"
                              : "rose",
                      )}`}
                    >
                      {item.status === "ok"
                        ? "正常"
                        : item.status === "needs_authorization"
                          ? "待系统授权"
                          : item.status === "optional_missing"
                            ? "可选未装"
                            : "缺失"}
                    </span>
                  </div>
                ))}
              </div>
            </section>
          )}

          {/* 云端已登记节点清单 */}
          <section className="rounded-xl border border-slate-200 bg-white overflow-hidden">
            <div className="px-5 py-3 border-b border-slate-100 text-sm font-semibold text-slate-900">
              云端已登记边缘节点（{cloudAgents.length}）
            </div>
            {cloudAgents.length === 0 ? (
              <div className="p-5 text-xs text-slate-500">
                暂无已配对节点，点击上方「配对本机节点」签发仅本人可见的桌面节点令牌。
              </div>
            ) : (
              <div className="divide-y divide-slate-100">
                {cloudAgents.map((agent) => (
                  <div
                    key={agent.id}
                    className="px-5 py-3 flex items-center justify-between gap-4 text-xs"
                  >
                    <div>
                      <div className="font-medium text-slate-900">
                        {agent.hostname} ({agent.os_type}) ·{" "}
                        <span className="font-mono text-slate-500">{agent.id}</span>
                      </div>
                      <div className="text-slate-500 mt-0.5">
                        状态：{agent.status} · 范围：{agent.visibility_scope} · 登记于{" "}
                        {formatDateTime(agent.created_at)}
                      </div>
                    </div>
                    {agent.status !== "revoked" && (
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => void handleRevokeAgent(agent.id)}
                        className="inline-flex items-center gap-1 rounded-md border border-rose-200 bg-white px-2.5 py-1 text-rose-700 hover:bg-rose-50"
                      >
                        <Trash2 className="w-3.5 h-3.5" />
                        吊销令牌
                      </button>
                    )}
                  </div>
                ))}
              </div>
            )}
          </section>
        </>
      )}
    </div>
  );
}
