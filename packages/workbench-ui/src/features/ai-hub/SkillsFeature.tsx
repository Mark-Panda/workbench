import { useCallback, useEffect, useMemo, useState, type FormEvent } from "react";
import { BookOpen, Plus, RefreshCw, Pencil, Trash2, Search } from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import { badgeClass, formatDateTime } from "../../lib/labels";
import type { SkillItem, UpsertSkillPayload } from "../../lib/types";

interface SkillsFeatureProps {
  api: WorkbenchApiClient;
  projectId: string;
}

const SKILL_CATEGORIES: Record<string, string> = {
  test: "测试 SOP",
  ops: "运维排障",
  dev: "开发规范",
  prd: "需求验收",
  general: "通用方法",
};

function emptySkill(): UpsertSkillPayload {
  return {
    name: "",
    category: "test",
    description: "",
    content_md: "# 技能执行规范\n\n1. 先收集只读上下文证据。\n2. 输出结论必须关联明确依据。\n",
    visibility_scope: "private",
    required_mcps: [],
    enabled: true,
  };
}

export function SkillsFeature({ api, projectId }: SkillsFeatureProps) {
  const [skills, setSkills] = useState<SkillItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);

  const [catFilter, setCatFilter] = useState("all");
  const [searchQuery, setSearchQuery] = useState("");

  const [editorOpen, setEditorOpen] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [form, setForm] = useState<UpsertSkillPayload>(emptySkill);
  const [requiredMcpsInput, setRequiredMcpsInput] = useState("");

  const loadSkills = useCallback(
    async (signal?: AbortSignal) => {
      setLoading(true);
      try {
        const items = await api.listSkills(projectId, signal);
        if (!signal?.aborted) {
          setSkills(items);
        }
      } catch (err) {
        if (!signal?.aborted) {
          setFeedback({
            kind: "err",
            text: err instanceof ApiClientError ? err.message : "加载 SKILL 技能库失败",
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
    void loadSkills(controller.signal);
    return () => controller.abort();
  }, [loadSkills]);

  const filtered = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return skills.filter((sk) => {
      if (catFilter !== "all" && sk.category !== catFilter) {
        return false;
      }
      if (!q) {
        return true;
      }
      return (
        sk.name.toLowerCase().includes(q) ||
        sk.description.toLowerCase().includes(q) ||
        sk.content_md.toLowerCase().includes(q)
      );
    });
  }, [skills, catFilter, searchQuery]);

  function openNew() {
    setEditingId(null);
    setForm(emptySkill());
    setRequiredMcpsInput("");
    setEditorOpen(true);
  }

  function openEdit(sk: SkillItem) {
    setEditingId(sk.id);
    setForm({
      name: sk.name,
      category: sk.category,
      description: sk.description,
      content_md: sk.content_md,
      visibility_scope: sk.visibility_scope === "project" ? "project" : "private",
      required_mcps: [...sk.required_mcps],
      enabled: sk.enabled,
    });
    setRequiredMcpsInput(sk.required_mcps.join(", "));
    setEditorOpen(true);
  }

  async function handleSave(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setFeedback(null);
    try {
      const payload: UpsertSkillPayload = {
        ...form,
        name: form.name.trim(),
        description: form.description.trim(),
        required_mcps: requiredMcpsInput
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean),
      };
      const saved = editingId
        ? await api.updateSkill(projectId, editingId, payload)
        : await api.createSkill(projectId, payload);
      setEditorOpen(false);
      setEditingId(null);
      setFeedback({ kind: "ok", text: `已保存技能「${saved.name}」（v${saved.version}）。` });
      await loadSkills();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "保存 SKILL 失败",
      });
    } finally {
      setBusy(false);
    }
  }

  async function handleDelete(sk: SkillItem) {
    setBusy(true);
    setFeedback(null);
    try {
      await api.deleteSkill(projectId, sk.id);
      setFeedback({ kind: "ok", text: `已删除技能「${sk.name}」。` });
      await loadSkills();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "删除 SKILL 失败",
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
            <BookOpen className="w-5 h-5 text-blue-600" />
            SKILL 技能知识库
          </h2>
          <p className="text-sm text-slate-500 mt-1">
            将团队的标准测试 SOP、排障流程与研发规范沉淀为版本化 Markdown 技能卡片，按需挂载到云端 Agent。
          </p>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => void loadSkills()}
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
            新建 SKILL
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
          <div className="flex items-center justify-between">
            <h3 className="text-sm font-semibold text-slate-900">
              {editingId ? "编辑 SKILL 技能规范" : "新建 SKILL 技能规范"}
            </h3>
            <button
              type="button"
              onClick={() => setEditorOpen(false)}
              className="text-xs text-slate-500 hover:text-slate-800"
            >
              取消
            </button>
          </div>
          <div className="grid grid-cols-1 md:grid-cols-3 gap-4 text-xs">
            <label className="space-y-1">
              <span className="font-medium text-slate-700">技能名称</span>
              <input
                required
                id="skill-name-input"
                value={form.name}
                onChange={(e) => setForm((f) => ({ ...f, name: e.target.value }))}
                placeholder="例如：网关 502 快速定位指南"
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm"
              />
            </label>
            <label className="space-y-1">
              <span className="font-medium text-slate-700">分类</span>
              <select
                value={form.category}
                onChange={(e) => setForm((f) => ({ ...f, category: e.target.value }))}
                className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
              >
                {Object.entries(SKILL_CATEGORIES).map(([k, label]) => (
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
                <option value="private">仅本人私用（默认）</option>
                <option value="project">项目共享</option>
              </select>
            </label>
          </div>
          <div className="grid grid-cols-1 md:grid-cols-2 gap-4 text-xs">
            <label className="space-y-1">
              <span className="font-medium text-slate-700">摘要说明</span>
              <input
                value={form.description}
                onChange={(e) => setForm((f) => ({ ...f, description: e.target.value }))}
                placeholder="简述触发条件与适用场景"
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm"
              />
            </label>
            <label className="space-y-1">
              <span className="font-medium text-slate-700">建议配套 MCP（逗号分隔，可选）</span>
              <input
                value={requiredMcpsInput}
                onChange={(e) => setRequiredMcpsInput(e.target.value)}
                placeholder="例如：k8s-readonly, grafana-metrics"
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm"
              />
            </label>
          </div>
          <label className="block space-y-1 text-xs">
            <span className="font-medium text-slate-700">SKILL.md 正文（Markdown）</span>
            <textarea
              required
              rows={7}
              id="skill-content-input"
              value={form.content_md}
              onChange={(e) => setForm((f) => ({ ...f, content_md: e.target.value }))}
              className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm font-mono"
            />
          </label>
          <div className="flex items-center justify-between">
            <label className="inline-flex items-center gap-2 text-xs text-slate-700">
              <input
                type="checkbox"
                checked={form.enabled}
                onChange={(e) => setForm((f) => ({ ...f, enabled: e.target.checked }))}
              />
              启用技能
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
                {busy ? "保存中..." : "保存 SKILL"}
              </button>
            </div>
          </div>
        </form>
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
            全部分类
          </button>
          {Object.entries(SKILL_CATEGORIES).map(([k, label]) => (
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
            placeholder="搜索技能标题或正文..."
            className="w-full rounded-lg border border-slate-200 bg-white pl-8 pr-3 py-1.5 text-xs"
          />
        </div>
      </div>

      {loading ? (
        <div className="rounded-xl border border-slate-200 bg-white p-10 text-center text-xs text-slate-500">
          正在加载 SKILL 技能库...
        </div>
      ) : filtered.length === 0 ? (
        <div className="rounded-xl border border-slate-200 bg-white p-10 text-center space-y-2">
          <div className="text-sm font-medium text-slate-700">暂无 SKILL 技能</div>
          <p className="text-xs text-slate-500">点击右上角「新建 SKILL」创建第一条团队可复用规范。</p>
        </div>
      ) : (
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
          {filtered.map((sk) => (
            <div
              key={sk.id}
              className="rounded-xl border border-slate-200 bg-white p-5 flex flex-col justify-between gap-3"
            >
              <div className="space-y-2">
                <div className="flex items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <h3 className="text-sm font-semibold text-slate-900">{sk.name}</h3>
                    <span
                      className={`inline-flex items-center rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass("blue")}`}
                    >
                      {SKILL_CATEGORIES[sk.category] ?? sk.category}
                    </span>
                    <span
                      className={`inline-flex items-center rounded-full border px-2 py-0.5 text-[11px] ${badgeClass(
                        sk.visibility_scope === "project" ? "emerald" : "neutral",
                      )}`}
                    >
                      {sk.visibility_scope === "project" ? "项目共享" : "仅本人私用"}
                    </span>
                  </div>
                  <span className="text-[11px] text-slate-400">v{sk.version}</span>
                </div>
                <p className="text-xs text-slate-600">{sk.description || "无摘要说明"}</p>
                <pre className="rounded-lg bg-slate-50 border border-slate-100 p-2.5 text-[11px] text-slate-700 overflow-x-auto max-h-28 whitespace-pre-wrap">
                  {sk.content_md}
                </pre>
              </div>
              <div className="flex items-center justify-between pt-2 border-t border-slate-100 text-[11px] text-slate-500">
                <span>更新于 {formatDateTime(sk.updated_at)}</span>
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() => openEdit(sk)}
                    className="inline-flex items-center gap-1 rounded-md border border-slate-200 px-2.5 py-1 text-xs text-slate-700 hover:bg-slate-50"
                  >
                    <Pencil className="w-3 h-3" />
                    编辑
                  </button>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => void handleDelete(sk)}
                    className="inline-flex items-center gap-1 rounded-md border border-rose-200 px-2.5 py-1 text-xs text-rose-700 hover:bg-rose-50"
                  >
                    <Trash2 className="w-3 h-3" />
                    删除
                  </button>
                </div>
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
