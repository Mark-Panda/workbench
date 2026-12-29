import { useState, type FormEvent } from "react";
import {
  Plug,
  Plus,
  RefreshCw,
  Pencil,
  Trash2,
  Activity,
  CheckCircle2,
  AlertTriangle,
  FileJson,
} from "lucide-react";
import { ConfirmDialog } from "../../components/ConfirmDialog";
import { useToast } from "../../components/ToastContext";
import { badgeClass, formatDateTime, formatError } from "../../lib/labels";
import type { McpProbeResult, McpServerItem, UpsertMcpServerPayload } from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";

interface McpServersFeatureProps {
  servers: McpServerItem[];
  onRefreshGlobal: () => Promise<void>;
}

export function McpServersFeature({ servers, onRefreshGlobal }: McpServersFeatureProps) {
  const adapter = usePlatformAdapter();
  const { pushToast } = useToast();
  const [busy, setBusy] = useState(false);
  const [probingId, setProbingId] = useState<string | null>(null);
  const [probeResults, setProbeResults] = useState<Record<string, McpProbeResult>>({});
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);
  const [confirmDeleteMcp, setConfirmDeleteMcp] = useState<McpServerItem | null>(null);

  const [editorOpen, setEditorOpen] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [name, setName] = useState("");
  const [endpointUrl, setEndpointUrl] = useState("http://127.0.0.1:8000/mcp");
  const [credential, setCredential] = useState("");
  const [enabled, setEnabled] = useState(true);
  const [policies, setPolicies] = useState<Record<string, string>>({});
  const [showJsonImport, setShowJsonImport] = useState(false);
  const [rawJson, setRawJson] = useState("");

  function openNew() {
    setEditingId(null);
    setName("");
    setEndpointUrl("http://127.0.0.1:8000/mcp");
    setCredential("");
    setEnabled(true);
    setPolicies({});
    setEditorOpen(true);
    setFeedback(null);
  }

  function openEdit(srv: McpServerItem) {
    setEditingId(srv.id);
    setName(srv.name);
    setEndpointUrl(srv.endpoint_url);
    setCredential("");
    setEnabled(srv.enabled);
    setPolicies({ ...srv.tool_policies });
    setEditorOpen(true);
    setFeedback(null);
  }

  function handleImportJson() {
    try {
      const parsed = JSON.parse(rawJson) as Record<string, unknown>;
      const serversObj = (parsed.mcpServers ?? parsed) as Record<string, Record<string, unknown>>;
      const firstEntry = Object.entries(serversObj)[0];
      if (!firstEntry) {
        setFeedback({ kind: "err", text: "JSON 中未找到 MCP 服务配置项" });
        return;
      }
      const [srvName, cfg] = firstEntry;
      const url = String(cfg.url ?? cfg.endpoint_url ?? "");
      if (!url) {
        setFeedback({ kind: "err", text: "配置缺少 url / endpoint_url 字段（仅支持 Streamable HTTP）" });
        return;
      }
      setName(srvName);
      setEndpointUrl(url);
      const headers = cfg.headers as Record<string, string> | undefined;
      if (headers?.Authorization) {
        setCredential(headers.Authorization);
      }
      setShowJsonImport(false);
      setRawJson("");
      setFeedback({ kind: "ok", text: `已从 JSON 解析服务「${srvName}」，保存后可探测工具列表。` });
    } catch {
      setFeedback({ kind: "err", text: "JSON 格式解析失败，请检查语法。" });
    }
  }

  async function handleSave(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setFeedback(null);
    try {
      const payload: UpsertMcpServerPayload = {
        name: name.trim(),
        transport: "streamable_http",
        endpoint_url: endpointUrl.trim(),
        credential: credential.trim() ? credential.trim() : undefined,
        tool_policies: policies,
        enabled,
      };
      if (editingId) {
        await adapter.mcps.update(editingId, payload);
        setFeedback({ kind: "ok", text: `已更新 MCP 服务「${payload.name}」。` });
      } else {
        await adapter.mcps.create(payload);
        setFeedback({
          kind: "ok",
          text: `已添加 MCP 服务「${payload.name}」，可点击「探测工具」发现可用工具。`,
        });
      }
      setEditorOpen(false);
      await onRefreshGlobal();
    } catch (err) {
      setFeedback({ kind: "err", text: formatError(err, "保存 MCP 服务失败") });
    } finally {
      setBusy(false);
    }
  }

  async function handleProbe(srv: McpServerItem) {
    setProbingId(srv.id);
    setFeedback(null);
    try {
      const res = await adapter.mcps.probe({
        server_id: srv.id,
        endpoint_url: srv.endpoint_url,
      });
      setProbeResults((prev) => ({ ...prev, [srv.id]: res }));
      setFeedback({
        kind: res.ok ? "ok" : "err",
        text: `${srv.name}：${res.message}`,
      });
      await onRefreshGlobal();
    } catch (err) {
      setFeedback({ kind: "err", text: formatError(err, "探测 MCP 失败") });
    } finally {
      setProbingId(null);
    }
  }

  async function handleDelete(srv: McpServerItem) {
    setBusy(true);
    setFeedback(null);
    try {
      await adapter.mcps.delete(srv.id);
      const msg = `已删除 MCP 服务「${srv.name}」。`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
      setConfirmDeleteMcp(null);
      await onRefreshGlobal();
    } catch (err) {
      const msg = formatError(err, "删除 MCP 服务失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-xl font-semibold text-slate-900">MCP 管理</h2>
          <p className="text-sm text-slate-500 mt-0.5">
            接入本地或远端 MCP Streamable HTTP 服务，通过官方 rmcp 协议自动发现工具并绑定给 Agent 在对话中真实调用。
          </p>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => void onRefreshGlobal()}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-2 text-sm text-slate-700 hover:bg-slate-50"
          >
            <RefreshCw className="w-4 h-4" />
            刷新
          </button>
          <button
            type="button"
            onClick={openNew}
            className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-2 text-sm font-medium text-white hover:bg-blue-700"
          >
            <Plus className="w-4 h-4" />
            新增 MCP 服务
          </button>
        </div>
      </div>

      {feedback && (
        <div
          className={`rounded-lg border px-4 py-3 text-sm ${
            feedback.kind === "ok"
              ? "border-emerald-200 bg-emerald-50 text-emerald-800"
              : "border-rose-200 bg-rose-50 text-rose-700"
          }`}
        >
          {feedback.text}
        </div>
      )}

      {editorOpen && (
        <form
          onSubmit={(e) => void handleSave(e)}
          className="rounded-xl border border-slate-200 bg-white p-5 space-y-4 shadow-xs"
        >
          <div className="flex items-center justify-between">
            <h3 className="text-base font-semibold text-slate-900">
              {editingId ? "编辑 MCP 服务" : "新增 MCP 服务"}
            </h3>
            <button
              type="button"
              onClick={() => setShowJsonImport((v) => !v)}
              className="inline-flex items-center gap-1 text-xs text-blue-600 hover:underline"
            >
              <FileJson className="w-3.5 h-3.5" />
              从 JSON 导入
            </button>
          </div>

          {showJsonImport && (
            <div className="rounded-lg border border-slate-200 bg-slate-50 p-3 space-y-2">
              <textarea
                rows={4}
                value={rawJson}
                onChange={(e) => setRawJson(e.target.value)}
                placeholder='{"mcpServers":{"demo":{"url":"http://127.0.0.1:8000/mcp"}}}'
                className="w-full rounded-lg border border-slate-200 bg-white px-3 py-2 text-xs font-mono"
              />
              <button
                type="button"
                onClick={handleImportJson}
                className="rounded-lg bg-slate-800 px-3 py-1.5 text-xs text-white"
              >
                解析并填充表单
              </button>
            </div>
          )}

          <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">服务名称 *</span>
              <input
                required
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="例如：本地数据库查询 MCP"
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm"
              />
            </label>
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">
                Streamable HTTP Endpoint URL *
              </span>
              <input
                required
                value={endpointUrl}
                onChange={(e) => setEndpointUrl(e.target.value)}
                placeholder="http://127.0.0.1:8000/mcp"
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm font-mono"
              />
            </label>
          </div>

          <label className="block space-y-1">
            <span className="text-xs font-medium text-slate-700">
              认证 Token / Bearer 密钥（可选，本地加密存储，更新时留空保留旧值）
            </span>
            <input
              type="password"
              value={credential}
              onChange={(e) => setCredential(e.target.value)}
              placeholder="Bearer xxx 或 API Token"
              className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm font-mono"
            />
          </label>

          <div className="flex items-center justify-between pt-2">
            <label className="inline-flex items-center gap-2 text-sm text-slate-700">
              <input
                type="checkbox"
                checked={enabled}
                onChange={(e) => setEnabled(e.target.checked)}
              />
              启用该 MCP 服务
            </label>
            <div className="flex gap-2">
              <button
                type="button"
                onClick={() => setEditorOpen(false)}
                className="rounded-lg border border-slate-200 px-4 py-2 text-sm text-slate-700 hover:bg-slate-50"
              >
                取消
              </button>
              <button
                type="submit"
                disabled={busy}
                className="rounded-lg bg-blue-600 px-4 py-2 text-sm font-medium text-white hover:bg-blue-700 disabled:opacity-50"
              >
                保存 MCP
              </button>
            </div>
          </div>
        </form>
      )}

      {servers.length === 0 ? (
        <div className="rounded-xl border border-dashed border-slate-300 bg-white p-10 text-center space-y-2">
          <Plug className="w-8 h-8 text-slate-300 mx-auto" />
          <div className="text-sm font-medium text-slate-700">尚未添加 MCP 服务</div>
          <p className="text-xs text-slate-500">
            添加支持 Streamable HTTP 的 MCP 服务并探测工具列表后，即可在 Agent 配置中绑定使用。
          </p>
        </div>
      ) : (
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
          {servers.map((srv) => {
            const probe = probeResults[srv.id];
            return (
              <div
                key={srv.id}
                className="rounded-xl border border-slate-200 bg-white p-5 space-y-3 shadow-2xs"
              >
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0">
                    <div className="flex items-center gap-2 flex-wrap">
                      <Plug className="w-4 h-4 text-blue-600 shrink-0" />
                      <h3 className="text-base font-semibold text-slate-900">{srv.name}</h3>
                      <span
                        className={`rounded-full border px-2 py-0.5 text-[11px] ${badgeClass(
                          srv.enabled ? "emerald" : "neutral",
                        )}`}
                      >
                        {srv.enabled ? "已启用" : "已停用"}
                      </span>
                    </div>
                    <div className="mt-1 text-xs font-mono text-slate-500 truncate">
                      {srv.endpoint_url}
                    </div>
                  </div>
                  <div className="flex items-center gap-1 shrink-0">
                    <button
                      type="button"
                      onClick={() => openEdit(srv)}
                      className="rounded-lg p-1.5 text-slate-500 hover:bg-slate-100 hover:text-slate-800"
                    >
                      <Pencil className="w-4 h-4" />
                    </button>
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => setConfirmDeleteMcp(srv)}
                      title="删除 MCP 服务"
                      className="rounded-lg p-1.5 text-slate-500 hover:bg-rose-50 hover:text-rose-600"
                    >
                      <Trash2 className="w-4 h-4" />
                    </button>
                  </div>
                </div>

                <div className="text-xs text-slate-600">
                  已发现工具：{srv.discovered_tools.length} 个 · 认证密钥：
                  {srv.credential_present ? "已加密保存" : "无"}
                </div>

                {srv.discovered_tools.length > 0 && (
                  <div className="flex flex-wrap gap-1.5">
                    {srv.discovered_tools.slice(0, 10).map((t) => (
                      <span
                        key={t.name}
                        title={t.description}
                        className="rounded border border-slate-200 bg-slate-50 px-2 py-0.5 text-[11px] font-mono text-slate-700"
                      >
                        {t.name}
                      </span>
                    ))}
                    {srv.discovered_tools.length > 10 && (
                      <span className="text-[11px] text-slate-400">
                        +{srv.discovered_tools.length - 10} 更多
                      </span>
                    )}
                  </div>
                )}

                {probe && (
                  <div
                    className={`rounded-lg border px-3 py-2 text-xs flex items-start gap-2 ${
                      probe.ok
                        ? "border-emerald-200 bg-emerald-50 text-emerald-800"
                        : "border-rose-200 bg-rose-50 text-rose-700"
                    }`}
                  >
                    {probe.ok ? (
                      <CheckCircle2 className="w-4 h-4 shrink-0 mt-0.5" />
                    ) : (
                      <AlertTriangle className="w-4 h-4 shrink-0 mt-0.5" />
                    )}
                    <span>{probe.message}</span>
                  </div>
                )}

                <div className="flex items-center justify-between pt-2 border-t border-slate-100">
                  <span className="text-[11px] text-slate-400">
                    更新于 {formatDateTime(srv.updated_at)}
                  </span>
                  <button
                    type="button"
                    disabled={probingId === srv.id}
                    onClick={() => void handleProbe(srv)}
                    className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-50"
                  >
                    <Activity className="w-3.5 h-3.5 text-blue-600" />
                    {probingId === srv.id ? "探测中..." : "探测并同步工具"}
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      )}
      <ConfirmDialog
        open={confirmDeleteMcp !== null}
        title={`删除 MCP 服务「${confirmDeleteMcp?.name ?? ""}」？`}
        description="删除后其加密认证凭据与已发现工具缓存将一并移除。"
        busy={busy}
        onCancel={() => setConfirmDeleteMcp(null)}
        onConfirm={() => confirmDeleteMcp && void handleDelete(confirmDeleteMcp)}
      />
    </div>
  );
}
