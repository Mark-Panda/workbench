import { useCallback, useEffect, useMemo, useState, type FormEvent } from "react";
import {
  Cpu,
  Plus,
  RefreshCw,
  CheckCircle2,
  ShieldAlert,
  KeyRound,
  Search,
  Activity,
  Sparkles,
  Download,
} from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import { badgeClass, formatDateTime } from "../../lib/labels";
import { ModelBenchmarkPanel } from "./ModelBenchmarkPanel";
import type {
  DiscoveredModelItem,
  LlmModelSummary,
  LlmProviderSummary,
  LlmRouteEntry,
  LlmRoutingConfig,
  ModelCapability,
  ProjectSummary,
  WorkloadProfile,
} from "../../lib/types";

type ModelTab = "catalog" | "providers" | "routing";

const CAPABILITY_LABELS: Record<ModelCapability, string> = {
  chat: "对话",
  vision: "视觉",
  realtime: "实时多模态",
  code: "代码",
  embedding: "向量",
};

const PROFILE_META: Record<
  WorkloadProfile,
  { label: string; requiredCap: ModelCapability; desc: string }
> = {
  chat: { label: "对话编排", requiredCap: "chat", desc: "通用需求/测试/排障对话与规划" },
  vision: { label: "视觉理解", requiredCap: "vision", desc: "截图比对、控件定位与视觉自愈" },
  realtime: { label: "实时多模态", requiredCap: "realtime", desc: "实时帧流交互" },
  code: { label: "代码开发", requiredCap: "code", desc: "代码修改、补丁生成与单测修复" },
  summary: { label: "摘要归档", requiredCap: "chat", desc: "上下文滚动摘要与复盘报告（复用对话能力）" },
  embedding: { label: "向量检索", requiredCap: "embedding", desc: "长期记忆混合检索（主备须同维度同空间）" },
};

interface ModelManagementFeatureProps {
  api: WorkbenchApiClient;
  tenantId: string;
  projectId: string | null;
  projects: ProjectSummary[];
}

export function ModelManagementFeature({
  api,
  tenantId,
  projectId,
  projects,
}: ModelManagementFeatureProps) {
  const [tab, setTab] = useState<ModelTab>("catalog");
  const [providers, setProviders] = useState<LlmProviderSummary[]>([]);
  const [models, setModels] = useState<LlmModelSummary[]>([]);
  const [benchmarkId, setBenchmarkId] = useState<string | null>(null);
  const [routing, setRouting] = useState<LlmRoutingConfig | null>(null);
  const [draftRoutes, setDraftRoutes] = useState<LlmRouteEntry[]>([]);

  // Filters on catalog tab
  const [capFilter, setCapFilter] = useState<string>("all");
  const [statusFilter, setStatusFilter] = useState<string>("all");
  const [searchQuery, setSearchQuery] = useState("");

  // Forms
  const [showAddProvider, setShowAddProvider] = useState(false);
  const [provName, setProvName] = useState("");
  const [provType, setProvType] = useState("openai_compatible");
  const [provAccess, setProvAccess] = useState<"public" | "cloud_vpc">("public");
  const [provUrl, setProvUrl] = useState("https://");
  const [provKey, setProvKey] = useState("");

  const [showAddModel, setShowAddModel] = useState(false);
  const [mdlProviderId, setMdlProviderId] = useState("");
  const [mdlUpstreamId, setMdlUpstreamId] = useState("");
  const [mdlDisplayName, setMdlDisplayName] = useState("");
  const [mdlCaps, setMdlCaps] = useState<ModelCapability[]>(["chat"]);
  const [mdlScope, setMdlScope] = useState<"tenant" | "projects">("tenant");
  const [mdlProjectIds, setMdlProjectIds] = useState<string[]>([]);
  const [mdlEmbDims, setMdlEmbDims] = useState("1536");
  const [mdlEmbSpace, setMdlEmbSpace] = useState("default_v1");

  // Auto-discovered upstream models from provider
  const [discoveredModels, setDiscoveredModels] = useState<DiscoveredModelItem[]>([]);
  const [discovering, setDiscovering] = useState(false);
  const [discoverSearch, setDiscoverSearch] = useState("");
  const [autoFillReason, setAutoFillReason] = useState<string | null>(null);
  const [discoveredProviderId, setDiscoveredProviderId] = useState<string | null>(null);

  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const benchmarkModel = models.find((model) =>
    model.id === benchmarkId && projectId && model.enabled && model.is_verified_current &&
    (model.scope === "tenant" || model.project_ids.includes(projectId)),
  );

  const loadAll = useCallback(
    async (signal?: AbortSignal) => {
      setLoading(true);
      setErrorMsg(null);
      try {
        const [provData, mdlData, routeData] = await Promise.all([
          api.listLlmProviders(tenantId, signal),
          api.listLlmModels(tenantId, signal),
          api.getLlmRouting(tenantId, signal),
        ]);
        if (!signal?.aborted) {
          setProviders(provData);
          setModels(mdlData);
          setRouting(routeData);
          setDraftRoutes(routeData.routes);
          if (provData.length > 0 && !mdlProviderId) {
            setMdlProviderId(provData[0].id);
          }
        }
      } catch (err) {
        if (!signal?.aborted) {
          setErrorMsg(
            err instanceof ApiClientError
              ? err.message
              : "加载企业模型管理配置失败（需租户管理员或所有者权限）",
          );
        }
      } finally {
        if (!signal?.aborted) {
          setLoading(false);
        }
      }
    },
    [api, tenantId, mdlProviderId],
  );

  useEffect(() => {
    const controller = new AbortController();
    void loadAll(controller.signal);
    return () => controller.abort();
  }, [loadAll]);

  const filteredModels = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return models.filter((m) => {
      if (capFilter !== "all" && !m.capabilities.includes(capFilter as ModelCapability)) {
        return false;
      }
      if (statusFilter === "enabled" && !m.enabled) return false;
      if (statusFilter === "disabled" && (m.enabled || !m.is_verified_current)) return false;
      if (statusFilter === "pending_verify" && m.is_verified_current) return false;
      if (
        q &&
        !m.display_name.toLowerCase().includes(q) &&
        !m.upstream_model_id.toLowerCase().includes(q) &&
        !m.provider_name.toLowerCase().includes(q)
      ) {
        return false;
      }
      return true;
    });
  }, [models, capFilter, statusFilter, searchQuery]);

  const changedRouteCount = useMemo(() => {
    if (!routing) return 0;
    return draftRoutes.filter((dr) => {
      const orig = routing.routes.find((r) => r.profile === dr.profile);
      return (
        orig?.primary_model_id !== dr.primary_model_id ||
        orig?.fallback_model_id !== dr.fallback_model_id
      );
    }).length;
  }, [routing, draftRoutes]);

  async function handleCreateProvider(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      await api.createLlmProvider(tenantId, {
        name: provName,
        provider_type: provType,
        access_mode: provAccess,
        base_url: provUrl,
        credential: provKey.trim() ? provKey : undefined,
      });
      setProvName("");
      setProvUrl("https://");
      setProvKey("");
      setShowAddProvider(false);
      setNotice("已添加供应商连接（密钥仅加密存储，不回显明文），建议立即执行合成连通性测试。");
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "添加供应商连接失败");
    } finally {
      setBusy(false);
    }
  }

  async function handleDiscoverModels(providerId?: string) {
    const pid = providerId || mdlProviderId;
    if (!pid) {
      setErrorMsg("请先选择一个供应商连接。");
      return;
    }
    setDiscovering(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      const res = await api.discoverLlmProviderModels(tenantId, pid);
      setDiscoveredModels(res.items);
      setDiscoveredProviderId(pid);
      setDiscoverSearch("");
      setNotice(
        `已从供应商「${res.provider_name}」实时拉取 ${res.fetched_count} 个模型（耗时 ${res.latency_ms}ms），点击任意模型即可自动识别能力并填充全部参数。`,
      );
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "从供应商拉取模型列表失败");
    } finally {
      setDiscovering(false);
    }
  }

  function applyDiscoveredModel(item: DiscoveredModelItem) {
    setMdlUpstreamId(item.upstream_model_id);
    setMdlDisplayName(item.display_name);
    setMdlCaps(item.capabilities.length > 0 ? item.capabilities : ["chat"]);
    if (item.capabilities.includes("embedding")) {
      setMdlEmbDims(String(item.embedding_dimensions ?? 1536));
      setMdlEmbSpace(item.embedding_space_key ?? "default_v1");
    }
    setAutoFillReason(item.capability_reason);
  }

  const filteredDiscoveredModels = useMemo(() => {
    const q = discoverSearch.trim().toLowerCase();
    if (!q) return discoveredModels;
    return discoveredModels.filter(
      (m) =>
        m.upstream_model_id.toLowerCase().includes(q) ||
        m.display_name.toLowerCase().includes(q) ||
        (m.owned_by ?? "").toLowerCase().includes(q),
    );
  }, [discoveredModels, discoverSearch]);

  async function handleCheckProvider(p: LlmProviderSummary) {
    setBusy(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      const res = await api.checkLlmProvider(tenantId, p.id);
      setNotice(
        res.status === "succeeded"
          ? `供应商「${p.name}」合成连通检测通过（${res.latency_ms ?? 0}ms）。`
          : `供应商「${p.name}」连通检测失败：${res.reason_code ?? "UPSTREAM_ERROR"}。`,
      );
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "连通检测失败");
    } finally {
      setBusy(false);
    }
  }

  async function handleRotateKey(p: LlmProviderSummary) {
    const nextKey = window.prompt(
      `请输入「${p.name}」的新 API 密钥（服务端先用合成样本验证，失败则保留旧凭证）：`,
    );
    if (!nextKey || !nextKey.trim()) return;
    setBusy(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      await api.rotateLlmProviderCredential(tenantId, p.id, p.etag, nextKey.trim());
      setNotice(`已验证并原子替换「${p.name}」的新密钥。`);
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "轮换密钥失败（已保留旧凭证）");
    } finally {
      setBusy(false);
    }
  }

  async function handleRevokeKey(p: LlmProviderSummary) {
    setBusy(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      await api.revokeLlmProviderCredential(tenantId, p.id, p.etag);
      setNotice(`已紧急吊销「${p.name}」密钥并立即停止所有新调用，请同时在供应商侧作废上游密钥。`);
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "紧急吊销密钥失败");
    } finally {
      setBusy(false);
    }
  }

  async function handleToggleProvider(p: LlmProviderSummary) {
    setBusy(true);
    setErrorMsg(null);
    try {
      await api.patchLlmProvider(tenantId, p.id, p.etag, { enabled: !p.enabled });
      setNotice(p.enabled ? `已停用供应商「${p.name}」。` : `已启用供应商「${p.name}」。`);
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "更新供应商状态失败");
    } finally {
      setBusy(false);
    }
  }

  function toggleModelCap(cap: ModelCapability) {
    setMdlCaps((prev) =>
      prev.includes(cap) ? prev.filter((c) => c !== cap) : [...prev, cap],
    );
  }

  async function handleCreateModel(e: FormEvent) {
    e.preventDefault();
    if (mdlCaps.length === 0) {
      setErrorMsg("请至少选择一项模型能力");
      return;
    }
    setBusy(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      await api.createLlmModel(tenantId, {
        provider_id: mdlProviderId,
        upstream_model_id: mdlUpstreamId,
        display_name: mdlDisplayName,
        capabilities: mdlCaps,
        scope: mdlScope,
        project_ids: mdlScope === "projects" ? mdlProjectIds : [],
        embedding_dimensions: mdlCaps.includes("embedding") ? Number(mdlEmbDims) || 1536 : null,
        embedding_space_id: mdlCaps.includes("embedding") ? mdlEmbSpace.trim() || "default_v1" : null,
      });
      setMdlUpstreamId("");
      setMdlDisplayName("");
      setShowAddModel(false);
      setNotice("已添加模型至目录（默认处于待验证状态，请点击「能力探测」通过后再启用）。");
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "添加模型失败");
    } finally {
      setBusy(false);
    }
  }

  async function handleCheckModel(m: LlmModelSummary) {
    setBusy(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      const res = await api.checkLlmModel(tenantId, m.id);
      setNotice(
        res.status === "succeeded"
          ? `模型「${m.display_name}」合成能力探测通过（${res.latency_ms ?? 0}ms），现可启用。`
          : `模型「${m.display_name}」探测失败：${res.reason_code ?? "UPSTREAM_ERROR"}。`,
      );
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "模型能力探测失败");
    } finally {
      setBusy(false);
    }
  }

  async function handleToggleModel(m: LlmModelSummary) {
    setBusy(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      await api.patchLlmModel(tenantId, m.id, m.etag, { enabled: !m.enabled });
      setNotice(m.enabled ? `已停用模型「${m.display_name}」。` : `已启用模型「${m.display_name}」。`);
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "切换模型状态失败");
    } finally {
      setBusy(false);
    }
  }

  async function handleRenameModel(m: LlmModelSummary) {
    const nextName = window.prompt("输入新的模型显示名称（仅改显示名称不使能力验证失效）：", m.display_name);
    if (!nextName || !nextName.trim() || nextName.trim() === m.display_name) return;
    setBusy(true);
    setErrorMsg(null);
    try {
      await api.patchLlmModel(tenantId, m.id, m.etag, { display_name: nextName.trim() });
      setNotice("已更新模型显示名称（能力验证状态继续保持有效）。");
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "重命名模型失败");
    } finally {
      setBusy(false);
    }
  }

  function updateDraftRoute(
    profile: WorkloadProfile,
    field: "primary_model_id" | "fallback_model_id",
    value: string,
  ) {
    const nextVal = value || null;
    setDraftRoutes((prev) =>
      prev.map((r) => {
        if (r.profile !== profile) return r;
        if (field === "primary_model_id") {
          return {
            ...r,
            primary_model_id: nextVal,
            fallback_model_id:
              !nextVal || r.fallback_model_id === nextVal ? null : r.fallback_model_id,
          };
        }
        return { ...r, fallback_model_id: nextVal };
      }),
    );
  }

  async function handlePublishRouting() {
    if (!routing) return;
    setBusy(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      const updated = await api.putLlmRouting(tenantId, routing.etag, draftRoutes);
      setRouting(updated);
      setDraftRoutes(updated.routes);
      setNotice(`已发布默认路由版本 v${updated.version}（对新发起的任务生效，长任务按运行快照续跑）。`);
      await loadAll();
    } catch (err) {
      setErrorMsg(
        err instanceof ApiClientError && err.status === 412
          ? "默认路由版本已被其他管理员更新（已保留您的草稿），请点击刷新对比现行版本后再发布。"
          : err instanceof ApiClientError
            ? err.message
            : "发布默认路由失败",
      );
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="space-y-6">
      {/* 顶栏（按 09 专册 §2：每标签唯一主操作） */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <div className="text-xs text-slate-500">AI 能力 / 模型管理</div>
          <h2 className="text-xl font-semibold text-slate-900">云端模型管理</h2>
        </div>
        <div className="flex items-center gap-2">
          {tab === "catalog" && (
            <button
              type="button"
              onClick={() => setShowAddModel((v) => !v)}
              className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-2 text-sm font-medium text-white hover:bg-blue-700"
            >
              <Plus className="w-4 h-4" />
              添加模型
            </button>
          )}
          {tab === "providers" && (
            <button
              type="button"
              onClick={() => setShowAddProvider((v) => !v)}
              className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-2 text-sm font-medium text-white hover:bg-blue-700"
            >
              <Plus className="w-4 h-4" />
              添加供应商
            </button>
          )}
          {tab === "routing" && (
            <button
              type="button"
              disabled={busy || changedRouteCount === 0}
              onClick={() => void handlePublishRouting()}
              className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-2 text-sm font-medium text-white hover:bg-blue-700 disabled:opacity-40"
            >
              <CheckCircle2 className="w-4 h-4" />
              发布默认路由{changedRouteCount > 0 ? `（${changedRouteCount} 项变更）` : ""}
            </button>
          )}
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

      {/* 三标签切换 */}
      <div className="flex items-center gap-1 border-b border-slate-200">
        {(
          [
            ["catalog", `模型目录 (${models.length})`],
            ["providers", `供应商连接 (${providers.length})`],
            ["routing", `默认路由 (v${routing?.version ?? 0})`],
          ] as const
        ).map(([id, label]) => (
          <button
            key={id}
            type="button"
            onClick={() => setTab(id)}
            className={`px-4 py-2.5 text-sm font-medium border-b-2 -mb-px transition ${
              tab === id
                ? "border-blue-600 text-blue-700"
                : "border-transparent text-slate-600 hover:text-slate-900"
            }`}
          >
            {label}
          </button>
        ))}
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

      {loading ? (
        <div className="rounded-xl border border-slate-200 bg-white p-8 text-center text-sm text-slate-500">
          正在加载模型目录与路由配置...
        </div>
      ) : tab === "catalog" ? (
        <div className="space-y-4">
          {projectId && benchmarkModel && (
            <ModelBenchmarkPanel
              key={`${tenantId}:${projectId}:${benchmarkModel.id}`}
              api={api} tenantId={tenantId} projectId={projectId} model={benchmarkModel}
              onClose={() => setBenchmarkId(null)}
            />
          )}
          {showAddModel && (
            <form
              onSubmit={handleCreateModel}
              className="rounded-xl border border-blue-200 bg-white p-5 space-y-4"
            >
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div>
                  <h3 className="text-sm font-semibold text-slate-900">
                    添加模型目录项（支持从供应商自动拉取并智能识别能力）
                  </h3>
                  <p className="text-[11px] text-slate-500 mt-0.5">
                    选择供应商并拉取模型列表后，点击目标模型即可自动勾选「对话 / 视觉 / 实时多模态 / 代码 / 向量」并填充全部子输入框。
                  </p>
                </div>
                <button
                  type="button"
                  onClick={() => setShowAddModel(false)}
                  className="text-xs text-slate-500 hover:text-slate-800"
                >
                  关闭
                </button>
              </div>

              {/* 供应商选择 + 一键拉取模型列表 */}
              <div className="rounded-xl border border-indigo-200 bg-indigo-50/40 p-4 space-y-3 text-xs">
                <div className="flex flex-wrap items-end gap-3">
                  <div className="flex-1 min-w-[220px]">
                    <label htmlFor="mdl-provider" className="block font-medium text-slate-700 mb-1">
                      1. 选择供应商连接
                    </label>
                    <select
                      id="mdl-provider"
                      required
                      value={mdlProviderId}
                      onChange={(e) => {
                        setMdlProviderId(e.target.value);
                        setAutoFillReason(null);
                      }}
                      className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2"
                    >
                      {providers.length === 0 ? (
                        <option value="">请先在「供应商连接」新增供应商</option>
                      ) : (
                        providers.map((p) => (
                          <option key={p.id} value={p.id}>
                            {p.name} ({p.provider_type})
                          </option>
                        ))
                      )}
                    </select>
                  </div>
                  <button
                    type="button"
                    disabled={discovering || !mdlProviderId}
                    onClick={() => void handleDiscoverModels(mdlProviderId)}
                    className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-3.5 py-2 text-xs font-medium text-white hover:bg-indigo-700 disabled:opacity-50"
                  >
                    <Download className="w-3.5 h-3.5" />
                    {discovering ? "正在拉取供应商模型..." : "从供应商自动拉取模型列表"}
                  </button>
                </div>

                {discoveredModels.length > 0 && discoveredProviderId === mdlProviderId && (
                  <div className="space-y-2 pt-1">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <span className="font-medium text-indigo-950">
                        2. 点击选择供应商可用模型（共 {discoveredModels.length} 个，选定后自动填充能力与参数）：
                      </span>
                      <div className="relative w-64">
                        <Search className="w-3.5 h-3.5 text-slate-400 absolute left-2.5 top-2" />
                        <input
                          value={discoverSearch}
                          onChange={(e) => setDiscoverSearch(e.target.value)}
                          placeholder="快速过滤模型（如 deepseek / gpt / embed）"
                          className="w-full rounded-lg border border-indigo-200 bg-white pl-8 pr-2.5 py-1.5 text-xs"
                        />
                      </div>
                    </div>
                    <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-2 max-h-56 overflow-y-auto pr-1">
                      {filteredDiscoveredModels.slice(0, 60).map((item) => {
                        const isPicked = mdlUpstreamId === item.upstream_model_id;
                        return (
                          <button
                            key={item.upstream_model_id}
                            type="button"
                            onClick={() => applyDiscoveredModel(item)}
                            className={`text-left rounded-lg border p-2.5 transition space-y-1 ${
                              isPicked
                                ? "border-indigo-500 bg-indigo-50 ring-1 ring-indigo-300"
                                : "border-slate-200 bg-white hover:border-indigo-300 hover:bg-slate-50"
                            }`}
                          >
                            <div className="flex items-center justify-between gap-1.5">
                              <span className="font-semibold text-slate-900 truncate">
                                {item.upstream_model_id}
                              </span>
                              {item.already_added && (
                                <span className="shrink-0 rounded bg-emerald-50 border border-emerald-200 px-1.5 py-0.2 text-[10px] text-emerald-700">
                                  已在目录
                                </span>
                              )}
                            </div>
                            <div className="text-[11px] text-slate-500 truncate">
                              {item.display_name}
                              {item.owned_by ? ` · ${item.owned_by}` : ""}
                            </div>
                            <div className="flex flex-wrap gap-1">
                              {item.capabilities.map((c) => (
                                <span
                                  key={c}
                                  className="rounded bg-blue-50 border border-blue-200 px-1.5 py-0.2 text-[10px] text-blue-700"
                                >
                                  {CAPABILITY_LABELS[c] ?? c}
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
                  <div className="rounded-lg border border-emerald-200 bg-emerald-50 px-3 py-2 text-[11px] text-emerald-900 flex items-start gap-1.5">
                    <Sparkles className="w-3.5 h-3.5 text-emerald-600 shrink-0 mt-0.5" />
                    <span>
                      <strong>已自动识别并填充：</strong>
                      {autoFillReason}
                    </span>
                  </div>
                )}
              </div>

              <div className="grid grid-cols-1 sm:grid-cols-2 gap-3 text-xs">
                <div>
                  <label htmlFor="mdl-upstream" className="block font-medium text-slate-700 mb-1">
                    上游模型 ID（选择上方模型自动填充）
                  </label>
                  <input
                    id="mdl-upstream"
                    required
                    value={mdlUpstreamId}
                    onChange={(e) => setMdlUpstreamId(e.target.value)}
                    placeholder="从上方列表点击选择，或手动输入如 deepseek-v4.1-flash"
                    className="w-full rounded-lg border border-slate-300 px-3 py-2"
                  />
                </div>
                <div>
                  <label htmlFor="mdl-display" className="block font-medium text-slate-700 mb-1">
                    显示名称（自动填充）
                  </label>
                  <input
                    id="mdl-display"
                    required
                    value={mdlDisplayName}
                    onChange={(e) => setMdlDisplayName(e.target.value)}
                    placeholder="自动生成友好展示名"
                    className="w-full rounded-lg border border-slate-300 px-3 py-2"
                  />
                </div>
              </div>

              <div className="flex flex-wrap items-center gap-4 text-xs">
                <span className="font-medium text-slate-700">声明能力（已按模型特性自动勾选）：</span>
                {(Object.keys(CAPABILITY_LABELS) as ModelCapability[]).map((cap) => (
                  <label key={cap} className="inline-flex items-center gap-1.5 cursor-pointer">
                    <input
                      type="checkbox"
                      checked={mdlCaps.includes(cap)}
                      onChange={() => toggleModelCap(cap)}
                    />
                    <span>{CAPABILITY_LABELS[cap]}</span>
                  </label>
                ))}
              </div>

              <div className="grid grid-cols-1 sm:grid-cols-3 gap-3 text-xs">
                <div>
                  <label className="block font-medium text-slate-700 mb-1">项目可见范围</label>
                  <select
                    value={mdlScope}
                    onChange={(e) => setMdlScope(e.target.value as "tenant" | "projects")}
                    className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2"
                  >
                    <option value="tenant">全租户可见（可用于默认路由）</option>
                    <option value="projects">仅指定项目（不作为租户全局默认）</option>
                  </select>
                </div>
                {mdlScope === "projects" && (
                  <div className="sm:col-span-2">
                    <span className="block font-medium text-slate-700 mb-1">允许使用的项目</span>
                    <div className="flex flex-wrap gap-2">
                      {projects.map((p) => (
                        <label
                          key={p.id}
                          className="inline-flex items-center gap-1 rounded border border-slate-200 px-2 py-1"
                        >
                          <input
                            type="checkbox"
                            checked={mdlProjectIds.includes(p.id)}
                            onChange={(e) =>
                              setMdlProjectIds((prev) =>
                                e.target.checked
                                  ? [...prev, p.id]
                                  : prev.filter((id) => id !== p.id),
                              )
                            }
                          />
                          <span>{p.name}</span>
                        </label>
                      ))}
                    </div>
                  </div>
                )}
                {mdlCaps.includes("embedding") && (
                  <>
                    <div>
                      <label className="block font-medium text-slate-700 mb-1">向量维度</label>
                      <input
                        type="number"
                        min={1}
                        value={mdlEmbDims}
                        onChange={(e) => setMdlEmbDims(e.target.value)}
                        className="w-full rounded-lg border border-slate-300 px-3 py-2"
                      />
                    </div>
                    <div>
                      <label className="block font-medium text-slate-700 mb-1">向量空间标识</label>
                      <input
                        value={mdlEmbSpace}
                        onChange={(e) => setMdlEmbSpace(e.target.value)}
                        className="w-full rounded-lg border border-slate-300 px-3 py-2"
                      />
                    </div>
                  </>
                )}
              </div>

              <div className="flex justify-end">
                <button
                  type="submit"
                  disabled={busy || providers.length === 0}
                  className="rounded-lg bg-blue-600 px-4 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-40"
                >
                  保存待验证模型
                </button>
              </div>
            </form>
          )}

          {/* 筛选条 */}
          <div className="flex flex-wrap items-center gap-3 text-xs">
            <select
              aria-label="按能力筛选"
              value={capFilter}
              onChange={(e) => setCapFilter(e.target.value)}
              className="rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-slate-700"
            >
              <option value="all">全部能力</option>
              {(Object.keys(CAPABILITY_LABELS) as ModelCapability[]).map((cap) => (
                <option key={cap} value={cap}>
                  {CAPABILITY_LABELS[cap]}
                </option>
              ))}
            </select>
            <select
              aria-label="按状态筛选"
              value={statusFilter}
              onChange={(e) => setStatusFilter(e.target.value)}
              className="rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-slate-700"
            >
              <option value="all">全部状态</option>
              <option value="enabled">已启用</option>
              <option value="pending_verify">待验证</option>
              <option value="disabled">已验证未启用</option>
            </select>
            <div className="relative flex-1 min-w-48 max-w-xs">
              <Search className="w-3.5 h-3.5 text-slate-400 absolute left-3 top-2.5" />
              <input
                value={searchQuery}
                onChange={(e) => setSearchQuery(e.target.value)}
                placeholder="按显示名称或上游模型 ID 搜索"
                className="w-full rounded-lg border border-slate-200 bg-white pl-8 pr-3 py-1.5 text-xs"
              />
            </div>
          </div>

          <div className="rounded-xl border border-slate-200 bg-white overflow-x-auto">
            <table className="w-full text-left text-xs">
              <thead className="bg-slate-50 text-slate-600 border-b border-slate-200">
                <tr>
                  <th className="px-4 py-3 font-medium">显示名称 / 上游模型 ID</th>
                  <th className="px-4 py-3 font-medium">供应商</th>
                  <th className="px-4 py-3 font-medium">能力</th>
                  <th className="px-4 py-3 font-medium">范围与引用</th>
                  <th className="px-4 py-3 font-medium">状态</th>
                  <th className="px-4 py-3 font-medium text-right">操作</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100">
                {filteredModels.length === 0 ? (
                  <tr>
                    <td colSpan={6} className="px-4 py-8 text-center text-slate-500">
                      当前条件下暂无模型目录项。请先配置供应商连接并添加模型。
                    </td>
                  </tr>
                ) : (
                  filteredModels.map((m) => (
                    <tr key={m.id} className="hover:bg-slate-50/70">
                      <td className="px-4 py-3">
                        <div className="font-medium text-slate-900">{m.display_name}</div>
                        <div className="font-mono text-slate-500">{m.upstream_model_id}</div>
                      </td>
                      <td className="px-4 py-3 text-slate-700">{m.provider_name}</td>
                      <td className="px-4 py-3">
                        <div className="flex flex-wrap gap-1">
                          {m.capabilities.map((c) => (
                            <span
                              key={c}
                              className="rounded border border-slate-200 bg-slate-50 px-1.5 py-0.5 text-[11px] text-slate-700"
                            >
                              {CAPABILITY_LABELS[c]}
                            </span>
                          ))}
                        </div>
                      </td>
                      <td className="px-4 py-3 text-slate-600">
                        <div>{m.scope === "tenant" ? "全租户" : `限定 ${m.project_ids.length} 个项目`}</div>
                        {m.route_references.length > 0 && (
                          <div className="text-[11px] text-blue-700">
                            路由引用：{m.route_references.join(", ")}
                          </div>
                        )}
                      </td>
                      <td className="px-4 py-3">
                        <span
                          className={`inline-flex rounded-full border px-2 py-0.5 font-medium ${badgeClass(
                            m.enabled
                              ? "emerald"
                              : m.is_verified_current
                                ? "blue"
                                : "amber",
                          )}`}
                        >
                          {m.enabled
                            ? "已启用"
                            : m.is_verified_current
                              ? "已验证未启用"
                              : "待验证"}
                        </span>
                      </td>
                      <td className="px-4 py-3 text-right">
                        <div className="inline-flex items-center gap-1.5">
                          <button
                            type="button"
                            disabled={busy}
                            onClick={() => void handleCheckModel(m)}
                            className="rounded border border-slate-200 bg-white px-2.5 py-1 text-slate-700 hover:bg-slate-50"
                          >
                            能力探测
                          </button>
                          {projectId && m.enabled && m.is_verified_current && m.capabilities.includes("chat") &&
                            (m.scope === "tenant" || m.project_ids.includes(projectId)) && (
                              <button type="button" className="rounded border px-2.5 py-1" onClick={() => setBenchmarkId(m.id)}>
                                基准评测
                              </button>
                          )}
                          <button
                            type="button"
                            disabled={busy}
                            onClick={() => void handleToggleModel(m)}
                            className="rounded border border-blue-200 bg-blue-50 px-2.5 py-1 font-medium text-blue-700 hover:bg-blue-100"
                          >
                            {m.enabled ? "停用" : "启用"}
                          </button>
                          <button
                            type="button"
                            disabled={busy}
                            onClick={() => void handleRenameModel(m)}
                            className="rounded border border-slate-200 bg-white px-2 py-1 text-slate-600 hover:bg-slate-50"
                          >
                            改名
                          </button>
                        </div>
                      </td>
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          </div>
        </div>
      ) : tab === "providers" ? (
        <div className="space-y-4">
          {showAddProvider && (
            <form
              onSubmit={handleCreateProvider}
              className="rounded-xl border border-blue-200 bg-white p-5 space-y-4"
            >
              <div className="flex items-center justify-between">
                <h3 className="text-sm font-semibold text-slate-900">
                  添加供应商连接（密钥仅云端加密存储，永不回显）
                </h3>
                <button
                  type="button"
                  onClick={() => setShowAddProvider(false)}
                  className="text-xs text-slate-500 hover:text-slate-800"
                >
                  关闭
                </button>
              </div>
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-3 text-xs">
                <div>
                  <label htmlFor="prov-name" className="block font-medium text-slate-700 mb-1">
                    连接名称
                  </label>
                  <input
                    id="prov-name"
                    required
                    value={provName}
                    onChange={(e) => setProvName(e.target.value)}
                    placeholder="例如 企业 AI 网关"
                    className="w-full rounded-lg border border-slate-300 px-3 py-2"
                  />
                </div>
                <div>
                  <label htmlFor="prov-type" className="block font-medium text-slate-700 mb-1">
                    服务商类型
                  </label>
                  <select
                    id="prov-type"
                    value={provType}
                    onChange={(e) => setProvType(e.target.value)}
                    className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2"
                  >
                    <option value="openai_compatible">OpenAI 兼容网关</option>
                    <option value="anthropic">Anthropic</option>
                    <option value="google_gemini">Google Gemini</option>
                    <option value="deepseek">DeepSeek 原生</option>
                    <option value="openrouter">OpenRouter 原生</option>
                    <option value="ollama">Ollama 原生</option>
                    <option value="vllm_private">企业云私有 vLLM</option>
                  </select>
                </div>
                <div>
                  <label htmlFor="prov-url" className="block font-medium text-slate-700 mb-1">
                    上游服务地址 (HTTPS)
                  </label>
                  <input
                    id="prov-url"
                    required
                    value={provUrl}
                    onChange={(e) => setProvUrl(e.target.value)}
                    placeholder="https://api.example.com/"
                    className="w-full rounded-lg border border-slate-300 px-3 py-2"
                  />
                </div>
                <div>
                  <label htmlFor="prov-access" className="block font-medium text-slate-700 mb-1">
                    网络通道
                  </label>
                  <select
                    id="prov-access"
                    value={provAccess}
                    onChange={(e) => setProvAccess(e.target.value as "public" | "cloud_vpc")}
                    className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2"
                  >
                    <option value="public">公网服务商</option>
                    <option value="cloud_vpc">企业云 VPC 私有接入</option>
                  </select>
                </div>
                <div className="sm:col-span-2">
                  <label htmlFor="prov-key" className="block font-medium text-slate-700 mb-1">
                    API 密钥（仅写不读，采用 AES-256-GCM 加密）
                  </label>
                  <input
                    id="prov-key"
                    type="password"
                    value={provKey}
                    onChange={(e) => setProvKey(e.target.value)}
                    placeholder="留空表示无鉴权私网端点或稍后轮换写入"
                    className="w-full rounded-lg border border-slate-300 px-3 py-2"
                  />
                </div>
              </div>
              <div className="flex justify-end">
                <button
                  type="submit"
                  disabled={busy}
                  className="rounded-lg bg-blue-600 px-4 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-40"
                >
                  保存供应商连接
                </button>
              </div>
            </form>
          )}

          <div className="space-y-3">
            {providers.length === 0 ? (
              <div className="rounded-xl border border-dashed border-slate-300 bg-white p-10 text-center text-sm text-slate-500">
                暂无供应商连接，请点击右上角「添加供应商」。
              </div>
            ) : (
              providers.map((p) => (
                <div
                  key={p.id}
                  className="rounded-xl border border-slate-200 bg-white p-5 flex flex-wrap items-center justify-between gap-4"
                >
                  <div className="space-y-1">
                    <div className="flex items-center gap-2 flex-wrap">
                      <Cpu className="w-4 h-4 text-slate-500" />
                      <span className="font-semibold text-slate-900">{p.name}</span>
                      <span className="rounded-full border border-slate-200 bg-slate-50 px-2 py-0.5 text-xs text-slate-600">
                        {p.access_mode === "cloud_vpc" ? "企业云私有" : "公网"} · {p.provider_type}
                      </span>
                      <span
                        className={`rounded-full border px-2 py-0.5 text-xs font-medium ${badgeClass(
                          p.revoked_at ? "rose" : p.key_present ? "emerald" : "amber",
                        )}`}
                      >
                        {p.revoked_at
                          ? "密钥已紧急吊销"
                          : p.key_present
                            ? "密钥已配置（仅写不读）"
                            : "密钥未配置"}
                      </span>
                      <span
                        className={`rounded-full border px-2 py-0.5 text-xs font-medium ${badgeClass(
                          p.enabled ? "emerald" : "neutral",
                        )}`}
                      >
                        {p.enabled ? "已启用" : "已停用"}
                      </span>
                    </div>
                    <div className="text-xs text-slate-500">
                      <span className="font-mono">{p.base_url}</span> · 已启用模型 {p.enabled_model_count}{" "}
                      个 · 最近检测：
                      {p.last_check.status === "succeeded"
                        ? `成功 (${p.last_check.latency_ms ?? 0}ms)`
                        : p.last_check.status === "failed"
                          ? `失败 (${p.last_check.reason_code ?? "ERROR"})`
                          : "未检测"}{" "}
                      · 更新于 {formatDateTime(p.updated_at)}
                    </div>
                  </div>
                  <div className="flex flex-wrap items-center gap-2 text-xs">
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void handleCheckProvider(p)}
                      className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-slate-700 hover:bg-slate-50"
                    >
                      <Activity className="w-3.5 h-3.5" />
                      测试连接
                    </button>
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void handleRotateKey(p)}
                      className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-slate-700 hover:bg-slate-50"
                    >
                      <KeyRound className="w-3.5 h-3.5" />
                      替换密钥
                    </button>
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void handleToggleProvider(p)}
                      className="rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-slate-700 hover:bg-slate-50"
                    >
                      {p.enabled ? "停用" : "启用"}
                    </button>
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void handleRevokeKey(p)}
                      className="inline-flex items-center gap-1 rounded-lg border border-rose-200 bg-rose-50 px-3 py-1.5 font-medium text-rose-700 hover:bg-rose-100"
                    >
                      <ShieldAlert className="w-3.5 h-3.5" />
                      紧急吊销
                    </button>
                  </div>
                </div>
              ))
            )}
          </div>
        </div>
      ) : (
        /* 默认路由标签：六类工作负载主备配置 */
        <div className="space-y-4">
          <div className="rounded-xl border border-slate-200 bg-white overflow-x-auto">
            <table className="w-full text-left text-xs">
              <thead className="bg-slate-50 text-slate-600 border-b border-slate-200">
                <tr>
                  <th className="px-4 py-3 font-medium">工作负载</th>
                  <th className="px-4 py-3 font-medium">主模型（需启用、已验证、全租户范围）</th>
                  <th className="px-4 py-3 font-medium">备选模型（不可与主模型相同）</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100">
                {draftRoutes.map((route) => {
                  const meta = PROFILE_META[route.profile];
                  const compatibleModels = models.filter(
                    (m) =>
                      m.enabled &&
                      m.is_verified_current &&
                      m.scope === "tenant" &&
                      m.capabilities.includes(meta.requiredCap),
                  );
                  const fallbackCandidates = compatibleModels.filter(
                    (m) => m.id !== route.primary_model_id,
                  );
                  return (
                    <tr key={route.profile}>
                      <td className="px-4 py-3.5">
                        <div className="font-semibold text-slate-900">
                          {meta.label}{" "}
                          <span className="font-mono text-slate-400">({route.profile})</span>
                        </div>
                        <div className="text-slate-500 mt-0.5">{meta.desc}</div>
                      </td>
                      <td className="px-4 py-3.5">
                        <select
                          aria-label={`${route.profile} 主模型`}
                          value={route.primary_model_id ?? ""}
                          onChange={(e) =>
                            updateDraftRoute(route.profile, "primary_model_id", e.target.value)
                          }
                          className="w-full max-w-xs rounded-lg border border-slate-300 bg-white px-3 py-1.5"
                        >
                          <option value="">
                            {compatibleModels.length === 0 ? "无匹配可用模型（空态）" : "未配置"}
                          </option>
                          {compatibleModels.map((m) => (
                            <option key={m.id} value={m.id}>
                              {m.display_name} ({m.provider_name})
                            </option>
                          ))}
                        </select>
                      </td>
                      <td className="px-4 py-3.5">
                        <select
                          aria-label={`${route.profile} 备选模型`}
                          disabled={!route.primary_model_id}
                          value={route.fallback_model_id ?? ""}
                          onChange={(e) =>
                            updateDraftRoute(route.profile, "fallback_model_id", e.target.value)
                          }
                          className="w-full max-w-xs rounded-lg border border-slate-300 bg-white px-3 py-1.5 disabled:opacity-40"
                        >
                          <option value="">不设置备选</option>
                          {fallbackCandidates.map((m) => (
                            <option key={m.id} value={m.id}>
                              {m.display_name} ({m.provider_name})
                            </option>
                          ))}
                        </select>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
          <p className="text-xs text-slate-500">
            说明：限制给指定项目的模型不作为租户全局默认；长任务按启动快照执行，不自动跳到编辑后的最新路由；紧急吊销密钥对新调用即时生效。
          </p>
        </div>
      )}
    </div>
  );
}
