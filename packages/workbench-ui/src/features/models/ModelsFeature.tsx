import { useMemo, useState, type FormEvent } from "react";
import {
  Cpu,
  Plus,
  RefreshCw,
  Pencil,
  Trash2,
  Star,
  Activity,
  CheckCircle2,
  AlertTriangle,
  Eye,
  Download,
  Search,
  Sparkles,
  BarChart3,
  Loader2,
} from "lucide-react";
import { ConfirmDialog } from "../../components/ConfirmDialog";
import { SlideOverDrawer } from "../../components/SlideOverDrawer";
import { useToast } from "../../components/ToastContext";
import {
  badgeClass,
  formatDateTime,
  formatError,
  modelCapabilityLabels,
  providerLabels,
} from "../../lib/labels";
import type {
  DiscoveredModelItem,
  LlmModelItem,
  ModelCapability,
  ModelProbeResult,
  UpsertLlmModelPayload,
} from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";
import { ModelBenchmarkPanel } from "./ModelBenchmarkPanel";

interface ModelsFeatureProps {
  models: LlmModelItem[];
  onRefreshGlobal: () => Promise<void>;
}

const DEFAULT_BASE_URLS: Record<string, string> = {
  openai_compatible: "https://api.openai.com/v1",
  deepseek: "https://api.deepseek.com/v1",
  anthropic: "https://api.anthropic.com",
  gemini: "https://generativelanguage.googleapis.com",
  openrouter: "https://openrouter.ai/api/v1",
  ollama: "http://127.0.0.1:11434",
  typesafe_jev: "https://api.typesafe.ai",
};

const ALL_CAPABILITIES: ModelCapability[] = [
  "chat",
  "vision",
  "realtime",
  "code",
  "embedding",
  "decision",
];

function inferProviderFromUrl(url: string): string | null {
  const lower = url.trim().toLowerCase();
  if (!lower) return null;
  if (lower.includes("typesafe.ai")) return "typesafe_jev";
  if (lower.includes("deepseek.com")) return "deepseek";
  if (lower.includes("anthropic.com")) return "anthropic";
  if (lower.includes("generativelanguage.googleapis.com")) return "gemini";
  if (lower.includes("openrouter.ai")) return "openrouter";
  if (lower.includes("11434") || lower.includes("ollama")) return "ollama";
  return null;
}

function emptyModel(): UpsertLlmModelPayload {
  return {
    name: "",
    provider: "openai_compatible",
    base_url: "https://api.openai.com/v1",
    model_name: "",
    api_key: "",
    supports_vision: false,
    capabilities: ["chat"],
    embedding_dimensions: null,
    embedding_space_key: null,
    is_default: true,
    enabled: true,
  };
}

export function ModelsFeature({ models, onRefreshGlobal }: ModelsFeatureProps) {
  const adapter = usePlatformAdapter();
  const { pushToast } = useToast();
  const [busy, setBusy] = useState(false);
  const [probingId, setProbingId] = useState<string | null>(null);
  const [probeResults, setProbeResults] = useState<Record<string, ModelProbeResult>>({});
  const [benchmarkModelId, setBenchmarkModelId] = useState<string | null>(null);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);
  const [confirmDeleteModel, setConfirmDeleteModel] = useState<LlmModelItem | null>(null);

  // 列表筛选
  const [capFilter, setCapFilter] = useState<string>("all");
  const [searchQuery, setSearchQuery] = useState("");

  // 编辑器表单 + 远端模型自动拉取与能力推断状态
  const [editorOpen, setEditorOpen] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [form, setForm] = useState<UpsertLlmModelPayload>(emptyModel);
  const [discovering, setDiscovering] = useState(false);
  const [discoveredModels, setDiscoveredModels] = useState<DiscoveredModelItem[]>([]);
  const [discoverSearch, setDiscoverSearch] = useState("");
  const [autoFillReason, setAutoFillReason] = useState<string | null>(null);

  const filteredModels = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return models.filter((m) => {
      const caps = m.capabilities?.length ? m.capabilities : ["chat"];
      if (capFilter !== "all" && !caps.includes(capFilter as ModelCapability)) {
        return false;
      }
      if (!q) return true;
      return (
        m.name.toLowerCase().includes(q) ||
        m.model_name.toLowerCase().includes(q) ||
        m.provider.toLowerCase().includes(q) ||
        m.base_url.toLowerCase().includes(q)
      );
    });
  }, [models, capFilter, searchQuery]);

  const filteredDiscovered = useMemo(() => {
    const q = discoverSearch.trim().toLowerCase();
    if (!q) return discoveredModels;
    return discoveredModels.filter(
      (item) =>
        item.upstream_model_id.toLowerCase().includes(q) ||
        item.display_name.toLowerCase().includes(q) ||
        (item.owned_by ?? "").toLowerCase().includes(q),
    );
  }, [discoveredModels, discoverSearch]);

  function openNew() {
    setEditingId(null);
    setForm(emptyModel());
    setDiscoveredModels([]);
    setDiscoverSearch("");
    setAutoFillReason(null);
    setEditorOpen(true);
    setFeedback(null);
  }

  function openEdit(m: LlmModelItem) {
    setEditingId(m.id);
    const caps: ModelCapability[] = m.capabilities?.length
      ? m.capabilities
      : m.supports_vision
        ? ["chat", "vision"]
        : ["chat"];
    setForm({
      name: m.name,
      provider: m.provider,
      base_url: m.base_url,
      model_name: m.model_name,
      api_key: "",
      supports_vision: m.supports_vision || caps.includes("vision") || caps.includes("realtime"),
      capabilities: caps,
      embedding_dimensions: m.embedding_dimensions,
      embedding_space_key: m.embedding_space_key,
      is_default: m.is_default,
      enabled: m.enabled,
    });
    setDiscoveredModels([]);
    setDiscoverSearch("");
    setAutoFillReason(null);
    setEditorOpen(true);
    setFeedback(null);
  }

  function toggleCap(cap: ModelCapability) {
    setForm((prev) => {
      const current = prev.capabilities ?? ["chat"];
      const next = current.includes(cap)
        ? current.filter((c) => c !== cap)
        : [...current, cap];
      const safeNext: ModelCapability[] = next.length > 0 ? next : ["chat"];
      const vision = safeNext.includes("vision") || safeNext.includes("realtime");
      return {
        ...prev,
        capabilities: safeNext,
        supports_vision: vision,
        embedding_dimensions: safeNext.includes("embedding")
          ? (prev.embedding_dimensions ?? 1536)
          : null,
        embedding_space_key: safeNext.includes("embedding")
          ? (prev.embedding_space_key ?? "default_v1")
          : null,
      };
    });
  }

  async function handleDiscoverRemote() {
    if (!form.base_url.trim()) {
      setFeedback({ kind: "err", text: "请先填写 API Base URL 再拉取远端模型列表。" });
      return;
    }
    setDiscovering(true);
    setFeedback(null);
    try {
      const res = await adapter.models.discoverRemote({
        provider: form.provider,
        base_url: form.base_url.trim(),
        api_key: form.api_key?.trim() ? form.api_key.trim() : undefined,
        saved_model_id: editingId,
      });
      setDiscoveredModels(res.items);
      setDiscoverSearch("");
      const msg = `已从远端拉取 ${res.fetched_count} 个可用模型（耗时 ${res.latency_ms}ms），点击任意模型将自动判断类别并填充全部参数。`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
    } catch (err) {
      const msg = formatError(err, "拉取远端模型列表失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setDiscovering(false);
    }
  }

  function applyDiscoveredModel(item: DiscoveredModelItem) {
    const caps: ModelCapability[] = item.capabilities.length > 0 ? item.capabilities : ["chat"];
    const vision = caps.includes("vision") || caps.includes("realtime");
    setForm((prev) => ({
      ...prev,
      name: item.display_name,
      model_name: item.upstream_model_id,
      capabilities: caps,
      supports_vision: vision,
      embedding_dimensions: caps.includes("embedding")
        ? (item.embedding_dimensions ?? 1536)
        : null,
      embedding_space_key: caps.includes("embedding")
        ? (item.embedding_space_key ?? "default_v1")
        : null,
    }));
    setAutoFillReason(item.capability_reason);
  }

  async function handleSave(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setFeedback(null);
    try {
      const caps: ModelCapability[] = form.capabilities?.length ? form.capabilities : ["chat"];
      const payload: UpsertLlmModelPayload = {
        ...form,
        name: form.name.trim(),
        base_url: form.base_url.trim(),
        model_name: form.model_name.trim(),
        api_key: form.api_key?.trim() ? form.api_key.trim() : undefined,
        capabilities: caps,
        supports_vision: form.supports_vision || caps.includes("vision") || caps.includes("realtime"),
        embedding_dimensions: caps.includes("embedding") ? (form.embedding_dimensions ?? 1536) : null,
        embedding_space_key: caps.includes("embedding")
          ? (form.embedding_space_key?.trim() || "default_v1")
          : null,
      };
      if (editingId) {
        await adapter.models.update(editingId, payload);
        const msg = `已更新模型配置「${payload.name}」。`;
        setFeedback({ kind: "ok", text: msg });
        pushToast("success", msg);
      } else {
        await adapter.models.create(payload);
        const msg = `已添加模型配置「${payload.name}」。`;
        setFeedback({ kind: "ok", text: msg });
        pushToast("success", msg);
      }
      setEditorOpen(false);
      await onRefreshGlobal();
    } catch (err) {
      const msg = formatError(err, "保存模型配置失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusy(false);
    }
  }

  async function handleSetDefault(m: LlmModelItem) {
    setBusy(true);
    try {
      await adapter.models.setDefault(m.id);
      const msg = `已将「${m.name}」设为默认模型。`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
      await onRefreshGlobal();
    } catch (err) {
      setFeedback({ kind: "err", text: formatError(err, "设置默认模型失败") });
    } finally {
      setBusy(false);
    }
  }

  async function handleProbe(m: LlmModelItem) {
    setProbingId(m.id);
    setFeedback(null);
    try {
      const res = await adapter.models.probe(m.id);
      setProbeResults((prev) => ({ ...prev, [m.id]: res }));
      setFeedback({ kind: res.ok ? "ok" : "err", text: `${m.name}：${res.detail}` });
    } catch (err) {
      setFeedback({ kind: "err", text: formatError(err, "模型连通性检测失败") });
    } finally {
      setProbingId(null);
    }
  }

  async function handleDelete(m: LlmModelItem) {
    setBusy(true);
    try {
      await adapter.models.delete(m.id);
      const msg = `已删除模型配置「${m.name}」。`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
      setConfirmDeleteModel(null);
      if (benchmarkModelId === m.id) setBenchmarkModelId(null);
      await onRefreshGlobal();
    } catch (err) {
      const msg = formatError(err, "删除模型配置失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusy(false);
    }
  }

  const benchmarkModel = models.find((m) => m.id === benchmarkModelId) ?? null;

  return (
    <div className="max-w-6xl mx-auto space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <p className="text-xs text-slate-500">
          支持自动拉取远端模型与能力识别，底层基于{" "}
          <code className="font-mono">adk-rust 3.1</code> 驱动，API Key 经 AES-256-GCM 加密保存。
        </p>
        <div className="flex items-center gap-2 shrink-0">
          <button
            type="button"
            onClick={() => void onRefreshGlobal()}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50"
          >
            <RefreshCw className="w-3.5 h-3.5" />
            刷新
          </button>
          <button
            type="button"
            onClick={openNew}
            className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700 shadow-2xs"
          >
            <Plus className="w-3.5 h-3.5" />
            添加模型
          </button>
        </div>
      </div>

      {feedback?.kind === "err" && (
        <div className="rounded-lg border border-rose-200 bg-rose-50 px-4 py-2.5 text-xs text-rose-700 flex items-center justify-between gap-2">
          <span>{feedback.text}</span>
          <button
            type="button"
            onClick={() => setFeedback(null)}
            className="text-xs opacity-70 hover:opacity-100 shrink-0"
          >
            关闭
          </button>
        </div>
      )}

      <SlideOverDrawer
        open={editorOpen}
        title={
          <>
            <Cpu className="w-4 h-4 text-blue-600" />
            {editingId ? "编辑模型配置" : "添加模型配置"}
          </>
        }
        subtitle="支持 OpenAI 兼容、DeepSeek、Anthropic、Gemini、Ollama、TypeSafe Jev 等多供应商协议。"
        onClose={() => setEditorOpen(false)}
        footer={
          <>
            <button
              type="button"
              onClick={() => setEditorOpen(false)}
              className="rounded-lg border border-slate-200 bg-white px-4 py-2 text-xs font-medium text-slate-700 hover:bg-slate-50"
            >
              取消
            </button>
            <button
              type="submit"
              form="llm-model-editor-form"
              disabled={busy}
              className="rounded-lg bg-blue-600 px-4 py-2 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
            >
              {busy ? "保存中..." : "保存模型"}
            </button>
          </>
        }
      >
        <form
          id="llm-model-editor-form"
          onSubmit={(e) => void handleSave(e)}
          className="space-y-4"
        >
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="text-xs text-slate-500">
              填写 Base URL 和 API Key 后可直接从远端接口拉取可用模型清单
            </span>
            <button
              type="button"
              disabled={discovering || !form.base_url.trim()}
              onClick={() => void handleDiscoverRemote()}
              className="inline-flex items-center gap-1.5 rounded-lg border border-blue-200 bg-blue-50 px-3 py-1.5 text-xs font-medium text-blue-700 hover:bg-blue-100 disabled:opacity-50"
            >
              {discovering ? (
                <Loader2 className="w-3.5 h-3.5 animate-spin" />
              ) : (
                <Download className="w-3.5 h-3.5" />
              )}
              {discovering ? "正在拉取远端模型列表..." : "自动拉取远端模型列表"}
            </button>
          </div>

          <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">协议 / 供应商 *</span>
              <select
                value={form.provider}
                onChange={(e) => {
                  const provider = e.target.value;
                  setForm({
                    ...form,
                    provider,
                    base_url: DEFAULT_BASE_URLS[provider] ?? form.base_url,
                  });
                }}
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm bg-white"
              >
                {Object.entries(providerLabels).map(([k, v]) => (
                  <option key={k} value={k}>
                    {v}
                  </option>
                ))}
              </select>
            </label>

            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">API Base URL *</span>
              <input
                required
                value={form.base_url}
                onChange={(e) => {
                  const nextUrl = e.target.value;
                  const inferred = inferProviderFromUrl(nextUrl);
                  setForm((prev) => ({
                    ...prev,
                    base_url: nextUrl,
                    provider: inferred ?? prev.provider,
                  }));
                }}
                placeholder="https://api.deepseek.com/v1"
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm font-mono"
              />
            </label>
          </div>

          <label className="block space-y-1">
            <span className="text-xs font-medium text-slate-700">
              API Key（Ollama 本地模型可留空；编辑时留空则复用已保存加密密钥，拉取列表时同样自动复用）
            </span>
            <input
              type="password"
              value={form.api_key ?? ""}
              onChange={(e) => setForm({ ...form, api_key: e.target.value })}
              placeholder="sk-..."
              className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm font-mono"
            />
          </label>

          {/* 自动拉取到的远端模型清单（点击自动判断模型类别并填充全部参数） */}
          {discoveredModels.length > 0 && (
            <div className="rounded-xl border border-blue-200 bg-blue-50/40 p-3.5 space-y-2.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="text-xs font-semibold text-blue-900 flex items-center gap-1.5">
                  <Sparkles className="w-3.5 h-3.5 text-blue-600" />
                  远端可用模型（{filteredDiscovered.length} / {discoveredModels.length}）— 点击一键自动分类并填充
                </div>
                <div className="relative w-56">
                  <Search className="w-3.5 h-3.5 text-slate-400 absolute left-2.5 top-2" />
                  <input
                    value={discoverSearch}
                    onChange={(e) => setDiscoverSearch(e.target.value)}
                    placeholder="过滤模型 ID / 名称..."
                    className="w-full rounded-lg border border-slate-200 bg-white pl-8 pr-2.5 py-1 text-xs"
                  />
                </div>
              </div>

              <div className="grid grid-cols-1 md:grid-cols-2 gap-2 max-h-56 overflow-y-auto pr-1">
                {filteredDiscovered.map((item) => {
                  const selected = form.model_name === item.upstream_model_id;
                  return (
                    <button
                      key={item.upstream_model_id}
                      type="button"
                      onClick={() => applyDiscoveredModel(item)}
                      className={`text-left rounded-lg border p-2.5 transition ${
                        selected
                          ? "border-blue-500 bg-blue-50 ring-1 ring-blue-300"
                          : "border-slate-200 bg-white hover:border-blue-300"
                      }`}
                    >
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-xs font-semibold text-slate-900 truncate">
                          {item.display_name}
                        </span>
                        {item.already_added && (
                          <span className="shrink-0 rounded bg-slate-100 px-1.5 py-0.5 text-[10px] text-slate-500">
                            已在目录
                          </span>
                        )}
                      </div>
                      <div className="mt-0.5 text-[11px] font-mono text-slate-500 truncate">
                        {item.upstream_model_id}
                      </div>
                      <div className="mt-1.5 flex flex-wrap gap-1">
                        {item.capabilities.map((cap) => (
                          <span
                            key={cap}
                            className={`rounded border px-1.5 py-0.2 text-[10px] ${badgeClass(
                              cap === "vision" || cap === "realtime"
                                ? "emerald"
                                : cap === "embedding"
                                  ? "amber"
                                  : "blue",
                            )}`}
                          >
                            {modelCapabilityLabels[cap] ?? cap}
                          </span>
                        ))}
                      </div>
                    </button>
                  );
                })}
              </div>
            </div>
          )}

          {autoFillReason && (
            <div className="rounded-lg border border-emerald-200 bg-emerald-50 px-3 py-2 text-xs text-emerald-800 flex items-center gap-2">
              <CheckCircle2 className="w-4 h-4 text-emerald-600 shrink-0" />
              <span>已自动识别模型类别并填充参数：{autoFillReason}</span>
            </div>
          )}

          <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">模型 ID（上游标识）*</span>
              <input
                required
                value={form.model_name}
                onChange={(e) => setForm({ ...form, model_name: e.target.value })}
                placeholder="deepseek-chat / gpt-4o / qwen2.5:14b"
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm font-mono"
              />
            </label>
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">显示配置名称 *</span>
              <input
                required
                value={form.name}
                onChange={(e) => setForm({ ...form, name: e.target.value })}
                placeholder="例如：GPT-4o / DeepSeek Chat"
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm"
              />
            </label>
          </div>

          {/* 模型能力分类多选 */}
          <div className="space-y-2">
            <span className="text-xs font-medium text-slate-700">模型能力类别（支持多选）</span>
            <div className="flex flex-wrap gap-2">
              {ALL_CAPABILITIES.map((cap) => {
                const active = (form.capabilities ?? ["chat"]).includes(cap);
                return (
                  <button
                    key={cap}
                    type="button"
                    onClick={() => toggleCap(cap)}
                    className={`rounded-lg border px-3 py-1.5 text-xs font-medium transition ${
                      active
                        ? "border-blue-500 bg-blue-50 text-blue-700"
                        : "border-slate-200 bg-white text-slate-600 hover:bg-slate-50"
                    }`}
                  >
                    {modelCapabilityLabels[cap] ?? cap}
                  </button>
                );
              })}
            </div>
          </div>

          {(form.capabilities ?? []).includes("decision") && (
            <div className="rounded-lg border border-indigo-200 bg-indigo-50/60 px-3.5 py-2.5 text-xs text-indigo-900">
              System 1 决策模型（如 TypeSafe Jev `/v1/systemone`）将自动作为快脑协同层接入：真机画面加载态/阻断弹窗/页面阶段毫秒级快判、多 MCP 工具动态路由裁剪、长 PRD 非功能段预过滤、写操作安全护栏及失败秒级归因（未配置或异常时自动平滑降级回常规大模型）。
            </div>
          )}

          {(form.capabilities ?? []).includes("embedding") && (
            <div className="grid grid-cols-1 md:grid-cols-2 gap-4 rounded-lg border border-amber-200 bg-amber-50/40 p-3">
              <label className="block space-y-1">
                <span className="text-xs font-medium text-slate-700">向量维度 (Dimensions)</span>
                <input
                  type="number"
                  min={64}
                  max={8192}
                  value={form.embedding_dimensions ?? 1536}
                  onChange={(e) =>
                    setForm({ ...form, embedding_dimensions: Number(e.target.value) || 1536 })
                  }
                  className="w-full rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-sm font-mono"
                />
              </label>
              <label className="block space-y-1">
                <span className="text-xs font-medium text-slate-700">向量空间标识 (Space Key)</span>
                <input
                  value={form.embedding_space_key ?? ""}
                  onChange={(e) => setForm({ ...form, embedding_space_key: e.target.value })}
                  placeholder="openai_text_embedding_3_small_1536"
                  className="w-full rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-sm font-mono"
                />
              </label>
            </div>
          )}

          <div className="flex flex-wrap items-center gap-6 text-sm text-slate-700">
            <label className="inline-flex items-center gap-2">
              <input
                type="checkbox"
                checked={form.supports_vision}
                onChange={(e) => setForm({ ...form, supports_vision: e.target.checked })}
              />
              支持视觉图像输入（启用多模态真机/PC 截图识别）
            </label>
            <label className="inline-flex items-center gap-2">
              <input
                type="checkbox"
                checked={form.is_default}
                onChange={(e) => setForm({ ...form, is_default: e.target.checked })}
              />
              设为默认模型
            </label>
            <label className="inline-flex items-center gap-2">
              <input
                type="checkbox"
                checked={form.enabled}
                onChange={(e) => setForm({ ...form, enabled: e.target.checked })}
              />
              启用
            </label>
          </div>
        </form>
      </SlideOverDrawer>

      {/* 基准评测抽屉面板 */}
      {benchmarkModel && (
        <ModelBenchmarkPanel
          model={benchmarkModel}
          onClose={() => setBenchmarkModelId(null)}
        />
      )}

      {/* 能力筛选与搜索条 */}
      {models.length > 0 && (
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex flex-wrap items-center gap-1.5">
            {([["all", "全部类别"], ...ALL_CAPABILITIES.map((c) => [c, modelCapabilityLabels[c]])] as [string, string][]).map(
              ([key, label]) => (
                <button
                  key={key}
                  type="button"
                  onClick={() => setCapFilter(key)}
                  className={`rounded-lg px-2.5 py-1.5 text-xs font-medium transition ${
                    capFilter === key
                      ? "bg-blue-600 text-white"
                      : "bg-white border border-slate-200 text-slate-600 hover:bg-slate-50"
                  }`}
                >
                  {label}
                </button>
              ),
            )}
          </div>
          <div className="relative w-64">
            <Search className="w-3.5 h-3.5 text-slate-400 absolute left-3 top-2.5" />
            <input
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              placeholder="搜索模型名称、ID 或网关..."
              className="w-full rounded-lg border border-slate-200 bg-white pl-8 pr-3 py-1.5 text-xs outline-none focus:border-blue-400"
            />
          </div>
        </div>
      )}

      {filteredModels.length === 0 ? (
        <div className="rounded-xl border border-dashed border-slate-300 bg-white p-10 text-center space-y-2">
          <Cpu className="w-8 h-8 text-slate-300 mx-auto" />
          <div className="text-sm font-medium text-slate-700">
            {models.length === 0 ? "尚未配置大模型" : "没有匹配当前筛选条件的模型"}
          </div>
          <p className="text-xs text-slate-500">
            点击右上角「添加模型」，填写 Base URL 与 Key 后可一键拉取远端模型列表并自动填充模型类别。
          </p>
        </div>
      ) : (
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
          {filteredModels.map((m) => {
            const probe = probeResults[m.id];
            const caps = m.capabilities?.length ? m.capabilities : ["chat"];
            return (
              <div
                key={m.id}
                className="rounded-xl border border-slate-200 bg-white p-5 space-y-3 shadow-2xs"
              >
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0">
                    <div className="flex items-center gap-2 flex-wrap">
                      <Cpu className="w-4 h-4 text-blue-600 shrink-0" />
                      <h3 className="text-base font-semibold text-slate-900">{m.name}</h3>
                      {m.is_default && (
                        <span
                          className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass("blue")}`}
                        >
                          <Star className="w-3 h-3" />
                          默认
                        </span>
                      )}
                      {m.supports_vision && (
                        <span
                          className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] ${badgeClass("emerald")}`}
                        >
                          <Eye className="w-3 h-3" />
                          视觉
                        </span>
                      )}
                    </div>
                    <div className="mt-1 text-xs text-slate-500 font-mono">
                      {providerLabels[m.provider] ?? m.provider} · {m.model_name}
                    </div>
                    <div className="text-xs text-slate-400 font-mono truncate">{m.base_url}</div>
                    <div className="mt-2 flex flex-wrap gap-1">
                      {caps.map((cap) => (
                        <span
                          key={cap}
                          className={`rounded border px-1.5 py-0.2 text-[10px] ${badgeClass(
                            cap === "vision" || cap === "realtime"
                              ? "emerald"
                              : cap === "decision"
                                ? "blue"
                                : cap === "embedding"
                                  ? "amber"
                                  : "neutral",
                          )}`}
                        >
                          {modelCapabilityLabels[cap] ?? cap}
                        </span>
                      ))}
                      {m.embedding_dimensions && (
                        <span className="text-[10px] font-mono text-slate-500 self-center ml-1">
                          dim={m.embedding_dimensions}
                        </span>
                      )}
                    </div>
                  </div>
                  <div className="flex items-center gap-1 shrink-0">
                    <button
                      type="button"
                      onClick={() => openEdit(m)}
                      title="编辑模型配置"
                      className="rounded-lg p-1.5 text-slate-500 hover:bg-slate-100"
                    >
                      <Pencil className="w-4 h-4" />
                    </button>
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => setConfirmDeleteModel(m)}
                      title="删除模型配置"
                      className="rounded-lg p-1.5 text-slate-500 hover:bg-rose-50 hover:text-rose-600"
                    >
                      <Trash2 className="w-4 h-4" />
                    </button>
                  </div>
                </div>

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
                    <span>{probe.detail}</span>
                  </div>
                )}

                <div className="flex flex-wrap items-center justify-between gap-2 pt-2 border-t border-slate-100">
                  <span className="text-[11px] text-slate-400">
                    密钥：{m.api_key_present ? "已加密" : "无"} · {formatDateTime(m.updated_at)}
                  </span>
                  <div className="flex flex-wrap items-center gap-1.5">
                    {!m.is_default && (
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => void handleSetDefault(m)}
                        className="rounded-lg border border-slate-200 px-2.5 py-1 text-xs text-slate-700 hover:bg-slate-50"
                      >
                        设为默认
                      </button>
                    )}
                    <button
                      type="button"
                      onClick={() =>
                        setBenchmarkModelId((cur) => (cur === m.id ? null : m.id))
                      }
                      className="inline-flex items-center gap-1 rounded-lg border border-slate-200 px-2.5 py-1 text-xs text-slate-700 hover:bg-slate-50"
                    >
                      <BarChart3 className="w-3.5 h-3.5 text-indigo-600" />
                      基准评测
                    </button>
                    <button
                      type="button"
                      disabled={probingId === m.id}
                      onClick={() => void handleProbe(m)}
                      className="inline-flex items-center gap-1 rounded-lg border border-slate-200 px-2.5 py-1 text-xs text-slate-700 hover:bg-slate-50"
                    >
                      <Activity className="w-3.5 h-3.5 text-blue-600" />
                      {probingId === m.id ? "ADK 探测中..." : "测试连通"}
                    </button>
                  </div>
                </div>
              </div>
            );
          })}
        </div>
      )}

      <ConfirmDialog
        open={confirmDeleteModel !== null}
        title={`删除模型配置「${confirmDeleteModel?.name ?? ""}」？`}
        description="删除后该模型的加密 API Key 会一并清除，绑定此模型的 Agent 将自动回退使用全局默认模型。"
        busy={busy}
        onCancel={() => setConfirmDeleteModel(null)}
        onConfirm={() => confirmDeleteModel && void handleDelete(confirmDeleteModel)}
      />
    </div>
  );
}
