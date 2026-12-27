import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  Plug,
  Plus,
  RefreshCw,
  Pencil,
  Trash2,
  Shield,
  KeyRound,
  FileJson,
  Activity,
  CheckCircle2,
  AlertTriangle,
} from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import { badgeClass, formatDateTime } from "../../lib/labels";
import type {
  McpDiscoveredTool,
  McpProbeResult,
  McpServerItem,
  ToolSafetyPolicy,
} from "../../lib/types";

interface McpServersFeatureProps {
  api: WorkbenchApiClient;
  projectId: string;
}

const POLICY_OPTIONS: Array<{
  value: ToolSafetyPolicy;
  label: string;
  tone: "emerald" | "amber" | "rose" | "neutral";
}> = [
  { value: "read_only", label: "只读自动放行", tone: "emerald" },
  { value: "mutating_single", label: "变更需单人确认", tone: "amber" },
  { value: "critical_four_eyes", label: "高危需双人复核", tone: "rose" },
  { value: "blocked", label: "禁用拦截", tone: "neutral" },
];

interface PolicyRow {
  tool: string;
  policy: ToolSafetyPolicy;
  description?: string;
  suggested?: ToolSafetyPolicy;
  discovered?: boolean;
}

function normalizeSafetyPolicy(raw: string | undefined): ToolSafetyPolicy {
  if (
    raw === "read_only" ||
    raw === "mutating_single" ||
    raw === "critical_four_eyes" ||
    raw === "blocked"
  ) {
    return raw;
  }
  return "mutating_single";
}

export function McpServersFeature({ api, projectId }: McpServersFeatureProps) {
  const [servers, setServers] = useState<McpServerItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);

  const [editorOpen, setEditorOpen] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [name, setName] = useState("");
  const [transport, setTransport] = useState("streamable_http");
  const [endpointUrl, setEndpointUrl] = useState("https://");
  const [visibilityScope, setVisibilityScope] = useState<"private" | "project">("private");
  const [credential, setCredential] = useState("");
  const [enabled, setEnabled] = useState(true);
  const [policyRows, setPolicyRows] = useState<PolicyRow[]>([]);
  const [discoveringTools, setDiscoveringTools] = useState(false);
  const [discoveredTools, setDiscoveredTools] = useState<McpDiscoveredTool[]>([]);
  const [discoverNotice, setDiscoverNotice] = useState<{
    kind: "ok" | "err";
    text: string;
  } | null>(null);
  const [showJsonImport, setShowJsonImport] = useState(false);
  const [rawJsonInput, setRawJsonInput] = useState("");
  const [probingId, setProbingId] = useState<string | null>(null);
  const [probeResults, setProbeResults] = useState<Record<string, McpProbeResult>>({});

  const loadServers = useCallback(
    async (signal?: AbortSignal) => {
      setLoading(true);
      try {
        const items = await api.listMcpServers(projectId, signal);
        if (!signal?.aborted) {
          setServers(items);
        }
      } catch (err) {
        if (!signal?.aborted) {
          setFeedback({
            kind: "err",
            text: err instanceof ApiClientError ? err.message : "加载 MCP 服务清单失败",
          });
        }
      } finally {
        if (!signal?.aborted) {
          setLoading(false);
        }
      }
    },
    [api, projectId],
  );

  useEffect(() => {
    const controller = new AbortController();
    setEditorOpen(false);
    setEditingId(null);
    void loadServers(controller.signal);
    return () => controller.abort();
  }, [loadServers]);

  function mergeDiscoveredToolsIntoRows(
    tools: McpDiscoveredTool[],
    baseRows?: PolicyRow[],
  ) {
    setDiscoveredTools(tools);
    setPolicyRows((prev) => {
      const source = baseRows ?? prev;
      const existingMap = new Map<string, PolicyRow>();
      for (const r of source) {
        const key = r.tool.trim();
        if (key) {
          existingMap.set(key, r);
        }
      }
      const merged: PolicyRow[] = [];
      const seen = new Set<string>();
      for (const t of tools) {
        const nameKey = t.name.trim();
        if (!nameKey || seen.has(nameKey)) continue;
        seen.add(nameKey);
        const suggested = normalizeSafetyPolicy(t.suggested_policy);
        const existing = existingMap.get(nameKey);
        merged.push({
          tool: nameKey,
          policy: existing ? existing.policy : suggested,
          description: t.description,
          suggested,
          discovered: true,
        });
      }
      for (const [k, r] of existingMap.entries()) {
        if (!seen.has(k)) {
          merged.push(r);
        }
      }
      return merged.length > 0 ? merged : [{ tool: "", policy: "mutating_single" }];
    });
  }

  async function handleDiscoverTools(override?: {
    serverId?: string | null;
    transport?: string;
    endpointUrl?: string;
    credential?: string;
    baseRows?: PolicyRow[];
  }) {
    const targetTransport = override?.transport ?? transport;
    const targetUrl = (override?.endpointUrl ?? endpointUrl).trim();
    const targetCred = override?.credential !== undefined ? override.credential : credential;
    const targetServerId = override?.serverId !== undefined ? override.serverId : editingId;

    if (!targetUrl || targetUrl === "https://" || targetUrl === "http://") {
      setDiscoverNotice({
        kind: "err",
        text: "请先填写有效的 MCP 服务端点 URL 后再自动拉取工具方法。",
      });
      return;
    }

    setDiscoveringTools(true);
    setDiscoverNotice(null);
    try {
      const res = await api.discoverMcpTools(projectId, {
        server_id: targetServerId,
        transport: targetTransport,
        endpoint_url: targetUrl,
        credential: targetCred,
      });
      if (res.ok) {
        mergeDiscoveredToolsIntoRows(res.tools, override?.baseRows);
        setDiscoverNotice({
          kind: "ok",
          text:
            res.tools.length > 0
              ? `已自动拉取 ${res.tools.length} 个 MCP 工具方法并填入策略矩阵（已按方法名智能预设建议分级，您可直接下拉调整）。`
              : `${res.message}（服务端当前未暴露任何工具方法）`,
        });
      } else {
        setDiscoverNotice({ kind: "err", text: `自动拉取失败：${res.message}` });
      }
    } catch (err) {
      setDiscoverNotice({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "自动拉取 MCP 工具列表失败",
      });
    } finally {
      setDiscoveringTools(false);
    }
  }

  function openNew() {
    setEditingId(null);
    setName("");
    setTransport("streamable_http");
    setEndpointUrl("https://");
    setVisibilityScope("private");
    setCredential("");
    setEnabled(true);
    setDiscoveredTools([]);
    setDiscoverNotice(null);
    setPolicyRows([]);
    setEditorOpen(true);
  }

  function openEdit(srv: McpServerItem, preloadedTools?: McpDiscoveredTool[]) {
    setEditingId(srv.id);
    setName(srv.name);
    setTransport(srv.transport);
    setEndpointUrl(srv.endpoint_url);
    setVisibilityScope(srv.visibility_scope === "project" ? "project" : "private");
    setCredential("");
    setEnabled(srv.enabled);
    setDiscoverNotice(null);
    const rows: PolicyRow[] = Object.entries(srv.tool_policies).map(([tool, pol]) => ({
      tool,
      policy: (POLICY_OPTIONS.some((o) => o.value === pol) ? pol : "mutating_single") as ToolSafetyPolicy,
    }));
    setPolicyRows(rows);
    setEditorOpen(true);

    if (preloadedTools && preloadedTools.length > 0) {
      mergeDiscoveredToolsIntoRows(preloadedTools, rows);
      setDiscoverNotice({
        kind: "ok",
        text: `已将探测发现的 ${preloadedTools.length} 个工具方法同步到策略矩阵，请逐项确认安全分级后保存。`,
      });
    } else if (srv.transport === "streamable_http" && srv.endpoint_url.startsWith("http")) {
      setDiscoveredTools([]);
      void handleDiscoverTools({
        serverId: srv.id,
        transport: srv.transport,
        endpointUrl: srv.endpoint_url,
        credential: "",
        baseRows: rows,
      });
    }
  }

  async function handleSave(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setFeedback(null);
    try {
      const toolPolicies: Record<string, string> = {};
      for (const row of policyRows) {
        const t = row.tool.trim();
        if (t) {
          toolPolicies[t] = row.policy;
        }
      }
      const payload = {
        name: name.trim(),
        transport,
        endpoint_url: endpointUrl.trim(),
        visibility_scope: visibilityScope,
        credential: credential.trim() ? credential.trim() : undefined,
        tool_policies: toolPolicies,
        enabled,
      };
      const saved = editingId
        ? await api.updateMcpServer(projectId, editingId, payload)
        : await api.createMcpServer(projectId, payload);
      setEditorOpen(false);
      setEditingId(null);
      setCredential("");
      setFeedback({
        kind: "ok",
        text: `已保存 MCP 服务「${saved.name}」（工具安全分级与加密凭据已生效）。`,
      });
      await loadServers();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "保存 MCP 服务失败",
      });
    } finally {
      setBusy(false);
    }
  }

  function handleImportFromJson() {
    setFeedback(null);
    let parsed: unknown;
    try {
      parsed = JSON.parse(rawJsonInput.trim());
    } catch {
      setFeedback({ kind: "err", text: "JSON 格式不合法，请检查括号与引号后重试。" });
      return;
    }
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      setFeedback({ kind: "err", text: "请粘贴标准 MCP JSON 对象（例如 { \"troubleshoot\": { \"url\": \"...\", \"headers\": { \"Authorization\": \"Bearer ...\" } } }）。" });
      return;
    }

    const root = parsed as Record<string, unknown>;
    const serversMap =
      root.mcpServers && typeof root.mcpServers === "object" && !Array.isArray(root.mcpServers)
        ? (root.mcpServers as Record<string, unknown>)
        : root;

    let parsedName = "";
    let entry: Record<string, unknown> | null = null;
    if (typeof serversMap.url === "string") {
      entry = serversMap;
    } else {
      const firstKey = Object.keys(serversMap).find((k) => {
        const v = serversMap[k];
        return v && typeof v === "object" && !Array.isArray(v) && typeof (v as Record<string, unknown>).url === "string";
      });
      if (firstKey) {
        parsedName = firstKey;
        entry = serversMap[firstKey] as Record<string, unknown>;
      }
    }

    if (!entry || typeof entry.url !== "string" || !entry.url.trim()) {
      setFeedback({ kind: "err", text: "未在 JSON 中找到有效的 url 字段。" });
      return;
    }

    if (parsedName) {
      setName(parsedName);
    }
    setTransport("streamable_http");
    setEndpointUrl(entry.url.trim());

    let parsedCred = "";
    const headersObj =
      entry.headers && typeof entry.headers === "object" && !Array.isArray(entry.headers)
        ? (entry.headers as Record<string, unknown>)
        : null;
    if (headersObj) {
      const authKey = Object.keys(headersObj).find((k) => k.toLowerCase() === "authorization");
      const rawAuth = authKey ? headersObj[authKey] : undefined;
      if (typeof rawAuth === "string" && rawAuth.trim()) {
        parsedCred = rawAuth.trim().replace(/^Bearer\s+/i, "");
        setCredential(parsedCred);
      }
    }

    setShowJsonImport(false);
    setRawJsonInput("");
    setFeedback({
      kind: "ok",
      text: `已从 JSON 解析填充 MCP 配置${parsedName ? `「${parsedName}」` : ""}，正在自动拉取服务端工具方法清单...`,
    });
    void handleDiscoverTools({
      serverId: editingId,
      transport: "streamable_http",
      endpointUrl: entry.url.trim(),
      credential: parsedCred,
    });
  }

  async function handleProbe(srv: McpServerItem) {
    setProbingId(srv.id);
    setFeedback(null);
    try {
      const res = await api.probeMcpServer(projectId, srv.id);
      setProbeResults((prev) => ({ ...prev, [srv.id]: res }));
      setFeedback({
        kind: res.ok ? "ok" : "err",
        text: `「${srv.name}」探测结果：${res.message}`,
      });
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "MCP 连通性探测失败",
      });
    } finally {
      setProbingId(null);
    }
  }

  async function handleDelete(srv: McpServerItem) {
    setBusy(true);
    setFeedback(null);
    try {
      await api.deleteMcpServer(projectId, srv.id);
      setFeedback({ kind: "ok", text: `已删除 MCP 服务「${srv.name}」。` });
      await loadServers();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "删除 MCP 服务失败",
      });
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div>
          <h2 className="text-xl font-semibold text-slate-900 flex items-center gap-2">
            <Plug className="w-5 h-5 text-blue-600" />
            MCP 工具服务与安全边界
          </h2>
          <p className="text-sm text-slate-500 mt-1">
            接入受控外部工具协议服务，按工具维度强制声明只读、单人审批、高危双人复核或禁用拦截策略；访问凭据仅密文存储不回显。
          </p>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => void loadServers()}
            disabled={loading}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-2 text-xs font-medium text-slate-700 hover:bg-slate-50"
          >
            <RefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
            刷新
          </button>
          <button
            type="button"
            onClick={openNew}
            className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-2 text-xs font-medium text-white hover:bg-blue-700"
          >
            <Plus className="w-3.5 h-3.5" />
            注册 MCP 服务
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

      {editorOpen && (
        <form
          onSubmit={handleSave}
          className="rounded-xl border border-blue-200 bg-white p-5 space-y-4 shadow-xs"
        >
          <div className="flex items-center justify-between gap-2">
            <h3 className="text-sm font-semibold text-slate-900">
              {editingId ? "编辑 MCP 服务配置" : "注册新 MCP 服务"}
            </h3>
            <div className="flex items-center gap-3">
              <button
                type="button"
                onClick={() => setShowJsonImport((v) => !v)}
                className="inline-flex items-center gap-1 text-xs font-medium text-blue-700 hover:underline"
              >
                <FileJson className="w-3.5 h-3.5" />
                {showJsonImport ? "收起 JSON 导入" : "从标准 MCP JSON 一键填充"}
              </button>
              <button
                type="button"
                onClick={() => setEditorOpen(false)}
                className="text-xs text-slate-500 hover:text-slate-800"
              >
                取消
              </button>
            </div>
          </div>

          {showJsonImport && (
            <div className="rounded-lg border border-blue-200 bg-blue-50/50 p-3 space-y-2 text-xs">
              <div className="text-slate-700 font-medium">
                粘贴标准 MCP 配置 JSON（支持 <code>{"{ \"name\": { \"url\": \"...\", \"headers\": { \"Authorization\": \"Bearer ...\" } } }"}</code> 或 <code>mcpServers</code> 包装格式）：
              </div>
              <textarea
                rows={5}
                value={rawJsonInput}
                onChange={(e) => setRawJsonInput(e.target.value)}
                placeholder={'{\n  "troubleshoot": {\n    "url": "https://example.com/mcp/...",\n    "headers": { "Authorization": "Bearer <token>" }\n  }\n}'}
                className="w-full rounded-lg border border-slate-300 bg-white p-2.5 font-mono text-xs"
              />
              <div className="flex justify-end">
                <button
                  type="button"
                  onClick={handleImportFromJson}
                  className="rounded-md bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700"
                >
                  解析并填充表单
                </button>
              </div>
            </div>
          )}
          <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-4 gap-4 text-xs">
            <label className="space-y-1">
              <span className="font-medium text-slate-700">服务名称</span>
              <input
                required
                id="mcp-name-input"
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="例如：k8s-prod-readonly"
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm"
              />
            </label>
            <label className="space-y-1">
              <span className="font-medium text-slate-700">传输协议</span>
              <select
                value={transport}
                onChange={(e) => setTransport(e.target.value)}
                className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
              >
                <option value="streamable_http">Streamable HTTP（推荐，支持远程 URL + Bearer）</option>
                <option value="edge_tunnel">边缘隧道 MCP（edge_tunnel）</option>
              </select>
            </label>
            <label className="space-y-1">
              <span className="font-medium text-slate-700">可见范围</span>
              <select
                value={visibilityScope}
                onChange={(e) => setVisibilityScope(e.target.value as "private" | "project")}
                className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
              >
                <option value="private">仅本人私用（默认）</option>
                <option value="project">项目共享</option>
              </select>
            </label>
            <label className="space-y-1">
              <span className="font-medium text-slate-700">访问凭据（只写不读）</span>
              <input
                type="password"
                autoComplete="new-password"
                value={credential}
                onChange={(e) => setCredential(e.target.value)}
                placeholder={editingId ? "留空则保留原密文凭据" : "可选 Bearer Token / API Key"}
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm"
              />
            </label>
          </div>

          <label className="block space-y-1 text-xs">
            <span className="font-medium text-slate-700">服务端点地址</span>
            <input
              required
              id="mcp-endpoint-input"
              value={endpointUrl}
              onChange={(e) => setEndpointUrl(e.target.value)}
              placeholder="https://mcp.internal.example/sse"
              className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm font-mono"
            />
          </label>

          {/* 逐工具安全分级矩阵 */}
          <div className="rounded-lg border border-slate-200 bg-slate-50 p-4 space-y-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-wrap items-center gap-2">
                <span className="text-xs font-medium text-slate-800 flex items-center gap-1.5">
                  <Shield className="w-3.5 h-3.5 text-blue-600" />
                  工具安全策略分级矩阵
                </span>
                {discoveredTools.length > 0 && (
                  <span className="rounded-full border border-emerald-200 bg-emerald-50 px-2 py-0.5 text-[11px] font-medium text-emerald-700">
                    已自动拉取 {discoveredTools.length} 个方法
                  </span>
                )}
              </div>
              <div className="flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  disabled={discoveringTools || transport !== "streamable_http"}
                  onClick={() => void handleDiscoverTools()}
                  className="inline-flex items-center gap-1 rounded-md border border-blue-200 bg-blue-50 px-2.5 py-1 text-xs font-medium text-blue-700 hover:bg-blue-100 disabled:opacity-50"
                >
                  <RefreshCw className={`w-3 h-3 ${discoveringTools ? "animate-spin" : ""}`} />
                  {discoveringTools ? "正在拉取工具..." : "自动拉取工具方法"}
                </button>
                {policyRows.length > 1 && (
                  <div className="flex items-center gap-1 text-[11px]">
                    <button
                      type="button"
                      onClick={() =>
                        setPolicyRows((rows) => rows.map((r) => ({ ...r, policy: "read_only" })))
                      }
                      className="rounded border border-slate-200 bg-white px-2 py-1 text-slate-600 hover:bg-slate-100"
                    >
                      全设只读
                    </button>
                    <button
                      type="button"
                      onClick={() =>
                        setPolicyRows((rows) =>
                          rows.map((r) => ({ ...r, policy: "mutating_single" })),
                        )
                      }
                      className="rounded border border-slate-200 bg-white px-2 py-1 text-slate-600 hover:bg-slate-100"
                    >
                      全设单人确认
                    </button>
                    {discoveredTools.length > 0 && (
                      <button
                        type="button"
                        onClick={() =>
                          setPolicyRows((rows) =>
                            rows.map((r) => ({
                              ...r,
                              policy: r.suggested ?? r.policy,
                            })),
                          )
                        }
                        className="rounded border border-slate-200 bg-white px-2 py-1 text-slate-600 hover:bg-slate-100"
                      >
                        恢复推荐策略
                      </button>
                    )}
                  </div>
                )}
                <button
                  type="button"
                  onClick={() =>
                    setPolicyRows((rows) => [...rows, { tool: "", policy: "mutating_single" }])
                  }
                  className="text-xs text-blue-700 hover:underline"
                >
                  + 手动添加工具
                </button>
              </div>
            </div>

            {discoverNotice && (
              <div
                className={`rounded-md border px-3 py-2 text-[11px] ${
                  discoverNotice.kind === "ok"
                    ? "border-emerald-200 bg-emerald-50 text-emerald-800"
                    : "border-amber-200 bg-amber-50 text-amber-800"
                }`}
              >
                {discoverNotice.text}
              </div>
            )}

            <datalist id="mcp-discovered-tools-datalist">
              {discoveredTools.map((t) => (
                <option key={t.name} value={t.name}>
                  {t.description}
                </option>
              ))}
            </datalist>

            {policyRows.length === 0 ? (
              <div className="rounded-lg border border-dashed border-slate-300 bg-white px-4 py-5 text-center text-xs text-slate-500">
                点击右上角「自动拉取工具方法」从 MCP 服务端动态获取全部工具名称，或点击「+ 手动添加工具」配置策略。
              </div>
            ) : (
              <div className="space-y-2 max-h-72 overflow-y-auto pr-1">
                {policyRows.map((row, idx) => (
                  <div
                    key={`${row.tool}-${idx}`}
                    className="rounded-lg border border-slate-200 bg-white p-2.5 space-y-1.5"
                  >
                    <div className="flex flex-wrap items-center gap-2">
                      {discoveredTools.length > 0 && row.discovered ? (
                        <div className="flex-1 min-w-48 flex items-center gap-2">
                          <code className="font-mono text-xs font-semibold text-slate-900">
                            {row.tool}
                          </code>
                          <span className="rounded bg-blue-50 px-1.5 py-0.5 text-[10px] font-medium text-blue-700">
                            已发现
                          </span>
                        </div>
                      ) : (
                        <input
                          list="mcp-discovered-tools-datalist"
                          value={row.tool}
                          onChange={(e) => {
                            const val = e.target.value;
                            const hit = discoveredTools.find((d) => d.name === val);
                            setPolicyRows((rows) =>
                              rows.map((r, i) =>
                                i === idx
                                  ? {
                                      ...r,
                                      tool: val,
                                      description: hit?.description ?? r.description,
                                      policy: hit
                                        ? normalizeSafetyPolicy(hit.suggested_policy)
                                        : r.policy,
                                    }
                                  : r,
                              ),
                            );
                          }}
                          placeholder="选择或输入工具方法名（例如 restart_pod）"
                          className="flex-1 min-w-48 rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-xs font-mono"
                        />
                      )}
                      <select
                        value={row.policy}
                        onChange={(e) =>
                          setPolicyRows((rows) =>
                            rows.map((r, i) =>
                              i === idx ? { ...r, policy: e.target.value as ToolSafetyPolicy } : r,
                            ),
                          )
                        }
                        className="rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 text-xs"
                      >
                        {POLICY_OPTIONS.map((opt) => (
                          <option key={opt.value} value={opt.value}>
                            {opt.label}
                          </option>
                        ))}
                      </select>
                      <button
                        type="button"
                        onClick={() => setPolicyRows((rows) => rows.filter((_, i) => i !== idx))}
                        className="text-xs text-rose-600 hover:underline px-1.5"
                      >
                        移除
                      </button>
                    </div>
                    {row.description && (
                      <div className="text-[11px] text-slate-500 leading-snug">
                        {row.description}
                      </div>
                    )}
                  </div>
                ))}
              </div>
            )}
          </div>

          <div className="flex items-center justify-between">
            <label className="inline-flex items-center gap-2 text-xs text-slate-700">
              <input
                type="checkbox"
                checked={enabled}
                onChange={(e) => setEnabled(e.target.checked)}
              />
              启用该 MCP 服务
            </label>
            <div className="flex items-center gap-2">
              <button
                type="button"
                onClick={() => setEditorOpen(false)}
                className="rounded-lg border border-slate-200 px-3 py-1.5 text-xs text-slate-700"
              >
                取消
              </button>
              <button
                type="submit"
                disabled={busy}
                className="rounded-lg bg-blue-600 px-4 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
              >
                {busy ? "保存中..." : "保存配置"}
              </button>
            </div>
          </div>
        </form>
      )}

      {loading ? (
        <div className="rounded-xl border border-slate-200 bg-white p-10 text-center text-xs text-slate-500">
          正在加载 MCP 服务清单...
        </div>
      ) : servers.length === 0 ? (
        <div className="rounded-xl border border-slate-200 bg-white p-10 text-center space-y-2">
          <div className="text-sm font-medium text-slate-700">暂无已注册 MCP 服务</div>
          <p className="text-xs text-slate-500">
            点击右上角「注册 MCP 服务」添加外部查询或诊断工具，并定义逐工具安全审批策略。
          </p>
        </div>
      ) : (
        <div className="space-y-3">
          {servers.map((srv) => (
            <div
              key={srv.id}
              className="rounded-xl border border-slate-200 bg-white p-5 space-y-3"
            >
              <div className="flex flex-wrap items-start justify-between gap-3">
                <div className="space-y-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <h3 className="text-sm font-semibold text-slate-900">{srv.name}</h3>
                    <span
                      className={`inline-flex items-center rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass("neutral")}`}
                    >
                      {srv.transport}
                    </span>
                    <span
                      className={`inline-flex items-center rounded-full border px-2 py-0.5 text-[11px] ${badgeClass(
                        srv.visibility_scope === "project" ? "emerald" : "blue",
                      )}`}
                    >
                      {srv.visibility_scope === "project" ? "项目共享" : "仅本人私用"}
                    </span>
                    <span
                      className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] ${badgeClass(
                        srv.credential_present ? "emerald" : "neutral",
                      )}`}
                    >
                      <KeyRound className="w-3 h-3" />
                      {srv.credential_present ? "已密文托管凭据" : "未配置凭据"}
                    </span>
                  </div>
                  <div className="text-xs font-mono text-slate-500">{srv.endpoint_url}</div>
                </div>
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    disabled={probingId === srv.id || srv.transport !== "streamable_http"}
                    onClick={() => void handleProbe(srv)}
                    className="inline-flex items-center gap-1 rounded-md border border-blue-200 bg-blue-50 px-2.5 py-1.5 text-xs font-medium text-blue-700 hover:bg-blue-100 disabled:opacity-50"
                  >
                    <Activity className={`w-3 h-3 ${probingId === srv.id ? "animate-pulse" : ""}`} />
                    {probingId === srv.id ? "探测中..." : "探测连通性"}
                  </button>
                  <button
                    type="button"
                    onClick={() => openEdit(srv)}
                    className="inline-flex items-center gap-1 rounded-md border border-slate-200 px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
                  >
                    <Pencil className="w-3 h-3" />
                    编辑
                  </button>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => void handleDelete(srv)}
                    className="inline-flex items-center gap-1 rounded-md border border-rose-200 px-2.5 py-1.5 text-xs text-rose-700 hover:bg-rose-50"
                  >
                    <Trash2 className="w-3 h-3" />
                    删除
                  </button>
                </div>
              </div>

              {probeResults[srv.id] && (
                <div
                  className={`rounded-lg border px-3 py-2.5 text-xs space-y-2 ${
                    probeResults[srv.id].ok
                      ? "border-emerald-200 bg-emerald-50/70 text-emerald-900"
                      : "border-rose-200 bg-rose-50/70 text-rose-800"
                  }`}
                >
                  <div className="flex items-center gap-1.5 font-medium">
                    {probeResults[srv.id].ok ? (
                      <CheckCircle2 className="w-3.5 h-3.5 text-emerald-600 shrink-0" />
                    ) : (
                      <AlertTriangle className="w-3.5 h-3.5 text-rose-600 shrink-0" />
                    )}
                    <span>{probeResults[srv.id].message}</span>
                  </div>
                  {probeResults[srv.id].tools.length > 0 && (
                    <div className="space-y-2 pt-1">
                      <div className="flex flex-wrap gap-1.5">
                        {probeResults[srv.id].tools.slice(0, 20).map((t) => (
                          <span
                            key={t.name}
                            title={t.description || t.name}
                            className="rounded border border-emerald-200 bg-white px-2 py-0.5 font-mono text-[11px] text-slate-700"
                          >
                            {t.name}
                          </span>
                        ))}
                        {probeResults[srv.id].tools.length > 20 && (
                          <span className="text-[11px] text-slate-500">
                            等共 {probeResults[srv.id].tools.length} 个工具
                          </span>
                        )}
                      </div>
                      <button
                        type="button"
                        onClick={() => openEdit(srv, probeResults[srv.id].tools)}
                        className="inline-flex items-center gap-1 rounded-md border border-blue-200 bg-white px-2.5 py-1 text-[11px] font-medium text-blue-700 hover:bg-blue-50"
                      >
                        <Shield className="w-3 h-3" />
                        一键同步到安全策略矩阵（选择逐工具策略）
                      </button>
                    </div>
                  )}
                </div>
              )}

              <div className="flex flex-wrap items-center gap-2 pt-2 border-t border-slate-100">
                <span className="text-[11px] text-slate-500">工具策略：</span>
                {Object.keys(srv.tool_policies).length === 0 ? (
                  <span className="text-[11px] text-slate-400">未声明显式工具策略</span>
                ) : (
                  Object.entries(srv.tool_policies).map(([tool, pol]) => {
                    const meta = POLICY_OPTIONS.find((o) => o.value === pol);
                    return (
                      <span
                        key={tool}
                        className={`inline-flex items-center gap-1 rounded-md border px-2 py-0.5 text-[11px] ${badgeClass(
                          meta?.tone ?? "neutral",
                        )}`}
                      >
                        <code className="font-mono">{tool}</code> · {meta?.label ?? pol}
                      </span>
                    );
                  })
                )}
                <span className="ml-auto text-[11px] text-slate-400">
                  更新于 {formatDateTime(srv.updated_at)}
                </span>
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
