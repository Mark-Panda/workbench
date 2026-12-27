import { useCallback, useEffect, useMemo, useState, type FormEvent } from "react";
import {
  Sparkles,
  Plus,
  RefreshCw,
  Copy,
  Trash2,
  Sliders,
  Play,
  ArrowLeft,
  ShieldAlert,
  CheckCircle2,
  Search,
  Smartphone,
  Activity,
  Wrench,
} from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import { badgeClass, formatDateTime } from "../../lib/labels";
import { DeviceAgentDrawer } from "../devices/DeviceAgentDrawer";
import type {
  AgentItem,
  AgentRunTraceDetail,
  DebugRunAgentResponse,
  HubModelCatalog,
  McpServerItem,
  SkillItem,
  UpsertAgentPayload,
} from "../../lib/types";

interface AgentsFeatureProps {
  api: WorkbenchApiClient;
  projectId: string;
  onInspectTraceRun?: (runId: string) => void;
}

const CATEGORY_LABELS: Record<string, string> = {
  test: "测试编排",
  ops: "运维诊断",
  dev: "代码研发",
  prd: "需求分析",
  general: "通用助手",
};

const POLICY_LABELS: Record<string, { label: string; tone: "emerald" | "amber" | "rose" | "neutral" }> =
  {
    read_only: { label: "只读自动放行", tone: "emerald" },
    mutating_single: { label: "变更需单人确认", tone: "amber" },
    critical_four_eyes: { label: "高危需双人复核", tone: "rose" },
    blocked: { label: "已禁用拦截", tone: "neutral" },
  };

function emptyForm(): UpsertAgentPayload {
  return {
    name: "",
    category: "test",
    description: "",
    system_prompt:
      "你是企业级软件工程智能体。请严格基于事实与授权范围给出清晰的步骤化结论，禁止臆造未验证的日志或数据。",
    visibility_scope: "private",
    model_mode: "default",
    primary_model_id: null,
    fallback_model_id: null,
    temperature: 0.1,
    bound_skill_ids: [],
    bound_mcp_ids: [],
    max_steps: 35,
    timeout_seconds: 1800,
    enabled: true,
  };
}

export function AgentsFeature({ api, projectId, onInspectTraceRun }: AgentsFeatureProps) {
  const [agents, setAgents] = useState<AgentItem[]>([]);
  const [skills, setSkills] = useState<SkillItem[]>([]);
  const [mcps, setMcps] = useState<McpServerItem[]>([]);
  const [modelCatalog, setModelCatalog] = useState<HubModelCatalog>({
    models: [],
    default_route: null,
  });
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);

  // List filter state
  const [catFilter, setCatFilter] = useState("all");
  const [searchQuery, setSearchQuery] = useState("");

  // Studio view state
  const [studioOpen, setStudioOpen] = useState(false);
  const [editingAgentId, setEditingAgentId] = useState<string | null>(null);
  const [form, setForm] = useState<UpsertAgentPayload>(emptyForm);

  // Studio right-pane debug state (Dry-Run vs Real MCP Tool Execution with Trace)
  const [debugMessage, setDebugMessage] = useState("请分析接口出现 502 时的第一步排查建议。");
  const [studioRunMode, setStudioRunMode] = useState<"dry_run" | "live_mcp">("dry_run");
  const [debugBusy, setDebugBusy] = useState(false);
  const [debugResult, setDebugResult] = useState<DebugRunAgentResponse | null>(null);
  const [liveTraceResult, setLiveTraceResult] = useState<AgentRunTraceDetail | null>(null);
  const [driveAgentId, setDriveAgentId] = useState<string | null>(null);

  const loadAll = useCallback(
    async (signal?: AbortSignal) => {
      setLoading(true);
      try {
        const [a, s, m, cat] = await Promise.all([
          api.listAgents(projectId, signal),
          api.listSkills(projectId, signal),
          api.listMcpServers(projectId, signal),
          api.listHubModels(projectId, "chat", signal),
        ]);
        if (!signal?.aborted) {
          setAgents(a);
          setSkills(s);
          setMcps(m);
          setModelCatalog(cat);
        }
      } catch (err) {
        if (!signal?.aborted) {
          setFeedback({
            kind: "err",
            text: err instanceof ApiClientError ? err.message : "加载 Agent 与能力资产失败",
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
    setStudioOpen(false);
    setEditingAgentId(null);
    setDebugResult(null);
    setLiveTraceResult(null);
    void loadAll(controller.signal);
    return () => controller.abort();
  }, [loadAll]);

  const filteredAgents = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return agents.filter((a) => {
      if (catFilter !== "all" && a.category !== catFilter) {
        return false;
      }
      if (!q) {
        return true;
      }
      return (
        a.name.toLowerCase().includes(q) ||
        a.description.toLowerCase().includes(q) ||
        a.primary_model_label.toLowerCase().includes(q)
      );
    });
  }, [agents, catFilter, searchQuery]);

  function openNewStudio() {
    setEditingAgentId(null);
    setForm(emptyForm());
    setDebugResult(null);
    setFeedback(null);
    setStudioOpen(true);
  }

  function openEditStudio(agent: AgentItem) {
    setEditingAgentId(agent.id);
    setForm({
      name: agent.name,
      category: agent.category,
      description: agent.description,
      system_prompt: agent.system_prompt,
      visibility_scope: agent.visibility_scope === "project" ? "project" : "private",
      model_mode: agent.model_mode === "pinned" ? "pinned" : "default",
      primary_model_id: agent.primary_model_id,
      fallback_model_id: agent.fallback_model_id,
      temperature: agent.temperature,
      bound_skill_ids: [...agent.bound_skill_ids],
      bound_mcp_ids: [...agent.bound_mcp_ids],
      max_steps: agent.max_steps,
      timeout_seconds: agent.timeout_seconds,
      enabled: agent.enabled,
    });
    setDebugResult(null);
    setFeedback(null);
    setStudioOpen(true);
  }

  async function handleSaveStudio(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setFeedback(null);
    try {
      const payload: UpsertAgentPayload = {
        ...form,
        name: form.name.trim(),
        description: form.description.trim(),
        primary_model_id: form.model_mode === "pinned" ? form.primary_model_id : null,
        fallback_model_id: form.model_mode === "pinned" ? form.fallback_model_id : null,
      };
      const saved = editingAgentId
        ? await api.updateAgent(projectId, editingAgentId, payload)
        : await api.createAgent(projectId, payload);
      setEditingAgentId(saved.id);
      setFeedback({
        kind: "ok",
        text: `已保存 Agent「${saved.name}」（v${saved.version}），可直接在右侧沙箱执行调试。`,
      });
      await loadAll();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "保存 Agent 失败",
      });
    } finally {
      setBusy(false);
    }
  }

  async function handleDebugRun(e: FormEvent) {
    e.preventDefault();
    if (!editingAgentId) {
      setFeedback({ kind: "err", text: "请先点击左侧「保存 Agent」后再发起沙箱调试运行。" });
      return;
    }
    setDebugBusy(true);
    setFeedback(null);
    try {
      if (studioRunMode === "live_mcp") {
        setLiveTraceResult(null);
        const detail = await api.startAgentRun(projectId, editingAgentId, {
          message: debugMessage.trim(),
          execution_mode: "live",
          visibility_scope: "private",
          draft_system_prompt: form.system_prompt,
          draft_bound_skill_ids: form.bound_skill_ids,
          draft_bound_mcp_ids: form.bound_mcp_ids,
        });
        setLiveTraceResult(detail);
      } else {
        setLiveTraceResult(null);
        const res = await api.debugRunAgent(projectId, editingAgentId, {
          message: debugMessage.trim(),
          draft_system_prompt: form.system_prompt,
          draft_bound_skill_ids: form.bound_skill_ids,
          draft_bound_mcp_ids: form.bound_mcp_ids,
        });
        setDebugResult(res);
      }
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "调试运行失败",
      });
    } finally {
      setDebugBusy(false);
    }
  }

  async function handleClone(agent: AgentItem) {
    setBusy(true);
    setFeedback(null);
    try {
      const cloned = await api.cloneAgent(projectId, agent.id);
      setFeedback({
        kind: "ok",
        text: `已克隆生成私有副本「${cloned.name}」。`,
      });
      await loadAll();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "克隆 Agent 失败",
      });
    } finally {
      setBusy(false);
    }
  }

  async function handleDelete(agent: AgentItem) {
    setBusy(true);
    setFeedback(null);
    try {
      await api.deleteAgent(projectId, agent.id);
      setFeedback({ kind: "ok", text: `已删除 Agent「${agent.name}」。` });
      await loadAll();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "删除 Agent 失败",
      });
    } finally {
      setBusy(false);
    }
  }

  function toggleSelection(list: string[], id: string): string[] {
    return list.includes(id) ? list.filter((x) => x !== id) : [...list, id];
  }

  if (studioOpen) {
    return (
      <div className="space-y-5">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-3">
            <button
              type="button"
              onClick={() => setStudioOpen(false)}
              className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
            >
              <ArrowLeft className="w-3.5 h-3.5" />
              返回列表
            </button>
            <div>
              <h2 className="text-lg font-semibold text-slate-900">
                {editingAgentId ? `Agent Studio 编排：${form.name || "未命名"}` : "新建云端 Agent"}
              </h2>
              <p className="text-xs text-slate-500">
                左侧配置人设、模型策略、绑定 SKILL 与 MCP 能力；右侧实时沙箱调试（Dry-Run，不执行真实写副作用）。
              </p>
            </div>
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

        <div className="grid grid-cols-1 xl:grid-cols-12 gap-6 items-start">
          {/* 左栏：编排配置 */}
          <form
            onSubmit={handleSaveStudio}
            className="xl:col-span-7 rounded-xl border border-slate-200 bg-white p-5 space-y-4"
          >
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-4 text-xs">
              <label className="space-y-1">
                <span className="font-medium text-slate-700">Agent 名称</span>
                <input
                  required
                  id="agent-studio-name"
                  value={form.name}
                  onChange={(e) => setForm((f) => ({ ...f, name: e.target.value }))}
                  placeholder="例如：支付回归诊断专家"
                  className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm"
                />
              </label>
              <label className="space-y-1">
                <span className="font-medium text-slate-700">业务分类</span>
                <select
                  value={form.category}
                  onChange={(e) => setForm((f) => ({ ...f, category: e.target.value }))}
                  className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
                >
                  {Object.entries(CATEGORY_LABELS).map(([k, label]) => (
                    <option key={k} value={k}>
                      {label}
                    </option>
                  ))}
                </select>
              </label>
              <label className="space-y-1">
                <span className="font-medium text-slate-700">可见范围</span>
                <select
                  value={form.visibility_scope}
                  onChange={(e) =>
                    setForm((f) => ({
                      ...f,
                      visibility_scope: e.target.value as "private" | "project",
                    }))
                  }
                  className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
                >
                  <option value="private">仅本人可见（默认私有）</option>
                  <option value="project">项目成员共享</option>
                </select>
              </label>
              <label className="space-y-1">
                <span className="font-medium text-slate-700">模型选择策略</span>
                <select
                  value={form.model_mode}
                  onChange={(e) =>
                    setForm((f) => ({
                      ...f,
                      model_mode: e.target.value as "default" | "pinned",
                      primary_model_id:
                        e.target.value === "pinned"
                          ? (f.primary_model_id ?? modelCatalog.models[0]?.id ?? null)
                          : null,
                    }))
                  }
                  className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
                >
                  <option value="default">跟随租户默认路由（推荐）</option>
                  <option value="pinned">指定已验证模型</option>
                </select>
              </label>
            </div>

            {form.model_mode === "pinned" && (
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-4 text-xs rounded-lg bg-slate-50 border border-slate-200 p-3">
                <label className="space-y-1">
                  <span className="font-medium text-slate-700">主模型</span>
                  <select
                    required
                    value={form.primary_model_id ?? ""}
                    onChange={(e) =>
                      setForm((f) => ({ ...f, primary_model_id: e.target.value || null }))
                    }
                    className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
                  >
                    <option value="">请选择已验证模型</option>
                    {modelCatalog.models.map((m) => (
                      <option key={m.id} value={m.id}>
                        {m.display_name}
                      </option>
                    ))}
                  </select>
                </label>
                <label className="space-y-1">
                  <span className="font-medium text-slate-700">备选回退模型（可选）</span>
                  <select
                    value={form.fallback_model_id ?? ""}
                    onChange={(e) =>
                      setForm((f) => ({ ...f, fallback_model_id: e.target.value || null }))
                    }
                    className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
                  >
                    <option value="">无回退模型</option>
                    {modelCatalog.models.map((m) => (
                      <option key={m.id} value={m.id}>
                        {m.display_name}
                      </option>
                    ))}
                  </select>
                </label>
              </div>
            )}

            <label className="block space-y-1 text-xs">
              <span className="font-medium text-slate-700">简要说明</span>
              <input
                value={form.description}
                onChange={(e) => setForm((f) => ({ ...f, description: e.target.value }))}
                placeholder="说明该 Agent 擅长的场景与使用边界"
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm"
              />
            </label>

            <label className="block space-y-1 text-xs">
              <span className="font-medium text-slate-700">系统提示词（System Prompt）</span>
              <textarea
                required
                rows={5}
                id="agent-studio-prompt"
                value={form.system_prompt}
                onChange={(e) => setForm((f) => ({ ...f, system_prompt: e.target.value }))}
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm font-mono"
              />
            </label>

            <div className="grid grid-cols-3 gap-3 text-xs">
              <label className="space-y-1">
                <span className="font-medium text-slate-700">温度 ({form.temperature})</span>
                <input
                  type="number"
                  step="0.1"
                  min="0"
                  max="1"
                  value={form.temperature}
                  onChange={(e) =>
                    setForm((f) => ({ ...f, temperature: Number(e.target.value) || 0 }))
                  }
                  className="w-full rounded-lg border border-slate-300 px-2.5 py-1.5 text-sm"
                />
              </label>
              <label className="space-y-1">
                <span className="font-medium text-slate-700">最大步数</span>
                <input
                  type="number"
                  min="1"
                  max="200"
                  value={form.max_steps}
                  onChange={(e) =>
                    setForm((f) => ({ ...f, max_steps: Number(e.target.value) || 35 }))
                  }
                  className="w-full rounded-lg border border-slate-300 px-2.5 py-1.5 text-sm"
                />
              </label>
              <label className="space-y-1">
                <span className="font-medium text-slate-700">超时（秒）</span>
                <input
                  type="number"
                  min="30"
                  max="7200"
                  value={form.timeout_seconds}
                  onChange={(e) =>
                    setForm((f) => ({ ...f, timeout_seconds: Number(e.target.value) || 1800 }))
                  }
                  className="w-full rounded-lg border border-slate-300 px-2.5 py-1.5 text-sm"
                />
              </label>
            </div>

            {/* 绑定 SKILL */}
            <div className="space-y-1.5">
              <div className="text-xs font-medium text-slate-700">
                绑定领域技能（SKILL，已选 {form.bound_skill_ids.length} 项）
              </div>
              {skills.length === 0 ? (
                <div className="text-xs text-slate-400">暂无可绑定技能，可先在「SKILL 技能库」创建。</div>
              ) : (
                <div className="flex flex-wrap gap-2">
                  {skills.map((sk) => {
                    const checked = form.bound_skill_ids.includes(sk.id);
                    return (
                      <label
                        key={sk.id}
                        className={`inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs cursor-pointer ${
                          checked
                            ? "border-blue-300 bg-blue-50 text-blue-800"
                            : "border-slate-200 bg-slate-50 text-slate-700"
                        }`}
                      >
                        <input
                          type="checkbox"
                          checked={checked}
                          onChange={() =>
                            setForm((f) => ({
                              ...f,
                              bound_skill_ids: toggleSelection(f.bound_skill_ids, sk.id),
                            }))
                          }
                        />
                        {sk.name}
                      </label>
                    );
                  })}
                </div>
              )}
            </div>

            {/* 绑定 MCP */}
            <div className="space-y-1.5">
              <div className="text-xs font-medium text-slate-700">
                绑定 MCP 工具服务（已选 {form.bound_mcp_ids.length} 项）
              </div>
              {mcps.length === 0 ? (
                <div className="text-xs text-slate-400">暂无可绑定 MCP 服务，可先在「MCP 服务」添加。</div>
              ) : (
                <div className="flex flex-wrap gap-2">
                  {mcps.map((mcp) => {
                    const checked = form.bound_mcp_ids.includes(mcp.id);
                    return (
                      <label
                        key={mcp.id}
                        className={`inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs cursor-pointer ${
                          checked
                            ? "border-blue-300 bg-blue-50 text-blue-800"
                            : "border-slate-200 bg-slate-50 text-slate-700"
                        }`}
                      >
                        <input
                          type="checkbox"
                          checked={checked}
                          onChange={() =>
                            setForm((f) => ({
                              ...f,
                              bound_mcp_ids: toggleSelection(f.bound_mcp_ids, mcp.id),
                            }))
                          }
                        />
                        {mcp.name}
                      </label>
                    );
                  })}
                </div>
              )}
            </div>

            <div className="flex items-center justify-between pt-2 border-t border-slate-100">
              <label className="inline-flex items-center gap-2 text-xs text-slate-700">
                <input
                  type="checkbox"
                  checked={form.enabled}
                  onChange={(e) => setForm((f) => ({ ...f, enabled: e.target.checked }))}
                />
                启用此 Agent
              </label>
              <button
                type="submit"
                disabled={busy}
                className="rounded-lg bg-blue-600 px-5 py-2 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
              >
                {busy ? "保存中..." : "保存 Agent"}
              </button>
            </div>
          </form>

          {/* 右栏：Studio 在线调试（支持 Dry-Run 预演 & 真实 MCP 工具调用写入 Trace） */}
          <div className="xl:col-span-5 rounded-xl border border-slate-200 bg-white p-5 space-y-4">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <h3 className="text-sm font-semibold text-slate-900 flex items-center gap-1.5">
                <Play className="w-4 h-4 text-blue-600" />
                Studio 调试与真实 MCP 试跑
              </h3>
              <div className="inline-flex rounded-lg bg-slate-100 p-0.5 text-[11px]">
                <button
                  type="button"
                  onClick={() => setStudioRunMode("dry_run")}
                  className={`rounded-md px-2.5 py-1 font-medium transition ${
                    studioRunMode === "dry_run"
                      ? "bg-white text-slate-900 shadow-xs"
                      : "text-slate-600 hover:text-slate-900"
                  }`}
                >
                  Dry-Run 预演
                </button>
                <button
                  type="button"
                  onClick={() => setStudioRunMode("live_mcp")}
                  className={`rounded-md px-2.5 py-1 font-medium transition ${
                    studioRunMode === "live_mcp"
                      ? "bg-blue-600 text-white shadow-xs"
                      : "text-slate-600 hover:text-slate-900"
                  }`}
                >
                  真实 MCP + Trace
                </button>
              </div>
            </div>

            <div
              className={`rounded-lg border p-3 text-xs flex items-start gap-2 ${
                studioRunMode === "live_mcp"
                  ? "border-blue-200 bg-blue-50 text-blue-900"
                  : "border-amber-200 bg-amber-50 text-amber-900"
              }`}
            >
              <ShieldAlert className="w-4 h-4 shrink-0 mt-0.5" />
              <span>
                {studioRunMode === "live_mcp"
                  ? "真实 MCP 模式会向已绑定的 MCP 服务发起 tools/list 与只读 tools/call，写操作按策略挂起等待审批，并全程记录 Span 火焰图。"
                  : "Dry-Run 模式仅预览提示词、长期记忆召回、SKILL 注入与 MCP 安全分级，绝不向外部系统发起写操作。"}
              </span>
            </div>

            <form onSubmit={handleDebugRun} className="space-y-3">
              <label className="block space-y-1 text-xs">
                <span className="font-medium text-slate-700">测试提问</span>
                <textarea
                  required
                  rows={3}
                  id="agent-debug-input"
                  value={debugMessage}
                  onChange={(e) => setDebugMessage(e.target.value)}
                  className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm"
                />
              </label>
              <button
                type="submit"
                disabled={debugBusy || !editingAgentId}
                className={`w-full inline-flex items-center justify-center gap-1.5 rounded-lg px-4 py-2 text-xs font-medium text-white disabled:opacity-50 ${
                  studioRunMode === "live_mcp"
                    ? "bg-blue-600 hover:bg-blue-700"
                    : "bg-slate-900 hover:bg-slate-800"
                }`}
              >
                <Play className="w-3.5 h-3.5" />
                {debugBusy
                  ? studioRunMode === "live_mcp"
                    ? "云端推理与真实 MCP 工具执行中..."
                    : "云端推理与策略预检中..."
                  : editingAgentId
                    ? studioRunMode === "live_mcp"
                      ? "启动真实 MCP 工具运行（记录 Trace）"
                      : "执行沙箱调试"
                    : "请先在左侧保存后再调试"}
              </button>
            </form>

            {liveTraceResult && (
              <div className="space-y-3 pt-2 border-t border-slate-100">
                <div className="flex flex-wrap items-center justify-between gap-2 text-[11px]">
                  <div className="flex flex-wrap items-center gap-2">
                    <span
                      className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 font-medium ${badgeClass(
                        liveTraceResult.run.status === "completed"
                          ? "emerald"
                          : liveTraceResult.run.status === "waiting_approval"
                            ? "amber"
                            : "rose",
                      )}`}
                    >
                      <Wrench className="w-3 h-3" />
                      {liveTraceResult.run.status === "waiting_approval"
                        ? "已挂起等待 MCP 审批"
                        : liveTraceResult.run.status === "completed"
                          ? "真实 MCP 运行完成"
                          : liveTraceResult.run.status}
                    </span>
                    <span className="text-slate-600">
                      MCP 调用 {liveTraceResult.run.tool_call_count} 次 ·{" "}
                      {liveTraceResult.run.token_usage.total_tokens} tok
                    </span>
                  </div>
                  {onInspectTraceRun && (
                    <button
                      type="button"
                      onClick={() => onInspectTraceRun(liveTraceResult.run.id)}
                      className="inline-flex items-center gap-1 rounded-md border border-blue-200 bg-blue-50 px-2.5 py-1 text-[11px] font-medium text-blue-700 hover:bg-blue-100"
                    >
                      <Activity className="w-3 h-3" />
                      查看完整火焰图与审批 →
                    </button>
                  )}
                </div>

                {liveTraceResult.run.final_response && (
                  <div className="rounded-lg border border-slate-200 bg-slate-50 p-3.5 text-xs text-slate-800 whitespace-pre-wrap leading-relaxed">
                    {liveTraceResult.run.final_response}
                  </div>
                )}

                {liveTraceResult.approvals.some((a) => a.status === "pending") && (
                  <div className="rounded-lg border border-amber-200 bg-amber-50 p-3 text-xs text-amber-900">
                    检测到受控高危 MCP 工具调用正在等待审批，请点击上方「查看完整火焰图与审批」完成核对放行或拒绝。
                  </div>
                )}

                <div className="space-y-1">
                  <div className="text-[11px] font-medium text-slate-600">
                    已记录 Span 链路（{liveTraceResult.spans.length} 条）
                  </div>
                  <div className="space-y-1 max-h-44 overflow-y-auto">
                    {liveTraceResult.spans.map((sp) => (
                      <div
                        key={sp.id}
                        className="flex items-center justify-between gap-2 rounded border border-slate-200 px-2.5 py-1 text-[11px]"
                      >
                        <span className="truncate text-slate-700">
                          <span className="font-mono text-[10px] text-slate-400 mr-1.5">
                            [{sp.span_kind}]
                          </span>
                          {sp.name}
                        </span>
                        <span className="shrink-0 font-mono text-slate-500">
                          {sp.duration_ms} ms
                        </span>
                      </div>
                    ))}
                  </div>
                </div>
              </div>
            )}

            {debugResult && (
              <div className="space-y-3 pt-2 border-t border-slate-100">
                <div className="flex flex-wrap items-center gap-2 text-[11px]">
                  <span
                    className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 font-medium ${badgeClass(
                      debugResult.live_model_invoked ? "emerald" : "blue",
                    )}`}
                  >
                    <CheckCircle2 className="w-3 h-3" />
                    {debugResult.live_model_invoked ? "云端模型实调" : "确定性沙箱推演"}
                  </span>
                  <span className="text-slate-600">模型：{debugResult.model_used}</span>
                  <span className="text-slate-500">耗时：{debugResult.latency_ms} ms</span>
                </div>

                <div className="rounded-lg border border-slate-200 bg-slate-50 p-3.5 text-xs text-slate-800 whitespace-pre-wrap leading-relaxed">
                  {debugResult.response_text}
                </div>

                {debugResult.recalled_memories && debugResult.recalled_memories.length > 0 && (
                  <div className="space-y-1">
                    <div className="text-[11px] font-medium text-slate-600">
                      已自动召回长期记忆（&lt;long_term_memory&gt;）
                    </div>
                    <div className="space-y-1">
                      {debugResult.recalled_memories.map((m) => (
                        <div
                          key={m.id}
                          className="flex items-center justify-between gap-2 rounded border border-indigo-200 bg-indigo-50/70 px-2.5 py-1 text-[11px]"
                        >
                          <span className="text-indigo-900 truncate">
                            {m.is_pinned ? "[置顶] " : ""}
                            {m.title}
                          </span>
                          <span className="shrink-0 font-mono text-indigo-700">
                            {m.scope} · {m.final_score.toFixed(2)}
                          </span>
                        </div>
                      ))}
                    </div>
                  </div>
                )}

                {debugResult.matched_skills.length > 0 && (
                  <div className="space-y-1">
                    <div className="text-[11px] font-medium text-slate-600">已挂载 SKILL 规范</div>
                    <div className="flex flex-wrap gap-1.5">
                      {debugResult.matched_skills.map((s) => (
                        <span
                          key={s}
                          className="rounded-md bg-blue-50 border border-blue-200 px-2 py-0.5 text-[11px] text-blue-800"
                        >
                          {s}
                        </span>
                      ))}
                    </div>
                  </div>
                )}

                {debugResult.tool_policy_preview.length > 0 && (
                  <div className="space-y-1.5">
                    <div className="text-[11px] font-medium text-slate-600">
                      MCP 工具安全策略预检
                    </div>
                    <div className="space-y-1">
                      {debugResult.tool_policy_preview.map((tp) => {
                        const meta = POLICY_LABELS[tp.policy] ?? {
                          label: tp.policy,
                          tone: "neutral" as const,
                        };
                        return (
                          <div
                            key={`${tp.mcp_name}:${tp.tool_name}`}
                            className="flex items-center justify-between gap-2 rounded border border-slate-200 px-2.5 py-1.5 text-[11px]"
                          >
                            <span className="font-mono text-slate-700 truncate">
                              {tp.mcp_name} / {tp.tool_name}
                            </span>
                            <span
                              className={`shrink-0 rounded-full border px-2 py-0.5 font-medium ${badgeClass(meta.tone)}`}
                            >
                              {meta.label}
                            </span>
                          </div>
                        );
                      })}
                    </div>
                  </div>
                )}
              </div>
            )}
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div>
          <h2 className="text-xl font-semibold text-slate-900 flex items-center gap-2">
            <Sparkles className="w-5 h-5 text-blue-600" />
            Agent 智能体中心
          </h2>
          <p className="text-sm text-slate-500 mt-1">
            统一管理项目内各领域云端智能体，按需绑定 SKILL 知识规范与受控 MCP 工具，并在 Studio 中执行只读沙箱调试。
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
            刷新
          </button>
          <button
            type="button"
            onClick={openNewStudio}
            className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-2 text-xs font-medium text-white hover:bg-blue-700"
          >
            <Plus className="w-3.5 h-3.5" />
            新建 Agent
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

      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            onClick={() => setCatFilter("all")}
            className={`rounded-md px-2.5 py-1 text-xs font-medium ${
              catFilter === "all"
                ? "bg-blue-50 text-blue-700 border border-blue-200"
                : "text-slate-600 hover:bg-slate-100 border border-transparent"
            }`}
          >
            全部领域
          </button>
          {Object.entries(CATEGORY_LABELS).map(([k, label]) => (
            <button
              key={k}
              type="button"
              onClick={() => setCatFilter(k)}
              className={`rounded-md px-2.5 py-1 text-xs font-medium ${
                catFilter === k
                  ? "bg-blue-50 text-blue-700 border border-blue-200"
                  : "text-slate-600 hover:bg-slate-100 border border-transparent"
              }`}
            >
              {label}
            </button>
          ))}
        </div>
        <div className="relative w-64">
          <Search className="w-3.5 h-3.5 text-slate-400 absolute left-3 top-1/2 -translate-y-1/2" />
          <input
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            placeholder="搜索智能体名称或模型..."
            className="w-full rounded-lg border border-slate-200 bg-white pl-8 pr-3 py-1.5 text-xs"
          />
        </div>
      </div>

      {loading ? (
        <div className="rounded-xl border border-slate-200 bg-white p-10 text-center text-xs text-slate-500">
          正在加载 Agent 列表...
        </div>
      ) : filteredAgents.length === 0 ? (
        <div className="rounded-xl border border-slate-200 bg-white p-10 text-center space-y-2">
          <div className="text-sm font-medium text-slate-700">当前暂无可见 Agent</div>
          <p className="text-xs text-slate-500">
            点击右上角「新建 Agent」进入 Studio 编排您的首个专属或项目级云端智能体。
          </p>
        </div>
      ) : (
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
          {filteredAgents.map((agent) => (
            <div
              key={agent.id}
              className="rounded-xl border border-slate-200 bg-white p-5 flex flex-col justify-between gap-4 hover:border-slate-300 transition"
            >
              <div className="space-y-2">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <h3 className="text-sm font-semibold text-slate-900">{agent.name}</h3>
                    <span
                      className={`inline-flex items-center rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass("blue")}`}
                    >
                      {CATEGORY_LABELS[agent.category] ?? agent.category}
                    </span>
                    <span
                      className={`inline-flex items-center rounded-full border px-2 py-0.5 text-[11px] ${badgeClass(
                        agent.visibility_scope === "project" ? "emerald" : "neutral",
                      )}`}
                    >
                      {agent.visibility_scope === "project" ? "项目共享" : "仅本人私用"}
                    </span>
                  </div>
                  <span className="text-[11px] text-slate-400">v{agent.version}</span>
                </div>
                <p className="text-xs text-slate-600 line-clamp-2">
                  {agent.description || "暂无简要说明"}
                </p>
                <div className="flex flex-wrap gap-3 text-[11px] text-slate-500 pt-1">
                  <span>模型：{agent.primary_model_label}</span>
                  <span>技能：{agent.bound_skill_ids.length}</span>
                  <span>MCP：{agent.bound_mcp_ids.length}</span>
                  <span>更新于 {formatDateTime(agent.updated_at)}</span>
                </div>
              </div>

              <div className="flex flex-wrap items-center justify-between gap-2 pt-3 border-t border-slate-100">
                <div className="flex flex-wrap items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() => openEditStudio(agent)}
                    className="inline-flex items-center gap-1.5 rounded-lg bg-blue-50 border border-blue-200 px-3 py-1.5 text-xs font-medium text-blue-700 hover:bg-blue-100"
                  >
                    <Sliders className="w-3.5 h-3.5" />
                    编排与沙箱调试
                  </button>
                  <button
                    type="button"
                    onClick={() => setDriveAgentId(agent.id)}
                    className="inline-flex items-center gap-1.5 rounded-lg bg-emerald-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-emerald-700"
                  >
                    <Smartphone className="w-3.5 h-3.5" />
                    驱动真机 / PC 测试
                  </button>
                </div>
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => void handleClone(agent)}
                    className="inline-flex items-center gap-1 rounded-md border border-slate-200 px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
                  >
                    <Copy className="w-3.5 h-3.5" />
                    克隆
                  </button>
                  {!agent.is_builtin && (
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void handleDelete(agent)}
                      className="inline-flex items-center gap-1 rounded-md border border-rose-200 px-2.5 py-1.5 text-xs text-rose-700 hover:bg-rose-50"
                    >
                      <Trash2 className="w-3.5 h-3.5" />
                      删除
                    </button>
                  )}
                </div>
              </div>
            </div>
          ))}
        </div>
      )}

      {driveAgentId && (
        <DeviceAgentDrawer
          api={api}
          projectId={projectId}
          preselectedAgentId={driveAgentId}
          onClose={() => setDriveAgentId(null)}
        />
      )}
    </div>
  );
}
