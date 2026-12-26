import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  Brain,
  Plus,
  Search,
  Pin,
  PinOff,
  Pencil,
  Trash2,
  Archive,
  RotateCcw,
  Share2,
  Sparkles,
  RefreshCw,
  X,
  CheckCircle2,
  AlertTriangle,
  Cpu,
  ShieldCheck,
  ChevronLeft,
  ChevronRight,
} from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import { badgeClass, formatDateTime } from "../../lib/labels";
import type {
  ActiveEmbeddingStatus,
  DeviceAgentRun,
  ListMemoriesResponse,
  LongTermMemoryItem,
  MemoryModule,
  MemoryPermissions,
  MemoryScope,
  MemoryScopeCounts,
  MemoryStatus,
  MemoryType,
  SearchMemoriesResponse,
} from "../../lib/types";

interface MemoriesFeatureProps {
  api: WorkbenchApiClient;
  tenantId: string;
  projectId: string | null;
  projectName: string | null;
}

type MemoryTab = "project" | "tenant" | "user" | "rrf_search";

const MEMORY_TYPE_META: Record<
  MemoryType,
  { label: string; desc: string; tone: "blue" | "amber" | "emerald" }
> = {
  semantic: {
    label: "业务与架构规范",
    desc: "业务规则、表结构、接口契约与红线约束",
    tone: "blue",
  },
  episodic: {
    label: "排障与测试教训",
    desc: "历史根因、回归失败经验与已知缺陷规避",
    tone: "amber",
  },
  procedural: {
    label: "设备与工具技巧",
    desc: "跨端操控技巧、定位策略与工具调用诀窍",
    tone: "emerald",
  },
};

const MODULE_LABELS: Record<MemoryModule, string> = {
  general: "通用",
  test: "跨端测试",
  requirements: "需求与用例",
  ops: "线上排障",
  dev: "AI 编码",
};

const SCOPE_LABELS: Record<MemoryScope, { label: string; tone: "blue" | "neutral" | "emerald" }> = {
  project: { label: "项目共享", tone: "blue" },
  tenant: { label: "租户全局", tone: "emerald" },
  user: { label: "仅本人私有", tone: "neutral" },
};

const STATUS_LABELS: Record<MemoryStatus, { label: string; tone: "emerald" | "neutral" | "amber" }> =
  {
    active: { label: "生效中", tone: "emerald" },
    archived: { label: "已归档", tone: "neutral" },
    superseded: { label: "已被覆盖", tone: "amber" },
  };

export function MemoriesFeature({
  api,
  tenantId,
  projectId,
  projectName,
}: MemoriesFeatureProps) {
  const [activeTab, setActiveTab] = useState<MemoryTab>(projectId ? "project" : "user");
  const [typeFilter, setTypeFilter] = useState<MemoryType | "all">("all");
  const [moduleFilter, setModuleFilter] = useState<MemoryModule | "all">("all");
  const [statusFilter, setStatusFilter] = useState<MemoryStatus | "all">("active");
  const [keyword, setKeyword] = useState("");
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(8);

  const [listData, setListData] = useState<ListMemoriesResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);

  // RRF Hybrid Search Sandbox
  const [rrfQuery, setRrfQuery] = useState("");
  const [rrfScope, setRrfScope] = useState<MemoryScope | "all">("all");
  const [rrfSearching, setRrfSearching] = useState(false);
  const [rrfResult, setRrfResult] = useState<SearchMemoriesResponse | null>(null);

  // Create / Edit Slide-over Drawer
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [editingItem, setEditingItem] = useState<LongTermMemoryItem | null>(null);
  const [formScope, setFormScope] = useState<MemoryScope>(projectId ? "project" : "user");
  const [formType, setFormType] = useState<MemoryType>("semantic");
  const [formModule, setFormModule] = useState<MemoryModule>("test");
  const [formTitle, setFormTitle] = useState("");
  const [formContent, setFormContent] = useState("");
  const [formTags, setFormTags] = useState("");
  const [formImportance, setFormImportance] = useState(0.8);
  const [formPinned, setFormPinned] = useState(false);
  const [formDedup, setFormDedup] = useState(true);
  const [saving, setSaving] = useState(false);

  // Extract from Run Modal
  const [extractOpen, setExtractOpen] = useState(false);
  const [recentRuns, setRecentRuns] = useState<DeviceAgentRun[]>([]);
  const [selectedRunId, setSelectedRunId] = useState("");
  const [extractScope, setExtractScope] = useState<MemoryScope>("user");
  const [extracting, setExtracting] = useState(false);

  // Switch tab safely if project changes
  useEffect(() => {
    setPage(1);
    setRrfResult(null);
    if (!projectId && activeTab === "project") {
      setActiveTab("user");
    }
  }, [tenantId, projectId]);

  const loadList = useCallback(
    async (signal?: AbortSignal) => {
      if (activeTab === "rrf_search") {
        // Still refresh embedding status / scope counts cleanly
        try {
          const res = await api.listMemories(
            tenantId,
            projectId,
            { scope: "all", status: "active", page: 1, page_size: 1 },
            signal,
          );
          if (!signal?.aborted) {
            setListData((prev) =>
              prev
                ? {
                    ...prev,
                    scope_counts: res.scope_counts,
                    embedding_status: res.embedding_status,
                    permissions: res.permissions,
                  }
                : res,
            );
          }
        } catch {
          // ignore background refresh error
        }
        return;
      }

      setLoading(true);
      setErrorMsg(null);
      try {
        const res = await api.listMemories(
          tenantId,
          projectId,
          {
            scope: activeTab,
            memory_type: typeFilter,
            module: moduleFilter,
            status: statusFilter,
            q: keyword,
            page,
            page_size: pageSize,
          },
          signal,
        );
        if (!signal?.aborted) {
          setListData(res);
        }
      } catch (err) {
        if (!signal?.aborted) {
          setErrorMsg(err instanceof ApiClientError ? err.message : "读取长期记忆库失败");
        }
      } finally {
        if (!signal?.aborted) {
          setLoading(false);
        }
      }
    },
    [api, tenantId, projectId, activeTab, typeFilter, moduleFilter, statusFilter, keyword, page, pageSize],
  );

  useEffect(() => {
    const controller = new AbortController();
    void loadList(controller.signal);
    return () => controller.abort();
  }, [loadList]);

  const permissions: MemoryPermissions = listData?.permissions ?? {
    can_create_user: true,
    can_create_project: Boolean(projectId),
    can_create_tenant: false,
    can_manage_project_all: false,
    can_manage_tenant_all: false,
  };
  const counts: MemoryScopeCounts = listData?.scope_counts ?? {
    project: 0,
    tenant: 0,
    user: 0,
  };
  const embStatus: ActiveEmbeddingStatus | null = listData?.embedding_status ?? null;

  function openCreateDrawer() {
    setEditingItem(null);
    const defaultScope: MemoryScope =
      activeTab === "tenant" && permissions.can_create_tenant
        ? "tenant"
        : activeTab === "project" && permissions.can_create_project
          ? "project"
          : permissions.can_create_project && activeTab !== "user"
            ? "project"
            : "user";
    setFormScope(defaultScope);
    setFormType("semantic");
    setFormModule("test");
    setFormTitle("");
    setFormContent("");
    setFormTags("");
    setFormImportance(0.8);
    setFormPinned(false);
    setFormDedup(true);
    setDrawerOpen(true);
  }

  function openEditDrawer(item: LongTermMemoryItem) {
    setEditingItem(item);
    setFormScope(item.scope);
    setFormType(item.memory_type);
    setFormModule(item.module);
    setFormTitle(item.title);
    setFormContent(item.content);
    setFormTags(item.tags.join(", "));
    setFormImportance(item.importance_score);
    setFormPinned(item.is_pinned);
    setDrawerOpen(true);
  }

  async function handleSaveMemory(e: FormEvent) {
    e.preventDefault();
    setSaving(true);
    setErrorMsg(null);
    setNotice(null);
    const parsedTags = formTags
      .split(/[,，、\s]+/)
      .map((t) => t.trim())
      .filter(Boolean);
    try {
      if (editingItem) {
        await api.updateMemory(tenantId, projectId, editingItem.id, {
          title: formTitle.trim(),
          content: formContent.trim(),
          module: formModule,
          memory_type: formType,
          tags: parsedTags,
          importance_score: formImportance,
          is_pinned: formPinned,
        });
        setNotice(`已更新长期记忆「${formTitle.trim() || editingItem.title}」并重新生成向量索引。`);
      } else {
        const res = await api.createMemory(tenantId, projectId, {
          scope: formScope,
          module: formModule,
          memory_type: formType,
          title: formTitle.trim(),
          content: formContent.trim(),
          tags: parsedTags,
          importance_score: formImportance,
          is_pinned: formPinned,
          dedup_on_conflict: formDedup,
        });
        const dedupMsg =
          res.dedup_action === "superseded"
            ? `检测到高相似旧记忆（余弦 ${res.dedup_similarity ?? "≥0.88"}），已自动以新记忆覆盖旧条目 ${res.superseded_memory_id}。`
            : "已通过云端向量化入库并加入混合召回索引。";
        const redMsg = res.secret_redacted ? "（已自动脱敏其中疑似密钥/密码字段）" : "";
        setNotice(`已新增长期记忆「${res.memory.title}」：${dedupMsg}${redMsg}`);
        if (activeTab !== "rrf_search" && activeTab !== formScope) {
          setActiveTab(formScope);
        }
      }
      setDrawerOpen(false);
      await loadList();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "保存长期记忆失败");
    } finally {
      setSaving(false);
    }
  }

  async function handleTogglePin(item: LongTermMemoryItem) {
    setBusyId(item.id);
    setErrorMsg(null);
    setNotice(null);
    try {
      await api.updateMemory(tenantId, projectId, item.id, {
        is_pinned: !item.is_pinned,
      });
      setNotice(
        !item.is_pinned
          ? `已将「${item.title}」设为置顶必召回红线记忆。`
          : `已取消「${item.title}」的置顶必召回标记。`,
      );
      await loadList();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "切换置顶状态失败");
    } finally {
      setBusyId(null);
    }
  }

  async function handleToggleArchive(item: LongTermMemoryItem) {
    setBusyId(item.id);
    setErrorMsg(null);
    setNotice(null);
    const nextStatus: MemoryStatus = item.status === "archived" ? "active" : "archived";
    try {
      await api.updateMemory(tenantId, projectId, item.id, { status: nextStatus });
      setNotice(
        nextStatus === "archived"
          ? `已归档过时记忆「${item.title}」（不再参与 Agent 召回）。`
          : `已恢复记忆「${item.title}」为生效状态。`,
      );
      await loadList();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "更新记忆状态失败");
    } finally {
      setBusyId(null);
    }
  }

  async function handlePromote(item: LongTermMemoryItem) {
    if (!projectId) return;
    setBusyId(item.id);
    setErrorMsg(null);
    setNotice(null);
    try {
      const res = await api.promoteMemoryToProject(projectId, item.id);
      setNotice(
        `已显式共享「${res.memory.title}」至当前项目共享记忆库（${
          res.dedup_action === "superseded" ? "已自动合并覆盖相似条目" : "新条目已入库"
        }）。`,
      );
      await loadList();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "共享至项目记忆库失败");
    } finally {
      setBusyId(null);
    }
  }

  async function handleDelete(item: LongTermMemoryItem) {
    setBusyId(item.id);
    setErrorMsg(null);
    setNotice(null);
    try {
      await api.deleteMemory(tenantId, projectId, item.id);
      setNotice(`已永久删除长期记忆「${item.title}」。`);
      await loadList();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "删除长期记忆失败");
    } finally {
      setBusyId(null);
    }
  }

  async function handleRunRrfSearch(e: FormEvent) {
    e.preventDefault();
    if (!rrfQuery.trim()) return;
    setRrfSearching(true);
    setErrorMsg(null);
    try {
      const res = await api.searchMemories(tenantId, projectId, {
        q: rrfQuery.trim(),
        scope: rrfScope,
        limit: 8,
        record_access: false,
      });
      setRrfResult(res);
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "混合检索失败");
    } finally {
      setRrfSearching(false);
    }
  }

  async function openExtractModal() {
    if (!projectId) return;
    setExtractOpen(true);
    setExtractScope("user");
    try {
      const runs = await api.listDeviceAgentRuns(projectId);
      setRecentRuns(runs.slice(0, 15));
      if (runs.length > 0) {
        setSelectedRunId(runs[0].id);
      }
    } catch {
      setRecentRuns([]);
    }
  }

  async function handleExtractFromRun(e: FormEvent) {
    e.preventDefault();
    if (!projectId || !selectedRunId) return;
    setExtracting(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      const res = await api.extractMemoriesFromRun(projectId, selectedRunId, extractScope);
      setExtractOpen(false);
      setNotice(
        `已从运行 ${res.run_id} 异步提炼并向量化入库 ${res.extracted_count} 条长期记忆（作用范围：${SCOPE_LABELS[extractScope].label}）。`,
      );
      setActiveTab(extractScope);
      await loadList();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "从运行任务提炼记忆失败");
    } finally {
      setExtracting(false);
    }
  }

  const totalPages = listData ? Math.max(1, Math.ceil(listData.total / listData.page_size)) : 1;

  return (
    <div className="space-y-6">
      {/* 顶部标题、向量引擎状态与主操作 */}
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div>
          <h2 className="text-xl font-semibold text-slate-900 flex items-center gap-2">
            <Brain className="w-5 h-5 text-blue-600" />
            长期记忆库
          </h2>
          <p className="text-sm text-slate-500 mt-1">
            基于 PostgreSQL <span className="font-mono text-xs">pgvector halfvec(1536)</span> +
            中文双字/BM25 倒数秩融合（RRF），在严格用户级与租户 RLS
            边界内为云端 Agent 沉淀跨会话复利经验。
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={() => void loadList()}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-2 text-xs font-medium text-slate-700 hover:bg-slate-50"
          >
            <RefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
            刷新
          </button>
          {projectId && (
            <button
              type="button"
              onClick={() => void openExtractModal()}
              className="inline-flex items-center gap-1.5 rounded-lg border border-indigo-200 bg-indigo-50 px-3 py-2 text-xs font-medium text-indigo-700 hover:bg-indigo-100"
            >
              <Sparkles className="w-3.5 h-3.5" />
              从运行任务提炼记忆
            </button>
          )}
          <button
            type="button"
            onClick={openCreateDrawer}
            className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-2 text-xs font-medium text-white hover:bg-blue-700"
          >
            <Plus className="w-3.5 h-3.5" />
            手动新增记忆规范
          </button>
        </div>
      </div>

      {/* 向量索引引擎与权限边界状态栏 */}
      <div className="rounded-xl border border-slate-200 bg-white px-4 py-3 flex flex-wrap items-center justify-between gap-3 text-xs">
        <div className="flex flex-wrap items-center gap-3">
          <span
            className={`inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 font-medium ${badgeClass(
              embStatus?.live_enabled ? "emerald" : "amber",
            )}`}
          >
            <Cpu className="w-3.5 h-3.5" />
            {embStatus?.live_enabled
              ? `真实向量模型生效：${embStatus.model_name}`
              : "未配置 Embedding 模型（当前使用词法特征空间）"}
          </span>
          {embStatus && (
            <span className="text-slate-600 font-mono">
              空间：{embStatus.embedding_space_id} · 原始 {embStatus.original_dimensions} 维 →{" "}
              halfvec({embStatus.stored_dimensions})
              {embStatus.provider_name ? ` · 供应商 ${embStatus.provider_name}` : ""}
            </span>
          )}
        </div>
        <div className="inline-flex items-center gap-1.5 text-slate-500">
          <ShieldCheck className="w-3.5 h-3.5 text-emerald-600" />
          个人记忆仅本人可见；项目记忆仅当前项目授权成员检索；去重阈值余弦 &gt; 0.88
        </div>
      </div>

      {notice && (
        <div
          role="status"
          className="rounded-lg border border-emerald-200 bg-emerald-50 px-4 py-2.5 text-xs text-emerald-800 flex items-center justify-between gap-2"
        >
          <span className="inline-flex items-center gap-2">
            <CheckCircle2 className="w-4 h-4 shrink-0" />
            {notice}
          </span>
          <button
            type="button"
            onClick={() => setNotice(null)}
            className="text-emerald-700 hover:underline"
          >
            关闭
          </button>
        </div>
      )}

      {errorMsg && (
        <div
          role="alert"
          className="rounded-lg border border-rose-200 bg-rose-50 px-4 py-2.5 text-xs text-rose-700 flex items-center justify-between gap-2"
        >
          <span className="inline-flex items-center gap-2">
            <AlertTriangle className="w-4 h-4 shrink-0" />
            {errorMsg}
          </span>
          <button
            type="button"
            onClick={() => setErrorMsg(null)}
            className="text-rose-700 hover:underline"
          >
            关闭
          </button>
        </div>
      )}

      {/* 作用域一级 Tabs + 混合检索沙盒 */}
      <div className="border-b border-slate-200 flex flex-wrap items-center gap-1">
        {projectId && (
          <button
            type="button"
            onClick={() => {
              setActiveTab("project");
              setPage(1);
            }}
            className={`px-4 py-2.5 text-sm font-medium border-b-2 transition ${
              activeTab === "project"
                ? "border-blue-600 text-blue-700"
                : "border-transparent text-slate-600 hover:text-slate-900"
            }`}
          >
            项目共享记忆（{counts.project}）
          </button>
        )}
        <button
          type="button"
          onClick={() => {
            setActiveTab("tenant");
            setPage(1);
          }}
          className={`px-4 py-2.5 text-sm font-medium border-b-2 transition ${
            activeTab === "tenant"
              ? "border-blue-600 text-blue-700"
              : "border-transparent text-slate-600 hover:text-slate-900"
          }`}
        >
          租户全局规范（{counts.tenant}）
        </button>
        <button
          type="button"
          onClick={() => {
            setActiveTab("user");
            setPage(1);
          }}
          className={`px-4 py-2.5 text-sm font-medium border-b-2 transition ${
            activeTab === "user"
              ? "border-blue-600 text-blue-700"
              : "border-transparent text-slate-600 hover:text-slate-900"
          }`}
        >
          我的个人记忆（{counts.user}）
        </button>
        <button
          type="button"
          onClick={() => setActiveTab("rrf_search")}
          className={`inline-flex items-center gap-1.5 px-4 py-2.5 text-sm font-medium border-b-2 transition ${
            activeTab === "rrf_search"
              ? "border-indigo-600 text-indigo-700"
              : "border-transparent text-slate-600 hover:text-slate-900"
          }`}
        >
          <Search className="w-3.5 h-3.5" />
          RRF 混合检索调试
        </button>
      </div>

      {/* Tab 4：RRF 双路混合检索与 <long_term_memory> 注入预览 */}
      {activeTab === "rrf_search" ? (
        <div className="space-y-4">
          <form
            onSubmit={handleRunRrfSearch}
            className="rounded-xl border border-slate-200 bg-white p-4 flex flex-wrap items-center gap-3"
          >
            <div className="flex-1 min-w-[260px] relative">
              <Search className="w-4 h-4 text-slate-400 absolute left-3 top-2.5" />
              <input
                value={rrfQuery}
                onChange={(e) => setRrfQuery(e.target.value)}
                placeholder="输入业务场景、错误码（如 ERR_PAY_9012）或语义描述，模拟 Agent 混合召回..."
                className="w-full rounded-lg border border-slate-300 pl-9 pr-3 py-2 text-sm focus:outline-none focus:border-indigo-500"
              />
            </div>
            <select
              value={rrfScope}
              onChange={(e) => setRrfScope(e.target.value as MemoryScope | "all")}
              className="rounded-lg border border-slate-300 px-3 py-2 text-xs text-slate-700 bg-white"
            >
              <option value="all">全部授权作用域</option>
              {projectId && <option value="project">仅项目共享</option>}
              <option value="tenant">仅租户全局</option>
              <option value="user">仅个人私有</option>
            </select>
            <button
              type="submit"
              disabled={rrfSearching || !rrfQuery.trim()}
              className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-4 py-2 text-xs font-medium text-white hover:bg-indigo-700 disabled:opacity-50"
            >
              <Search className="w-3.5 h-3.5" />
              {rrfSearching ? "向量化并双路召回中..." : "执行 RRF 混合检索"}
            </button>
          </form>

          {rrfResult && (
            <div className="grid grid-cols-1 lg:grid-cols-12 gap-5">
              <div className="lg:col-span-7 space-y-3">
                <div className="text-xs font-semibold text-slate-700">
                  召回命中（{rrfResult.hits.length} 条，按 0.65 相关性 + 0.20 重要度 + 0.15
                  时间衰减 + 置顶加权排序）
                </div>
                {rrfResult.hits.length === 0 ? (
                  <div className="rounded-xl border border-slate-200 bg-white p-6 text-center text-xs text-slate-500">
                    在当前授权作用域内未命中相关记忆，可先新增记忆规范后再次检索。
                  </div>
                ) : (
                  rrfResult.hits.map((hit, idx) => {
                    const tm = MEMORY_TYPE_META[hit.memory.memory_type];
                    const sm = SCOPE_LABELS[hit.memory.scope];
                    return (
                      <div
                        key={hit.memory.id}
                        className="rounded-xl border border-slate-200 bg-white p-4 space-y-2.5"
                      >
                        <div className="flex flex-wrap items-center justify-between gap-2">
                          <div className="flex flex-wrap items-center gap-1.5">
                            <span className="inline-flex items-center justify-center w-5 h-5 rounded-full bg-indigo-50 text-indigo-700 text-[11px] font-bold">
                              {idx + 1}
                            </span>
                            <span className="text-sm font-semibold text-slate-900">
                              {hit.memory.title}
                            </span>
                            {hit.memory.is_pinned && (
                              <span className="inline-flex items-center gap-1 rounded-full border border-rose-200 bg-rose-50 px-2 py-0.5 text-[11px] font-medium text-rose-700">
                                <Pin className="w-3 h-3" />
                                置顶必召回
                              </span>
                            )}
                            <span
                              className={`inline-flex rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(tm.tone)}`}
                            >
                              {tm.label}
                            </span>
                            <span
                              className={`inline-flex rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(sm.tone)}`}
                            >
                              {sm.label}
                            </span>
                          </div>
                          <span className="font-mono text-xs font-semibold text-indigo-700 bg-indigo-50 border border-indigo-200 rounded-md px-2 py-0.5">
                            综合分 {hit.scores.final_score.toFixed(3)}
                          </span>
                        </div>
                        <p className="text-xs text-slate-700 whitespace-pre-wrap leading-relaxed">
                          {hit.memory.content}
                        </p>
                        <div className="flex flex-wrap items-center gap-2 pt-1 text-[11px] font-mono text-slate-500">
                          <span>
                            向量余弦：
                            {hit.scores.vector_similarity !== null
                              ? hit.scores.vector_similarity.toFixed(3)
                              : "—"}
                          </span>
                          <span>·</span>
                          <span>
                            BM25/CJK：
                            {hit.scores.lexical_score !== null
                              ? hit.scores.lexical_score.toFixed(3)
                              : "—"}
                          </span>
                          <span>·</span>
                          <span>RRF：{hit.scores.rrf_score.toFixed(4)}</span>
                          <span>·</span>
                          <span>时间衰减：{hit.scores.time_decay.toFixed(2)}</span>
                          <span>·</span>
                          <span>命中通道：{hit.scores.matched_via.join(" + ") || "—"}</span>
                        </div>
                      </div>
                    );
                  })
                )}
              </div>

              <div className="lg:col-span-5">
                <div className="rounded-xl border border-slate-200 bg-slate-950 text-slate-100 p-4 space-y-2.5 sticky top-4">
                  <div className="flex items-center justify-between">
                    <span className="text-xs font-semibold text-sky-300">
                      Agent System Prompt 实际注入预览
                    </span>
                    <span className="text-[11px] text-slate-400 font-mono">
                      Top-5 &lt;long_term_memory&gt;
                    </span>
                  </div>
                  <pre className="text-[11px] font-mono text-slate-200 whitespace-pre-wrap leading-relaxed max-h-[520px] overflow-y-auto">
                    {rrfResult.injected_prompt_preview || "（未命中记忆，不会向 Prompt 注入空块）"}
                  </pre>
                </div>
              </div>
            </div>
          )}
        </div>
      ) : (
        /* Tabs 1-3：按作用域分页管理的长期记忆列表 */
        <div className="space-y-4">
          {/* 筛选工具栏 */}
          <div className="rounded-xl border border-slate-200 bg-white p-3.5 flex flex-wrap items-center gap-2.5">
            <div className="flex-1 min-w-[220px] relative">
              <Search className="w-3.5 h-3.5 text-slate-400 absolute left-3 top-2.5" />
              <input
                value={keyword}
                onChange={(e) => {
                  setKeyword(e.target.value);
                  setPage(1);
                }}
                placeholder="搜索记忆标题或正文关键词..."
                className="w-full rounded-lg border border-slate-200 pl-8 pr-3 py-1.5 text-xs focus:outline-none focus:border-blue-500"
              />
            </div>
            <select
              value={typeFilter}
              onChange={(e) => {
                setTypeFilter(e.target.value as MemoryType | "all");
                setPage(1);
              }}
              className="rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs text-slate-700 bg-white"
            >
              <option value="all">全部记忆类型</option>
              <option value="semantic">业务与架构规范</option>
              <option value="episodic">排障与测试教训</option>
              <option value="procedural">设备与工具技巧</option>
            </select>
            <select
              value={moduleFilter}
              onChange={(e) => {
                setModuleFilter(e.target.value as MemoryModule | "all");
                setPage(1);
              }}
              className="rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs text-slate-700 bg-white"
            >
              <option value="all">全部业务模块</option>
              <option value="test">跨端测试</option>
              <option value="requirements">需求与用例</option>
              <option value="ops">线上排障</option>
              <option value="dev">AI 编码</option>
              <option value="general">通用</option>
            </select>
            <select
              value={statusFilter}
              onChange={(e) => {
                setStatusFilter(e.target.value as MemoryStatus | "all");
                setPage(1);
              }}
              className="rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs text-slate-700 bg-white"
            >
              <option value="active">仅生效中</option>
              <option value="archived">已归档</option>
              <option value="superseded">已被覆盖</option>
              <option value="all">全部状态</option>
            </select>
          </div>

          {/* 记忆条目列表 */}
          <div className="rounded-xl border border-slate-200 bg-white overflow-hidden">
            {loading && !listData ? (
              <div className="p-8 text-center text-xs text-slate-500">正在加载长期记忆...</div>
            ) : !listData || listData.items.length === 0 ? (
              <div className="p-10 text-center space-y-2">
                <Brain className="w-8 h-8 text-slate-300 mx-auto" />
                <div className="text-sm font-medium text-slate-700">
                  当前{SCOPE_LABELS[activeTab].label}暂无匹配条目
                </div>
                <p className="text-xs text-slate-500">
                  点击右上角「手动新增记忆规范」沉淀团队红线与业务规则，或在 Agent
                  自动化测试结束后自动提炼复用经验。
                </p>
              </div>
            ) : (
              <div className="divide-y divide-slate-100">
                {listData.items.map((item) => {
                  const tm = MEMORY_TYPE_META[item.memory_type];
                  const sm = STATUS_LABELS[item.status];
                  const isBusy = busyId === item.id;
                  return (
                    <div
                      key={item.id}
                      className="p-4 hover:bg-slate-50/70 transition flex flex-col lg:flex-row lg:items-start justify-between gap-4"
                    >
                      <div className="space-y-2 min-w-0 flex-1">
                        <div className="flex flex-wrap items-center gap-2">
                          <span className="text-sm font-semibold text-slate-900">{item.title}</span>
                          {item.is_pinned && (
                            <span className="inline-flex items-center gap-1 rounded-full border border-rose-200 bg-rose-50 px-2 py-0.5 text-[11px] font-medium text-rose-700">
                              <Pin className="w-3 h-3" />
                              置顶必召回
                            </span>
                          )}
                          <span
                            className={`inline-flex shrink-0 whitespace-nowrap rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(tm.tone)}`}
                          >
                            {tm.label}
                          </span>
                          <span className="inline-flex shrink-0 whitespace-nowrap rounded-full border border-slate-200 bg-slate-50 px-2 py-0.5 text-[11px] text-slate-600">
                            {MODULE_LABELS[item.module] ?? item.module}
                          </span>
                          <span
                            className={`inline-flex shrink-0 whitespace-nowrap rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(sm.tone)}`}
                          >
                            {sm.label}
                          </span>
                        </div>

                        <p className="text-xs text-slate-700 whitespace-pre-wrap leading-relaxed">
                          {item.content}
                        </p>

                        <div className="flex flex-wrap items-center gap-2 text-[11px] text-slate-500">
                          {item.tags.map((tag) => (
                            <span
                              key={tag}
                              className="rounded bg-slate-100 px-1.5 py-0.5 text-slate-600"
                            >
                              #{tag}
                            </span>
                          ))}
                          <span className="font-mono text-blue-700">
                            召回命中 {item.access_count} 次
                          </span>
                          <span>·</span>
                          <span>重要度 {Math.round(item.importance_score * 100)}%</span>
                          <span>·</span>
                          <span className="font-mono">
                            {item.embedding_model} ({item.embedding_space_id})
                          </span>
                          {item.source_run_id && (
                            <>
                              <span>·</span>
                              <span className="font-mono text-indigo-700">
                                来源运行：{item.source_run_id}
                              </span>
                            </>
                          )}
                          {item.superseded_by && (
                            <>
                              <span>·</span>
                              <span className="font-mono text-amber-700">
                                已被 {item.superseded_by} 覆盖
                              </span>
                            </>
                          )}
                          <span>·</span>
                          <span>
                            更新于 {formatDateTime(item.updated_at)}
                            {item.created_by_name ? ` · ${item.created_by_name}` : ""}
                          </span>
                        </div>
                      </div>

                      {/* 右侧操作按钮组（按服务端授权字段呈现） */}
                      <div className="flex flex-wrap items-center gap-1.5 shrink-0">
                        {item.can_edit && item.status === "active" && (
                          <button
                            type="button"
                            disabled={isBusy}
                            onClick={() => void handleTogglePin(item)}
                            className={`inline-flex items-center gap-1 rounded-lg border px-2.5 py-1.5 text-xs font-medium disabled:opacity-50 ${
                              item.is_pinned
                                ? "border-rose-200 bg-rose-50 text-rose-700 hover:bg-rose-100"
                                : "border-slate-200 bg-white text-slate-700 hover:bg-slate-50"
                            }`}
                          >
                            {item.is_pinned ? (
                              <>
                                <PinOff className="w-3.5 h-3.5" />
                                取消置顶
                              </>
                            ) : (
                              <>
                                <Pin className="w-3.5 h-3.5" />
                                置顶必召回
                              </>
                            )}
                          </button>
                        )}
                        {item.can_edit && (
                          <button
                            type="button"
                            disabled={isBusy}
                            onClick={() => openEditDrawer(item)}
                            className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-50"
                          >
                            <Pencil className="w-3.5 h-3.5" />
                            编辑修改
                          </button>
                        )}
                        {item.can_promote_to_project && (
                          <button
                            type="button"
                            disabled={isBusy}
                            onClick={() => void handlePromote(item)}
                            className="inline-flex items-center gap-1 rounded-lg border border-blue-200 bg-blue-50 px-2.5 py-1.5 text-xs font-medium text-blue-700 hover:bg-blue-100 disabled:opacity-50"
                          >
                            <Share2 className="w-3.5 h-3.5" />
                            共享至项目
                          </button>
                        )}
                        {item.can_edit && item.status !== "superseded" && (
                          <button
                            type="button"
                            disabled={isBusy}
                            onClick={() => void handleToggleArchive(item)}
                            className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs text-slate-600 hover:bg-slate-50 disabled:opacity-50"
                          >
                            {item.status === "archived" ? (
                              <>
                                <RotateCcw className="w-3.5 h-3.5" />
                                恢复
                              </>
                            ) : (
                              <>
                                <Archive className="w-3.5 h-3.5" />
                                归档
                              </>
                            )}
                          </button>
                        )}
                        {item.can_delete && (
                          <button
                            type="button"
                            disabled={isBusy}
                            onClick={() => void handleDelete(item)}
                            className="inline-flex items-center gap-1 rounded-lg border border-rose-200 bg-white px-2.5 py-1.5 text-xs text-rose-600 hover:bg-rose-50 disabled:opacity-50"
                          >
                            <Trash2 className="w-3.5 h-3.5" />
                            删除
                          </button>
                        )}
                      </div>
                    </div>
                  );
                })}
              </div>
            )}

            {/* 底部分页条 */}
            {listData && (
              <div className="px-4 py-3 bg-slate-50 border-t border-slate-100 flex flex-wrap items-center justify-between gap-2 text-xs text-slate-600">
                <span>
                  共 {listData.total} 条长期记忆 · 第 {listData.page} / {totalPages} 页
                </span>
                <div className="flex items-center gap-2">
                  <select
                    value={pageSize}
                    onChange={(e) => {
                      setPageSize(Number(e.target.value));
                      setPage(1);
                    }}
                    className="rounded border border-slate-200 bg-white px-2 py-1 text-xs"
                  >
                    <option value={8}>8 条/页</option>
                    <option value={15}>15 条/页</option>
                    <option value={30}>30 条/页</option>
                  </select>
                  <button
                    type="button"
                    disabled={page <= 1}
                    onClick={() => setPage((p) => Math.max(1, p - 1))}
                    className="inline-flex items-center gap-1 rounded border border-slate-200 bg-white px-2.5 py-1 hover:bg-slate-100 disabled:opacity-40"
                  >
                    <ChevronLeft className="w-3.5 h-3.5" />
                    上一页
                  </button>
                  <button
                    type="button"
                    disabled={page >= totalPages}
                    onClick={() => setPage((p) => Math.min(totalPages, p + 1))}
                    className="inline-flex items-center gap-1 rounded border border-slate-200 bg-white px-2.5 py-1 hover:bg-slate-100 disabled:opacity-40"
                  >
                    下一页
                    <ChevronRight className="w-3.5 h-3.5" />
                  </button>
                </div>
              </div>
            )}
          </div>
        </div>
      )}

      {/* 右侧滑出抽屉：新增 / 在线编辑纠错 */}
      {drawerOpen && (
        <div
          role="dialog"
          aria-modal="true"
          aria-label={editingItem ? "编辑长期记忆" : "手动新增长期记忆规范"}
          className="fixed inset-0 z-50 bg-slate-900/40 flex justify-end"
        >
          <div className="w-full max-w-xl bg-white h-full shadow-2xl flex flex-col">
            <div className="px-5 py-4 border-b border-slate-200 flex items-center justify-between">
              <div>
                <h3 className="text-base font-semibold text-slate-900">
                  {editingItem ? "编辑长期记忆（保存后自动重算向量）" : "手动新增长期记忆规范"}
                </h3>
                <p className="text-xs text-slate-500 mt-0.5">
                  严禁录入明文密码、API Key 或私有 Token（系统会自动执行出库脱敏校验）。
                </p>
              </div>
              <button
                type="button"
                onClick={() => setDrawerOpen(false)}
                className="rounded-lg border border-slate-200 p-1.5 text-slate-500 hover:bg-slate-100"
              >
                <X className="w-4 h-4" />
              </button>
            </div>

            <form
              onSubmit={handleSaveMemory}
              className="flex-1 overflow-y-auto p-5 space-y-4 text-xs"
            >
              {!editingItem && (
                <div className="space-y-1.5">
                  <label className="font-medium text-slate-700 block">作用域（受服务端权限约束）</label>
                  <div className="grid grid-cols-3 gap-2">
                    <button
                      type="button"
                      onClick={() => setFormScope("user")}
                      className={`rounded-lg border px-3 py-2 text-left transition ${
                        formScope === "user"
                          ? "border-blue-500 bg-blue-50 text-blue-800"
                          : "border-slate-200 text-slate-700 hover:bg-slate-50"
                      }`}
                    >
                      <div className="font-semibold">我的个人记忆</div>
                      <div className="text-[11px] opacity-80">仅本人可见与召回</div>
                    </button>
                    <button
                      type="button"
                      disabled={!permissions.can_create_project}
                      onClick={() => setFormScope("project")}
                      className={`rounded-lg border px-3 py-2 text-left transition disabled:opacity-40 ${
                        formScope === "project"
                          ? "border-blue-500 bg-blue-50 text-blue-800"
                          : "border-slate-200 text-slate-700 hover:bg-slate-50"
                      }`}
                    >
                      <div className="font-semibold">项目共享记忆</div>
                      <div className="text-[11px] opacity-80 truncate">
                        {projectName ?? "当前项目"}
                      </div>
                    </button>
                    <button
                      type="button"
                      disabled={!permissions.can_create_tenant}
                      onClick={() => setFormScope("tenant")}
                      className={`rounded-lg border px-3 py-2 text-left transition disabled:opacity-40 ${
                        formScope === "tenant"
                          ? "border-emerald-500 bg-emerald-50 text-emerald-800"
                          : "border-slate-200 text-slate-700 hover:bg-slate-50"
                      }`}
                    >
                      <div className="font-semibold">租户全局规范</div>
                      <div className="text-[11px] opacity-80">仅租户管理员可写</div>
                    </button>
                  </div>
                </div>
              )}

              <div className="grid grid-cols-2 gap-3">
                <label className="space-y-1">
                  <span className="font-medium text-slate-700">记忆类型</span>
                  <select
                    value={formType}
                    onChange={(e) => setFormType(e.target.value as MemoryType)}
                    className="w-full rounded-lg border border-slate-300 px-3 py-2 text-xs bg-white"
                  >
                    <option value="semantic">业务与架构规范 (semantic)</option>
                    <option value="episodic">排障与测试教训 (episodic)</option>
                    <option value="procedural">设备与工具技巧 (procedural)</option>
                  </select>
                </label>
                <label className="space-y-1">
                  <span className="font-medium text-slate-700">所属业务模块</span>
                  <select
                    value={formModule}
                    onChange={(e) => setFormModule(e.target.value as MemoryModule)}
                    className="w-full rounded-lg border border-slate-300 px-3 py-2 text-xs bg-white"
                  >
                    <option value="test">跨端测试 (test)</option>
                    <option value="requirements">需求与用例 (requirements)</option>
                    <option value="ops">线上排障 (ops)</option>
                    <option value="dev">AI 编码 (dev)</option>
                    <option value="general">通用 (general)</option>
                  </select>
                </label>
              </div>

              <label className="space-y-1 block">
                <span className="font-medium text-slate-700">记忆标题（简明概括核心规则或经验）</span>
                <input
                  value={formTitle}
                  onChange={(e) => setFormTitle(e.target.value)}
                  placeholder="例如：订单风控分流规则校验必须保留非空临时 ruleChain.id"
                  className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm"
                />
              </label>

              <label className="space-y-1 block">
                <span className="font-medium text-slate-700">记忆正文（支持包含错误码、表名与操作细节）</span>
                <textarea
                  required
                  rows={6}
                  value={formContent}
                  onChange={(e) => setFormContent(e.target.value)}
                  placeholder="填写希望 Agent 在后续任务中持续遵循的规范、根因或设备交互技巧..."
                  className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm leading-relaxed"
                />
              </label>

              <div className="grid grid-cols-2 gap-3">
                <label className="space-y-1">
                  <span className="font-medium text-slate-700">检索标签（逗号分隔）</span>
                  <input
                    value={formTags}
                    onChange={(e) => setFormTags(e.target.value)}
                    placeholder="风控, ERR_PAY_9012, HarmonyOS"
                    className="w-full rounded-lg border border-slate-300 px-3 py-2 text-xs"
                  />
                </label>
                <label className="space-y-1">
                  <span className="font-medium text-slate-700">
                    重要度权重（{Math.round(formImportance * 100)}%）
                  </span>
                  <input
                    type="range"
                    min="0.1"
                    max="1.0"
                    step="0.05"
                    value={formImportance}
                    onChange={(e) => setFormImportance(Number(e.target.value))}
                    className="w-full mt-2"
                  />
                </label>
              </div>

              <div className="space-y-2 pt-1">
                <label className="inline-flex items-center gap-2 text-slate-700 cursor-pointer">
                  <input
                    type="checkbox"
                    checked={formPinned}
                    onChange={(e) => setFormPinned(e.target.checked)}
                  />
                  <span className="font-medium">设为置顶必召回（核心红线规范，Agent 启动强制进入召回）</span>
                </label>
                {!editingItem && (
                  <label className="flex items-center gap-2 text-slate-600 cursor-pointer">
                    <input
                      type="checkbox"
                      checked={formDedup}
                      onChange={(e) => setFormDedup(e.target.checked)}
                    />
                    <span>开启语义冲突去重（同作用域余弦相似度 &gt; 0.88 时自动标记旧记忆为已被覆盖）</span>
                  </label>
                )}
              </div>

              <div className="pt-4 border-t border-slate-100 flex items-center justify-end gap-2">
                <button
                  type="button"
                  onClick={() => setDrawerOpen(false)}
                  className="rounded-lg border border-slate-200 px-4 py-2 text-xs text-slate-700 hover:bg-slate-50"
                >
                  取消
                </button>
                <button
                  type="submit"
                  disabled={saving || formContent.trim().length < 4}
                  className="rounded-lg bg-blue-600 px-4 py-2 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
                >
                  {saving ? "向量化保存中..." : editingItem ? "保存修改并重算向量" : "向量化并入库"}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}

      {/* 从已完成运行提炼长期记忆弹窗 */}
      {extractOpen && (
        <div
          role="dialog"
          aria-modal="true"
          aria-label="从运行任务提炼长期记忆"
          className="fixed inset-0 z-50 bg-slate-900/40 flex items-center justify-center p-4"
        >
          <form
            onSubmit={handleExtractFromRun}
            className="w-full max-w-lg rounded-2xl bg-white shadow-2xl border border-slate-200 p-5 space-y-4 text-xs"
          >
            <div className="flex items-center justify-between">
              <h3 className="text-base font-semibold text-slate-900 flex items-center gap-2">
                <Sparkles className="w-4 h-4 text-indigo-600" />
                从 Agent 运行记录提炼长期记忆
              </h3>
              <button
                type="button"
                onClick={() => setExtractOpen(false)}
                className="rounded-lg border border-slate-200 p-1 text-slate-500 hover:bg-slate-100"
              >
                <X className="w-4 h-4" />
              </button>
            </div>
            <p className="text-slate-500">
              云端 Memory Extractor 将读取选定运行的目标、步骤轨迹与结论，自动提炼可复用的原子规范/排障经验，向量化并执行余弦 &gt; 0.88 去重入库。
            </p>
            <label className="space-y-1 block">
              <span className="font-medium text-slate-700">选择要提炼的运行记录</span>
              <select
                value={selectedRunId}
                onChange={(e) => setSelectedRunId(e.target.value)}
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-xs bg-white"
              >
                {recentRuns.length === 0 ? (
                  <option value="">当前项目暂无可提炼的设备 Agent 运行记录</option>
                ) : (
                  recentRuns.map((r) => (
                    <option key={r.id} value={r.id}>
                      [{r.status}] {r.test_case_title || r.goal.slice(0, 40)} ({r.id})
                    </option>
                  ))
                )}
              </select>
            </label>
            <label className="space-y-1 block">
              <span className="font-medium text-slate-700">沉淀目标作用域</span>
              <select
                value={extractScope}
                onChange={(e) => setExtractScope(e.target.value as MemoryScope)}
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-xs bg-white"
              >
                <option value="user">我的个人记忆（默认私有，最安全）</option>
                {permissions.can_create_project && (
                  <option value="project">项目共享记忆（{projectName ?? "当前项目"}）</option>
                )}
              </select>
            </label>
            <div className="flex justify-end gap-2 pt-2 border-t border-slate-100">
              <button
                type="button"
                onClick={() => setExtractOpen(false)}
                className="rounded-lg border border-slate-200 px-4 py-2 text-slate-700 hover:bg-slate-50"
              >
                取消
              </button>
              <button
                type="submit"
                disabled={extracting || !selectedRunId}
                className="rounded-lg bg-indigo-600 px-4 py-2 font-medium text-white hover:bg-indigo-700 disabled:opacity-50"
              >
                {extracting ? "云端模型提炼与向量化中..." : "立即提炼入库"}
              </button>
            </div>
          </form>
        </div>
      )}
    </div>
  );
}
