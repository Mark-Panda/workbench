import { useMemo, useState, type FormEvent } from "react";
import {
  Plus,
  RefreshCw,
  Copy,
  Trash2,
  Sliders,
  ArrowLeft,
  Search,
  Bot,
  MessageSquare,
  Power,
  AlertTriangle,
} from "lucide-react";
import { CategoryAvatar } from "../../components/CategoryAvatar";
import { ConfirmDialog } from "../../components/ConfirmDialog";
import { useToast } from "../../components/ToastContext";
import {
  agentCategoryLabels,
  badgeClass,
  formatDateTime,
  formatError,
} from "../../lib/labels";
import type {
  AgentItem,
  FeishuBotItem,
  LlmModelItem,
  McpServerItem,
  SkillItem,
  UpsertAgentPayload,
} from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";

interface AgentsFeatureProps {
  agents: AgentItem[];
  skills: SkillItem[];
  mcps: McpServerItem[];
  models: LlmModelItem[];
  feishuBots: FeishuBotItem[];
  onRefreshGlobal: () => Promise<void>;
  onOpenAgentChat: (agentId: string) => void;
}

function emptyAgentForm(): UpsertAgentPayload {
  return {
    name: "",
    category: "general",
    description: "",
    system_prompt:
      "你是本地桌面工作台智能体。请严格基于真实工具返回结果给出清晰、可执行的中文结论。",
    model_id: null,
    temperature: 0.2,
    max_steps: 16,
    bound_skill_ids: [],
    bound_mcp_ids: [],
    feishu_bot_id: null,
    enabled: true,
  };
}

export function AgentsFeature({
  agents,
  skills,
  mcps,
  models,
  feishuBots,
  onRefreshGlobal,
  onOpenAgentChat,
}: AgentsFeatureProps) {
  const adapter = usePlatformAdapter();
  const { pushToast } = useToast();
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);
  const [catFilter, setCatFilter] = useState("all");
  const [searchQuery, setSearchQuery] = useState("");
  const [confirmDeleteAgent, setConfirmDeleteAgent] = useState<AgentItem | null>(null);

  const [studioOpen, setStudioOpen] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [form, setForm] = useState<UpsertAgentPayload>(emptyAgentForm);

  const activeByCategory = useMemo(() => {
    const map = new Map<string, AgentItem>();
    for (const a of agents) {
      if (a.enabled) {
        map.set(a.category, a);
      }
    }
    return map;
  }, [agents]);

  const conflictingActiveInCategory = useMemo(() => {
    const active = activeByCategory.get(form.category);
    if (!active || active.id === editingId) return null;
    return active;
  }, [activeByCategory, form.category, editingId]);

  const filteredAgents = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return agents.filter((a) => {
      if (catFilter !== "all" && a.category !== catFilter) return false;
      if (!q) return true;
      return (
        a.name.toLowerCase().includes(q) ||
        a.description.toLowerCase().includes(q) ||
        (a.feishu_bot_name ?? "").toLowerCase().includes(q)
      );
    });
  }, [agents, catFilter, searchQuery]);

  function openNew() {
    setEditingId(null);
    setForm(emptyAgentForm());
    setFeedback(null);
    setStudioOpen(true);
  }

  function openEdit(ag: AgentItem) {
    setEditingId(ag.id);
    setForm({
      name: ag.name,
      category: ag.category,
      description: ag.description,
      system_prompt: ag.system_prompt,
      model_id: ag.model_id,
      temperature: ag.temperature,
      max_steps: ag.max_steps,
      bound_skill_ids: [...ag.bound_skill_ids],
      bound_mcp_ids: [...ag.bound_mcp_ids],
      feishu_bot_id: ag.feishu_bot_id,
      enabled: ag.enabled,
    });
    setFeedback(null);
    setStudioOpen(true);
  }

  function toggleId(list: string[], id: string): string[] {
    return list.includes(id) ? list.filter((x) => x !== id) : [...list, id];
  }

  async function handleSave(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setFeedback(null);
    try {
      const payload: UpsertAgentPayload = {
        ...form,
        name: form.name.trim(),
        description: form.description.trim(),
        model_id: form.model_id || null,
        feishu_bot_id: form.feishu_bot_id || null,
      };
      const replacedAgent = payload.enabled ? conflictingActiveInCategory : null;
      const saved = editingId
        ? await adapter.agents.update(editingId, payload)
        : await adapter.agents.create(payload);
      setEditingId(saved.id);
      const replacedNote = replacedAgent
        ? `，已自动停用同类型原生效的「${replacedAgent.name}」`
        : "";
      const botNote = saved.feishu_bot_name
        ? `，并绑定飞书机器人「${saved.feishu_bot_name}」`
        : "";
      const msg = `已保存 Agent「${saved.name}」${botNote}${replacedNote}。`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
      await onRefreshGlobal();
      setStudioOpen(false);
    } catch (err) {
      const msg = formatError(err, "保存 Agent 失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusy(false);
    }
  }

  async function handleToggleEnabled(ag: AgentItem) {
    setBusy(true);
    setFeedback(null);
    const nextEnabled = !ag.enabled;
    const prevActive = nextEnabled
      ? agents.find((a) => a.enabled && a.category === ag.category && a.id !== ag.id) ?? null
      : null;
    try {
      await adapter.agents.setEnabled(ag.id, nextEnabled);
      const catLabel = agentCategoryLabels[ag.category] ?? ag.category;
      const msg = nextEnabled
        ? prevActive
          ? `已将「${ag.name}」设为「${catLabel}」唯一生效 Agent，并自动停用「${prevActive.name}」。`
          : `已启用「${ag.name}」（当前为「${catLabel}」唯一生效 Agent）。`
        : `已停用 Agent「${ag.name}」。`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
      await onRefreshGlobal();
    } catch (err) {
      const msg = formatError(err, nextEnabled ? "启用 Agent 失败" : "停用 Agent 失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusy(false);
    }
  }

  async function handleClone(ag: AgentItem) {
    setBusy(true);
    setFeedback(null);
    try {
      const cloned = await adapter.agents.clone(ag.id);
      const msg = `已克隆生成「${cloned.name}」（默认已停用且未继承飞书绑定，可修改后点击“设为生效”）。`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
      await onRefreshGlobal();
    } catch (err) {
      const msg = formatError(err, "克隆 Agent 失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusy(false);
    }
  }

  async function handleDelete(ag: AgentItem) {
    setBusy(true);
    setFeedback(null);
    try {
      await adapter.agents.delete(ag.id);
      const msg = `已删除 Agent「${ag.name}」。`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
      setConfirmDeleteAgent(null);
      await onRefreshGlobal();
    } catch (err) {
      const msg = formatError(err, "删除 Agent 失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusy(false);
    }
  }

  if (studioOpen) {
    return (
      <div className="space-y-5 max-w-4xl">
        <div className="flex items-center justify-between">
          <button
            type="button"
            onClick={() => setStudioOpen(false)}
            className="inline-flex items-center gap-1.5 text-sm text-slate-600 hover:text-slate-900"
          >
            <ArrowLeft className="w-4 h-4" />
            返回 Agent 列表
          </button>
          <h2 className="text-lg font-semibold text-slate-900">
            {editingId ? "编辑 Agent 配置" : "新建功能 Agent"}
          </h2>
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

        <form
          onSubmit={(e) => void handleSave(e)}
          className="rounded-xl border border-slate-200 bg-white p-6 space-y-5 shadow-2xs"
        >
          <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">Agent 名称 *</span>
              <input
                required
                value={form.name}
                onChange={(e) => setForm({ ...form, name: e.target.value })}
                placeholder="例如：移动端回归测试专家"
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm"
              />
            </label>

            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">功能角色分类 *</span>
              <select
                value={form.category}
                onChange={(e) => setForm({ ...form, category: e.target.value })}
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm bg-white"
              >
                {Object.entries(agentCategoryLabels).map(([val, label]) => (
                  <option key={val} value={val}>
                    {label}
                  </option>
                ))}
              </select>
            </label>

            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">绑定大模型</span>
              <select
                value={form.model_id ?? ""}
                onChange={(e) => setForm({ ...form, model_id: e.target.value || null })}
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm bg-white"
              >
                <option value="">沿用全局默认模型</option>
                {models.map((m) => (
                  <option key={m.id} value={m.id}>
                    {m.name} ({m.model_name})
                  </option>
                ))}
              </select>
            </label>

            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">
                绑定飞书机器人（1 对 1 唯一绑定）
              </span>
              <select
                value={form.feishu_bot_id ?? ""}
                onChange={(e) => setForm({ ...form, feishu_bot_id: e.target.value || null })}
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm bg-white"
              >
                <option value="">不绑定飞书机器人</option>
                {feishuBots.map((bot) => {
                  const occupiedByOther =
                    Boolean(bot.bound_agent_id) && bot.bound_agent_id !== editingId;
                  return (
                    <option key={bot.id} value={bot.id} disabled={occupiedByOther}>
                      {bot.name} ({bot.app_id})
                      {occupiedByOther ? ` [已被「${bot.bound_agent_name}」绑定]` : ""}
                    </option>
                  );
                })}
              </select>
            </label>
          </div>

          <label className="block space-y-1">
            <span className="text-xs font-medium text-slate-700">简介说明</span>
            <input
              value={form.description}
              onChange={(e) => setForm({ ...form, description: e.target.value })}
              placeholder="简要描述该 Agent 负责的核心任务"
              className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm"
            />
          </label>

          <label className="block space-y-1">
            <span className="text-xs font-medium text-slate-700">System Prompt 系统提示词 *</span>
            <textarea
              required
              rows={5}
              value={form.system_prompt}
              onChange={(e) => setForm({ ...form, system_prompt: e.target.value })}
              className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm font-mono"
            />
          </label>

          <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
            <div className="space-y-2">
              <div className="text-xs font-medium text-slate-700">
                绑定 SKILL 技能规范（已选 {form.bound_skill_ids.length}）
              </div>
              <div className="max-h-40 overflow-y-auto rounded-lg border border-slate-200 p-2.5 space-y-1.5">
                {skills.length === 0 ? (
                  <div className="text-xs text-slate-400">暂无 SKILL，请先在 SKILL 管理创建</div>
                ) : (
                  skills.map((sk) => (
                    <label
                      key={sk.id}
                      className="flex items-center gap-2 text-xs text-slate-700 cursor-pointer"
                    >
                      <input
                        type="checkbox"
                        checked={form.bound_skill_ids.includes(sk.id)}
                        onChange={() =>
                          setForm({
                            ...form,
                            bound_skill_ids: toggleId(form.bound_skill_ids, sk.id),
                          })
                        }
                      />
                      <span className="font-medium">{sk.name}</span>
                    </label>
                  ))
                )}
              </div>
            </div>

            <div className="space-y-2">
              <div className="text-xs font-medium text-slate-700">
                绑定 MCP 服务工具（已选 {form.bound_mcp_ids.length}）
              </div>
              <div className="max-h-40 overflow-y-auto rounded-lg border border-slate-200 p-2.5 space-y-1.5">
                {mcps.length === 0 ? (
                  <div className="text-xs text-slate-400">暂无 MCP 服务，请先在 MCP 管理添加</div>
                ) : (
                  mcps.map((srv) => (
                    <label
                      key={srv.id}
                      className="flex items-center gap-2 text-xs text-slate-700 cursor-pointer"
                    >
                      <input
                        type="checkbox"
                        checked={form.bound_mcp_ids.includes(srv.id)}
                        onChange={() =>
                          setForm({
                            ...form,
                            bound_mcp_ids: toggleId(form.bound_mcp_ids, srv.id),
                          })
                        }
                      />
                      <span className="font-medium">{srv.name}</span>
                      <span className="text-slate-400">({srv.discovered_tools.length} 工具)</span>
                    </label>
                  ))
                )}
              </div>
            </div>
          </div>

          <div className="grid grid-cols-1 md:grid-cols-3 gap-4 items-center">
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">
                Temperature ({form.temperature.toFixed(2)})
              </span>
              <input
                type="number"
                step="0.05"
                min="0"
                max="2"
                value={form.temperature}
                onChange={(e) =>
                  setForm({ ...form, temperature: Number(e.target.value) || 0.2 })
                }
                className="w-full rounded-lg border border-slate-200 px-3 py-1.5 text-sm"
              />
            </label>
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">最大工具调用步数</span>
              <input
                type="number"
                min="1"
                max="60"
                value={form.max_steps}
                onChange={(e) => setForm({ ...form, max_steps: Number(e.target.value) || 16 })}
                className="w-full rounded-lg border border-slate-200 px-3 py-1.5 text-sm"
              />
            </label>
            <label className="inline-flex items-center gap-2 text-sm text-slate-700 pt-4">
              <input
                type="checkbox"
                checked={form.enabled}
                onChange={(e) => setForm({ ...form, enabled: e.target.checked })}
              />
              设为该类型生效 Agent
            </label>
          </div>

          {form.enabled && conflictingActiveInCategory && (
            <div className="rounded-xl border border-amber-200 bg-amber-50 px-3.5 py-2.5 text-xs text-amber-800 flex items-start gap-2">
              <AlertTriangle className="w-4 h-4 text-amber-600 shrink-0 mt-0.5" />
              <span>
                每种类型的 Agent 只能有 1 个处于生效状态。「
                {agentCategoryLabels[form.category] ?? form.category}」类型当前生效的是「
                <strong>{conflictingActiveInCategory.name}</strong>
                」，保存启用后将自动停用它；如需保留原生效项，请取消勾选“设为该类型生效 Agent”。
              </span>
            </div>
          )}

          <div className="flex justify-end gap-2 pt-2 border-t border-slate-100">
            <button
              type="button"
              onClick={() => setStudioOpen(false)}
              className="rounded-lg border border-slate-200 px-4 py-2 text-sm text-slate-700 hover:bg-slate-50"
            >
              取消
            </button>
            <button
              type="submit"
              disabled={busy}
              className="rounded-lg bg-blue-600 px-4 py-2 text-sm font-medium text-white hover:bg-blue-700 disabled:opacity-50"
            >
              {busy ? "保存中..." : "保存 Agent"}
            </button>
          </div>
        </form>
      </div>
    );
  }

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-xl font-semibold text-slate-900">Agent 管理</h2>
          <p className="text-sm text-slate-500 mt-0.5">
            每种功能类型同一时刻仅允许 1 个 Agent 生效，切换启用同类型 Agent 时将自动停用原生效项。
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
            新建 Agent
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

      <div className="flex flex-wrap items-center gap-3">
        <div className="relative flex-1 min-w-[220px] max-w-sm">
          <Search className="w-4 h-4 text-slate-400 absolute left-3 top-2.5" />
          <input
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            placeholder="搜索 Agent 名称、描述或飞书机器人..."
            className="w-full rounded-lg border border-slate-200 bg-white pl-9 pr-3 py-2 text-sm"
          />
        </div>
        <div className="flex items-center gap-1.5 flex-wrap">
          {["all", ...Object.keys(agentCategoryLabels)].map((cat) => {
            const hasActive = cat !== "all" && activeByCategory.has(cat);
            return (
              <button
                key={cat}
                type="button"
                onClick={() => setCatFilter(cat)}
                className={`inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium ${
                  catFilter === cat
                    ? "bg-blue-600 text-white border-blue-600"
                    : "bg-white text-slate-600 border-slate-200 hover:bg-slate-50"
                }`}
              >
                {hasActive && (
                  <span
                    className={`w-1.5 h-1.5 rounded-full ${
                      catFilter === cat ? "bg-emerald-300" : "bg-emerald-500"
                    }`}
                  />
                )}
                {cat === "all" ? "全部" : agentCategoryLabels[cat]}
              </button>
            );
          })}
        </div>
      </div>

      <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
        {filteredAgents.map((ag) => (
          <div
            key={ag.id}
            className={`rounded-2xl border p-5 flex flex-col justify-between gap-4 shadow-2xs transition ${
              ag.enabled
                ? "border-emerald-200/90 bg-white hover:border-blue-300"
                : "border-slate-200/80 bg-slate-50/70 opacity-85 hover:opacity-100 hover:border-slate-300"
            }`}
          >
            <div className="space-y-2.5">
              <div className="flex items-start justify-between gap-2">
                <div className="flex items-center gap-2.5 flex-wrap">
                  <CategoryAvatar category={ag.category} size="md" />
                  <h3 className="text-base font-semibold text-slate-900">{ag.name}</h3>
                  <span
                    className={`rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass("blue")}`}
                  >
                    {agentCategoryLabels[ag.category] ?? ag.category}
                  </span>
                  {ag.enabled ? (
                    <span
                      className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass("emerald")}`}
                    >
                      <span className="w-1.5 h-1.5 rounded-full bg-emerald-500" />
                      生效中
                    </span>
                  ) : (
                    <span
                      className={`rounded-full border px-2 py-0.5 text-[11px] ${badgeClass("neutral")}`}
                    >
                      已停用
                    </span>
                  )}
                </div>
                <span className="text-[11px] text-slate-400 shrink-0">
                  {formatDateTime(ag.updated_at)}
                </span>
              </div>

              <p className="text-xs text-slate-600 leading-relaxed">
                {ag.description || "未填写简介"}
              </p>

              <div className="flex flex-wrap gap-2 text-[11px]">
                <span className={`rounded-md border px-2 py-0.5 ${badgeClass("neutral")}`}>
                  模型：{ag.model_label}
                </span>
                <span className={`rounded-md border px-2 py-0.5 ${badgeClass("neutral")}`}>
                  SKILL：{ag.bound_skill_ids.length}
                </span>
                <span className={`rounded-md border px-2 py-0.5 ${badgeClass("neutral")}`}>
                  MCP：{ag.bound_mcp_ids.length}
                </span>
                {ag.feishu_bot_name ? (
                  <span
                    className={`inline-flex items-center gap-1 rounded-md border px-2 py-0.5 ${badgeClass("emerald")}`}
                  >
                    <Bot className="w-3 h-3" />
                    飞书：{ag.feishu_bot_name}
                  </span>
                ) : (
                  <span className={`rounded-md border px-2 py-0.5 ${badgeClass("neutral")}`}>
                    未绑定飞书机器人
                  </span>
                )}
              </div>
            </div>

            <div className="flex flex-wrap items-center justify-between gap-2 pt-3 border-t border-slate-100">
              <div className="flex items-center gap-1.5">
                {ag.enabled ? (
                  <>
                    <button
                      type="button"
                      onClick={() => onOpenAgentChat(ag.id)}
                      className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700"
                    >
                      <MessageSquare className="w-3.5 h-3.5" />
                      立即对话
                    </button>
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void handleToggleEnabled(ag)}
                      className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs text-slate-600 hover:bg-slate-50 disabled:opacity-50"
                    >
                      <Power className="w-3.5 h-3.5" />
                      停用
                    </button>
                  </>
                ) : (
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => void handleToggleEnabled(ag)}
                    className="inline-flex items-center gap-1.5 rounded-lg bg-emerald-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-emerald-700 disabled:opacity-50"
                  >
                    <Power className="w-3.5 h-3.5" />
                    设为生效
                  </button>
                )}
              </div>
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  onClick={() => openEdit(ag)}
                  className="inline-flex items-center gap-1 rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
                >
                  <Sliders className="w-3.5 h-3.5" />
                  配置
                </button>
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => void handleClone(ag)}
                  className="inline-flex items-center gap-1 rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
                >
                  <Copy className="w-3.5 h-3.5" />
                  克隆
                </button>
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => setConfirmDeleteAgent(ag)}
                  className="inline-flex items-center gap-1 rounded-lg border border-rose-200 px-2.5 py-1.5 text-xs text-rose-600 hover:bg-rose-50"
                >
                  <Trash2 className="w-3.5 h-3.5" />
                  删除
                </button>
              </div>
            </div>
          </div>
        ))}
      </div>

      <ConfirmDialog
        open={confirmDeleteAgent !== null}
        title={`删除 Agent「${confirmDeleteAgent?.name ?? ""}」？`}
        description="删除后将同时清理该 Agent 的本地聊天记录，已绑定的飞书机器人会自动释放为空闲状态。"
        busy={busy}
        onCancel={() => setConfirmDeleteAgent(null)}
        onConfirm={() => confirmDeleteAgent && void handleDelete(confirmDeleteAgent)}
      />
    </div>
  );
}
