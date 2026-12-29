import { useMemo, useState, type DragEvent, type FormEvent } from "react";
import {
  BookOpen,
  Plus,
  RefreshCw,
  Pencil,
  Trash2,
  Search,
  Upload,
  FolderArchive,
  CheckCircle2,
  FileCode2,
  Loader2,
  ChevronDown,
  ChevronRight,
} from "lucide-react";
import { ConfirmDialog } from "../../components/ConfirmDialog";
import { useToast } from "../../components/ToastContext";
import { agentCategoryLabels, badgeClass, formatDateTime, formatError } from "../../lib/labels";
import type {
  ImportSkillArchiveResult,
  SkillItem,
  UpsertSkillPayload,
} from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";

interface SkillsFeatureProps {
  skills: SkillItem[];
  onRefreshGlobal: () => Promise<void>;
}

const MAX_DROP_BYTES = 50 * 1024 * 1024;
const SUPPORTED_ARCHIVE_EXTS = [".zip", ".skill", ".tar.gz", ".tgz", ".tar"];

function emptySkill(): UpsertSkillPayload {
  return {
    name: "",
    category: "test",
    description: "",
    content_md: "# 技能执行规范\n\n1. 先收集真实上下文证据。\n2. 严禁臆造未验证结果。\n",
    required_mcps: [],
    enabled: true,
  };
}

function isSupportedArchiveName(name: string): boolean {
  const lower = name.toLowerCase();
  return SUPPORTED_ARCHIVE_EXTS.some((ext) => lower.endsWith(ext));
}

function fileToBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = typeof reader.result === "string" ? reader.result : "";
      const commaIdx = result.indexOf(",");
      if (commaIdx < 0) {
        reject(new Error("读取压缩包文件数据失败"));
        return;
      }
      resolve(result.slice(commaIdx + 1));
    };
    reader.onerror = () => reject(new Error("读取压缩包文件失败"));
    reader.readAsDataURL(file);
  });
}

export function SkillsFeature({ skills, onRefreshGlobal }: SkillsFeatureProps) {
  const adapter = usePlatformAdapter();
  const { pushToast } = useToast();
  const [busy, setBusy] = useState(false);
  const [importing, setImporting] = useState(false);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);
  const [catFilter, setCatFilter] = useState("all");
  const [searchQuery, setSearchQuery] = useState("");
  const [confirmDeleteSkill, setConfirmDeleteSkill] = useState<SkillItem | null>(null);
  const [expandedBundleId, setExpandedBundleId] = useState<string | null>(null);

  // 导入压缩包面板状态
  const [importOpen, setImportOpen] = useState(false);
  const [importDefaultCategory, setImportDefaultCategory] = useState("auto");
  const [importOverwrite, setImportOverwrite] = useState(true);
  const [dragActive, setDragActive] = useState(false);
  const [lastImportResult, setLastImportResult] = useState<ImportSkillArchiveResult | null>(null);

  // 手动新建/编辑表单状态
  const [editorOpen, setEditorOpen] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [form, setForm] = useState<UpsertSkillPayload>(emptySkill);
  const [requiredMcpsInput, setRequiredMcpsInput] = useState("");

  const filtered = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return skills.filter((s) => {
      if (catFilter !== "all" && s.category !== catFilter) return false;
      if (!q) return true;
      return (
        s.name.toLowerCase().includes(q) ||
        s.description.toLowerCase().includes(q) ||
        s.content_md.toLowerCase().includes(q)
      );
    });
  }, [skills, catFilter, searchQuery]);

  function openNew() {
    setEditingId(null);
    setForm(emptySkill());
    setRequiredMcpsInput("");
    setEditorOpen(true);
    setImportOpen(false);
    setFeedback(null);
  }

  function openEdit(sk: SkillItem) {
    setEditingId(sk.id);
    setForm({
      name: sk.name,
      category: sk.category,
      description: sk.description,
      content_md: sk.content_md,
      required_mcps: [...sk.required_mcps],
      enabled: sk.enabled,
    });
    setRequiredMcpsInput(sk.required_mcps.join(", "));
    setEditorOpen(true);
    setImportOpen(false);
    setFeedback(null);
  }

  async function finalizeImport(res: ImportSkillArchiveResult) {
    setLastImportResult(res);
    const summaryParts: string[] = [];
    if (res.imported.length > 0) summaryParts.push(`新增 ${res.imported.length} 个`);
    if (res.updated.length > 0) summaryParts.push(`更新 ${res.updated.length} 个`);
    if (res.skipped.length > 0) summaryParts.push(`跳过同名 ${res.skipped.length} 个`);
    const summary =
      summaryParts.length > 0
        ? `已从「${res.archive_name}」完成导入：${summaryParts.join("，")}。`
        : `压缩包「${res.archive_name}」未产生变更。`;
    setFeedback({ kind: "ok", text: summary });
    pushToast("success", summary);
    await onRefreshGlobal();
  }

  async function handlePickArchive() {
    setImporting(true);
    setFeedback(null);
    try {
      const res = await adapter.skills.pickAndImportArchive({
        defaultCategory: importDefaultCategory === "auto" ? null : importDefaultCategory,
        overwriteExisting: importOverwrite,
      });
      if (res) {
        await finalizeImport(res);
      }
    } catch (err) {
      const msg = formatError(err, "导入 SKILL 压缩包失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setImporting(false);
    }
  }

  async function handleDropFile(file: File) {
    if (!isSupportedArchiveName(file.name)) {
      const msg = "不支持的文件格式，请导入 .zip / .skill / .tar.gz / .tgz / .tar 压缩包";
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
      return;
    }
    if (file.size > MAX_DROP_BYTES) {
      const msg = "压缩包体积超过 50MB 安全上限，请精简后再导入";
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
      return;
    }
    setImporting(true);
    setFeedback(null);
    try {
      const dataB64 = await fileToBase64(file);
      const res = await adapter.skills.importArchiveBase64({
        filename: file.name,
        dataB64,
        defaultCategory: importDefaultCategory === "auto" ? null : importDefaultCategory,
        overwriteExisting: importOverwrite,
      });
      await finalizeImport(res);
    } catch (err) {
      const msg = formatError(err, "导入 SKILL 压缩包失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setImporting(false);
    }
  }

  function onDragOver(e: DragEvent<HTMLDivElement>) {
    e.preventDefault();
    e.stopPropagation();
    if (!dragActive) setDragActive(true);
  }

  function onDragLeave(e: DragEvent<HTMLDivElement>) {
    e.preventDefault();
    e.stopPropagation();
    setDragActive(false);
  }

  function onDrop(e: DragEvent<HTMLDivElement>) {
    e.preventDefault();
    e.stopPropagation();
    setDragActive(false);
    const file = e.dataTransfer.files?.[0];
    if (file && !importing) {
      void handleDropFile(file);
    }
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
      if (editingId) {
        await adapter.skills.update(editingId, payload);
        const msg = `已更新 SKILL「${payload.name}」。`;
        setFeedback({ kind: "ok", text: msg });
        pushToast("success", msg);
      } else {
        await adapter.skills.create(payload);
        const msg = `已创建 SKILL「${payload.name}」。`;
        setFeedback({ kind: "ok", text: msg });
        pushToast("success", msg);
      }
      setEditorOpen(false);
      await onRefreshGlobal();
    } catch (err) {
      const msg = formatError(err, "保存 SKILL 失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusy(false);
    }
  }

  async function handleDelete(sk: SkillItem) {
    setBusy(true);
    setFeedback(null);
    try {
      await adapter.skills.delete(sk.id);
      const msg = `已删除 SKILL「${sk.name}」。`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
      setConfirmDeleteSkill(null);
      await onRefreshGlobal();
    } catch (err) {
      const msg = formatError(err, "删除 SKILL 失败");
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
          <h2 className="text-xl font-semibold text-slate-900">SKILL 管理</h2>
          <p className="text-sm text-slate-500 mt-0.5">
            沉淀或批量导入标准 SKILL 压缩包（含 SKILL.md 与附带脚本/参考文档），受控存放于 ~/ai-workbench/skills/。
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
            onClick={() => {
              setImportOpen((v) => !v);
              setEditorOpen(false);
              setFeedback(null);
            }}
            className={`inline-flex items-center gap-1.5 rounded-lg border px-3.5 py-2 text-sm font-medium transition ${
              importOpen
                ? "border-blue-300 bg-blue-50 text-blue-700"
                : "border-slate-200 bg-white text-slate-700 hover:bg-slate-50"
            }`}
          >
            <Upload className="w-4 h-4" />
            导入压缩包
          </button>
          <button
            type="button"
            onClick={openNew}
            className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-2 text-sm font-medium text-white hover:bg-blue-700"
          >
            <Plus className="w-4 h-4" />
            新建 SKILL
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

      {/* 导入 SKILL 压缩包面板 */}
      {importOpen && (
        <div className="rounded-2xl border border-blue-200 bg-white p-5 space-y-4 shadow-xs">
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <FolderArchive className="w-4 h-4 text-blue-600" />
              <h3 className="text-base font-semibold text-slate-900">导入 SKILL 压缩包</h3>
            </div>
            <button
              type="button"
              onClick={() => setImportOpen(false)}
              className="text-xs text-slate-500 hover:text-slate-800"
            >
              收起
            </button>
          </div>

          <div
            onDragOver={onDragOver}
            onDragLeave={onDragLeave}
            onDrop={onDrop}
            className={`rounded-xl border-2 border-dashed p-6 text-center transition space-y-3 ${
              dragActive
                ? "border-blue-500 bg-blue-50/70"
                : "border-slate-200 bg-slate-50/70 hover:border-blue-300"
            }`}
          >
            <div className="mx-auto w-10 h-10 rounded-xl bg-blue-100 text-blue-600 flex items-center justify-center">
              {importing ? (
                <Loader2 className="w-5 h-5 animate-spin" />
              ) : (
                <Upload className="w-5 h-5" />
              )}
            </div>
            <div className="space-y-1">
              <div className="text-sm font-medium text-slate-900">
                {importing
                  ? "正在校验安全路径并解压导入 SKILL..."
                  : "拖拽 SKILL 压缩包到此处，或点击下方按钮选择文件"}
              </div>
              <p className="text-xs text-slate-500">
                支持 <span className="font-mono">.zip</span> /{" "}
                <span className="font-mono">.skill</span> /{" "}
                <span className="font-mono">.tar.gz</span> /{" "}
                <span className="font-mono">.tgz</span> / <span className="font-mono">.tar</span>
                （单个或批量含 <span className="font-mono">SKILL.md</span>{" "}
                的技能包，自动解析 YAML Frontmatter 并将附带文件解压至{" "}
                <span className="font-mono">~/ai-workbench/skills/</span>）
              </p>
            </div>
            <div className="flex items-center justify-center gap-2 pt-1">
              <button
                type="button"
                disabled={importing}
                onClick={() => void handlePickArchive()}
                className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-4 py-2 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
              >
                <FolderArchive className="w-3.5 h-3.5" />
                选择压缩包文件
              </button>
            </div>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-4 pt-1">
            <label className="inline-flex items-center gap-2 text-xs text-slate-700">
              <span className="font-medium">默认分类（SKILL.md 未声明时）：</span>
              <select
                value={importDefaultCategory}
                onChange={(e) => setImportDefaultCategory(e.target.value)}
                className="rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs"
              >
                <option value="auto">自动按关键词识别</option>
                {Object.entries(agentCategoryLabels).map(([k, v]) => (
                  <option key={k} value={k}>
                    {v}
                  </option>
                ))}
              </select>
            </label>

            <label className="inline-flex items-center gap-2 text-xs text-slate-700 cursor-pointer">
              <input
                type="checkbox"
                checked={importOverwrite}
                onChange={(e) => setImportOverwrite(e.target.checked)}
              />
              同名 SKILL 自动覆盖更新（保留已有 Agent 绑定）
            </label>
          </div>

          {lastImportResult && (
            <div className="rounded-xl border border-emerald-200 bg-emerald-50/70 p-3.5 space-y-2 text-xs">
              <div className="flex items-center gap-1.5 font-semibold text-emerald-900">
                <CheckCircle2 className="w-4 h-4 text-emerald-600" />
                最近导入结果：{lastImportResult.archive_name}
              </div>
              <div className="flex flex-wrap gap-3 text-emerald-800">
                <span>新增：{lastImportResult.imported.length}</span>
                <span>更新：{lastImportResult.updated.length}</span>
                <span>跳过：{lastImportResult.skipped.length}</span>
              </div>
              {(lastImportResult.imported.length > 0 || lastImportResult.updated.length > 0) && (
                <div className="flex flex-wrap gap-1.5 pt-1">
                  {[...lastImportResult.imported, ...lastImportResult.updated].map((sk) => (
                    <span
                      key={sk.id}
                      className="rounded-full border border-emerald-200 bg-white px-2 py-0.5 text-[11px] text-slate-700"
                    >
                      {sk.name}（{agentCategoryLabels[sk.category] ?? sk.category} ·{" "}
                      {sk.bundled_files.length} 文件）
                    </span>
                  ))}
                </div>
              )}
              {lastImportResult.skipped.length > 0 && (
                <div className="text-[11px] text-amber-800">
                  已跳过同名项：{lastImportResult.skipped.join("、")}
                </div>
              )}
            </div>
          )}
        </div>
      )}

      {editorOpen && (
        <form
          onSubmit={(e) => void handleSave(e)}
          className="rounded-xl border border-slate-200 bg-white p-5 space-y-4 shadow-xs"
        >
          <div className="flex items-center justify-between">
            <h3 className="text-base font-semibold text-slate-900">
              {editingId ? "编辑 SKILL" : "新建 SKILL"}
            </h3>
            <button
              type="button"
              onClick={() => setEditorOpen(false)}
              className="text-xs text-slate-500 hover:text-slate-800"
            >
              取消
            </button>
          </div>
          <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">SKILL 名称 *</span>
              <input
                required
                value={form.name}
                onChange={(e) => setForm({ ...form, name: e.target.value })}
                placeholder="例如：移动端兼容性测试 SOP"
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm"
              />
            </label>
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">分类</span>
              <select
                value={form.category}
                onChange={(e) => setForm({ ...form, category: e.target.value })}
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm bg-white"
              >
                {Object.entries(agentCategoryLabels).map(([k, v]) => (
                  <option key={k} value={k}>
                    {v}
                  </option>
                ))}
              </select>
            </label>
          </div>
          <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">简介</span>
              <input
                value={form.description}
                onChange={(e) => setForm({ ...form, description: e.target.value })}
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm"
              />
            </label>
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">依赖 MCP（逗号分隔，可选）</span>
              <input
                value={requiredMcpsInput}
                onChange={(e) => setRequiredMcpsInput(e.target.value)}
                placeholder="例如：playwright, github"
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm"
              />
            </label>
          </div>
          <label className="block space-y-1">
            <span className="text-xs font-medium text-slate-700">Markdown 技能正文 *</span>
            <textarea
              required
              rows={7}
              value={form.content_md}
              onChange={(e) => setForm({ ...form, content_md: e.target.value })}
              className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm font-mono"
            />
          </label>
          <div className="flex items-center justify-between pt-2">
            <label className="inline-flex items-center gap-2 text-sm text-slate-700">
              <input
                type="checkbox"
                checked={form.enabled}
                onChange={(e) => setForm({ ...form, enabled: e.target.checked })}
              />
              启用该 SKILL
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
                保存 SKILL
              </button>
            </div>
          </div>
        </form>
      )}

      <div className="flex flex-wrap items-center gap-3">
        <div className="relative flex-1 min-w-[220px] max-w-sm">
          <Search className="w-4 h-4 text-slate-400 absolute left-3 top-2.5" />
          <input
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            placeholder="搜索 SKILL 名称或正文..."
            className="w-full rounded-lg border border-slate-200 bg-white pl-9 pr-3 py-2 text-sm"
          />
        </div>
        <div className="flex items-center gap-1.5 flex-wrap">
          {["all", ...Object.keys(agentCategoryLabels)].map((cat) => (
            <button
              key={cat}
              type="button"
              onClick={() => setCatFilter(cat)}
              className={`rounded-lg border px-2.5 py-1.5 text-xs font-medium ${
                catFilter === cat
                  ? "bg-blue-600 text-white border-blue-600"
                  : "bg-white text-slate-600 border-slate-200 hover:bg-slate-50"
              }`}
            >
              {cat === "all" ? "全部" : agentCategoryLabels[cat]}
            </button>
          ))}
        </div>
      </div>

      <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
        {filtered.map((sk) => {
          const hasBundle = sk.bundled_files.length > 0;
          const bundleExpanded = expandedBundleId === sk.id;
          return (
            <div
              key={sk.id}
              className="rounded-xl border border-slate-200 bg-white p-5 space-y-3 shadow-2xs"
            >
              <div className="flex items-start justify-between gap-2">
                <div className="flex items-center gap-2 flex-wrap">
                  <BookOpen className="w-4 h-4 text-blue-600 shrink-0" />
                  <h3 className="text-base font-semibold text-slate-900">{sk.name}</h3>
                  <span
                    className={`rounded-full border px-2 py-0.5 text-[11px] ${badgeClass("blue")}`}
                  >
                    {agentCategoryLabels[sk.category] ?? sk.category}
                  </span>
                  {hasBundle && (
                    <button
                      type="button"
                      onClick={() => setExpandedBundleId(bundleExpanded ? null : sk.id)}
                      className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass("emerald")}`}
                    >
                      <FolderArchive className="w-3 h-3" />
                      资源包 ({sk.bundled_files.length})
                      {bundleExpanded ? (
                        <ChevronDown className="w-3 h-3" />
                      ) : (
                        <ChevronRight className="w-3 h-3" />
                      )}
                    </button>
                  )}
                  {!sk.enabled && (
                    <span
                      className={`rounded-full border px-2 py-0.5 text-[11px] ${badgeClass("neutral")}`}
                    >
                      已停用
                    </span>
                  )}
                </div>
                <div className="flex items-center gap-1">
                  <button
                    type="button"
                    onClick={() => openEdit(sk)}
                    title="编辑 SKILL"
                    className="rounded-lg p-1.5 text-slate-500 hover:bg-slate-100 hover:text-slate-800"
                  >
                    <Pencil className="w-4 h-4" />
                  </button>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => setConfirmDeleteSkill(sk)}
                    title="删除 SKILL"
                    className="rounded-lg p-1.5 text-slate-500 hover:bg-rose-50 hover:text-rose-600"
                  >
                    <Trash2 className="w-4 h-4" />
                  </button>
                </div>
              </div>
              {sk.description && <p className="text-xs text-slate-600">{sk.description}</p>}

              {hasBundle && bundleExpanded && (
                <div className="rounded-lg border border-emerald-200/80 bg-emerald-50/40 p-2.5 text-[11px] space-y-1.5">
                  {sk.bundle_dir && (
                    <div className="text-slate-500 font-mono truncate" title={sk.bundle_dir}>
                      存储路径：{sk.bundle_dir}
                    </div>
                  )}
                  <div className="flex flex-wrap gap-1.5">
                    {sk.bundled_files.map((fp) => (
                      <span
                        key={fp}
                        className="inline-flex items-center gap-1 rounded bg-white border border-slate-200 px-1.5 py-0.5 font-mono text-slate-700"
                      >
                        <FileCode2 className="w-3 h-3 text-slate-400" />
                        {fp}
                      </span>
                    ))}
                  </div>
                </div>
              )}

              <pre className="rounded-lg border border-slate-100 bg-slate-50 p-3 text-xs font-mono text-slate-700 whitespace-pre-wrap max-h-36 overflow-y-auto">
                {sk.content_md}
              </pre>
              <div className="text-[11px] text-slate-400">
                更新于 {formatDateTime(sk.updated_at)}
              </div>
            </div>
          );
        })}
      </div>
      <ConfirmDialog
        open={confirmDeleteSkill !== null}
        title={`删除 SKILL「${confirmDeleteSkill?.name ?? ""}」？`}
        description="删除后不可恢复，其导入的本地资源文件也将一并清理，已绑定该 SKILL 的 Agent 将不再加载此规范。"
        busy={busy}
        onCancel={() => setConfirmDeleteSkill(null)}
        onConfirm={() => confirmDeleteSkill && void handleDelete(confirmDeleteSkill)}
      />
    </div>
  );
}
