import { useEffect, useRef, useState, type FormEvent } from "react";
import {
  AlertTriangle,
  CheckCircle2,
  ExternalLink,
  History,
  Loader2,
  Pencil,
  Play,
  ShieldAlert,
  ShieldCheck,
  X,
} from "lucide-react";
import { badgeClass, formatDateTime, formatError, platformLabels } from "../../lib/labels";
import type {
  CasePreflightResult,
  TestCaseItem,
  TestCaseRevisionItem,
  UpsertTestCasePayload,
} from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";

export const revisionSourceLabels: Record<string, string> = {
  initial: "初始版本",
  draft_generation: "Agent 拆分草稿",
  human_edit: "人工编辑",
  agent_edit: "Agent 修改",
  feishu_import: "飞书同步",
};

function useDrawerEscapeFocus(open: boolean, onClose: () => void) {
  const prevFocus = useRef<HTMLElement | null>(null);
  useEffect(() => {
    if (open) {
      if (!prevFocus.current && document.activeElement instanceof HTMLElement) {
        prevFocus.current = document.activeElement;
      }
      const onKey = (e: KeyboardEvent) => {
        if (e.key === "Escape") onClose();
      };
      window.addEventListener("keydown", onKey);
      return () => window.removeEventListener("keydown", onKey);
    }
    const target = prevFocus.current;
    prevFocus.current = null;
    if (target && document.contains(target)) {
      target.focus();
    }
    return undefined;
  }, [open, onClose]);
}

function PreflightBanner({
  loading,
  result,
}: {
  loading: boolean;
  result: CasePreflightResult | null;
}) {
  if (loading) {
    return (
      <div className="rounded-lg border border-slate-200 bg-slate-50 px-3 py-2 text-xs text-slate-500 flex items-center gap-1.5">
        <Loader2 className="w-3.5 h-3.5 animate-spin" />
        正在执行用例可执行性预检...
      </div>
    );
  }
  if (!result) return null;

  return (
    <div
      className={`rounded-lg border px-3 py-2.5 text-xs space-y-1.5 ${
        result.executable
          ? result.warnings.length > 0
            ? "border-amber-200 bg-amber-50/70 text-amber-900"
            : "border-emerald-200 bg-emerald-50/70 text-emerald-900"
          : "border-rose-200 bg-rose-50/70 text-rose-800"
      }`}
    >
      <div className="flex items-center gap-1.5 font-medium">
        {result.executable ? (
          result.warnings.length > 0 ? (
            <AlertTriangle className="w-3.5 h-3.5 text-amber-600 shrink-0" />
          ) : (
            <ShieldCheck className="w-3.5 h-3.5 text-emerald-600 shrink-0" />
          )
        ) : (
          <ShieldAlert className="w-3.5 h-3.5 text-rose-600 shrink-0" />
        )}
        <span>
          {result.executable
            ? result.warnings.length > 0
              ? `预检通过（含 ${result.warnings.length} 条优化建议）`
              : "执行预检通过：可直接用于自动化执行"
            : `执行预检未通过（${result.errors.length} 项阻断问题）`}
        </span>
      </div>
      {result.errors.map((err, idx) => (
        <div key={idx} className="pl-5 text-[11px]">
          • [{err.code}] {err.message}
        </div>
      ))}
      {result.warnings.map((w, idx) => (
        <div key={idx} className="pl-5 text-[11px] opacity-90">
          • [{w.code}] {w.message}
        </div>
      ))}
    </div>
  );
}

// ============================================================================
// 1. 用例详情预览抽屉（含实时预检）
// ============================================================================

interface CasePreviewDrawerProps {
  testCase: TestCaseItem | null;
  requirementTitle?: string;
  onClose: () => void;
  onEdit: (tc: TestCaseItem) => void;
  onOpenRevisions: (tc: TestCaseItem) => void;
  onRun: (tc: TestCaseItem) => void;
}

export function CasePreviewDrawer({
  testCase,
  requirementTitle,
  onClose,
  onEdit,
  onOpenRevisions,
  onRun,
}: CasePreviewDrawerProps) {
  const adapter = usePlatformAdapter();
  const [preflight, setPreflight] = useState<CasePreflightResult | null>(null);
  const [loadingPf, setLoadingPf] = useState(false);

  useDrawerEscapeFocus(testCase !== null, onClose);

  useEffect(() => {
    if (!testCase) {
      setPreflight(null);
      return;
    }
    let active = true;
    setLoadingPf(true);
    void adapter.requirements
      .preflightTestCase(testCase.id)
      .then((res) => {
        if (active) setPreflight(res);
      })
      .catch(() => {
        if (active) setPreflight(null);
      })
      .finally(() => {
        if (active) setLoadingPf(false);
      });
    return () => {
      active = false;
    };
  }, [adapter, testCase]);

  if (!testCase) return null;

  return (
    <div
      className="fixed inset-0 z-50 flex justify-end bg-slate-900/40 backdrop-blur-[1px]"
      role="dialog"
      aria-modal="true"
      aria-label="测试用例详情预览"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="w-full max-w-xl bg-white h-full shadow-2xl flex flex-col border-l border-slate-200">
        <div className="px-5 py-4 border-b border-slate-200 flex items-start justify-between gap-3">
          <div className="space-y-1">
            <div className="flex flex-wrap items-center gap-1.5">
              <span className={`rounded border px-1.5 py-0.5 text-[11px] font-mono ${badgeClass("blue")}`}>
                {testCase.acceptance_id || "AC"}
              </span>
              <span
                className={`rounded border px-1.5 py-0.5 text-[11px] ${badgeClass(
                  testCase.priority === "P0" ? "rose" : "neutral",
                )}`}
              >
                {testCase.priority}
              </span>
              <span className={`rounded border px-1.5 py-0.5 text-[11px] font-mono ${badgeClass("neutral")}`}>
                rev {testCase.revision}
              </span>
              {testCase.archived && (
                <span className={`rounded border px-1.5 py-0.5 text-[11px] ${badgeClass("amber")}`}>
                  已归档
                </span>
              )}
            </div>
            <h3 className="text-base font-semibold text-slate-900">{testCase.title}</h3>
            {requirementTitle && (
              <div className="text-xs text-slate-500">所属需求：{requirementTitle}</div>
            )}
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭详情抽屉"
            className="rounded-lg p-1.5 text-slate-400 hover:bg-slate-100 hover:text-slate-700"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <div className="flex-1 overflow-y-auto p-5 space-y-4">
          <PreflightBanner loading={loadingPf} result={preflight} />

          <div className="grid grid-cols-2 gap-3 text-xs rounded-xl border border-slate-200 bg-slate-50/70 p-3.5">
            <div>
              <div className="text-slate-400">目标平台</div>
              <div className="font-medium text-slate-800 mt-0.5">
                {platformLabels[testCase.platform] ?? testCase.platform}
              </div>
            </div>
            <div>
              <div className="text-slate-400">功能模块</div>
              <div className="font-medium text-slate-800 mt-0.5">{testCase.module_path || "—"}</div>
            </div>
            <div className="col-span-2">
              <div className="text-slate-400">断言规格</div>
              <div className="font-mono text-slate-800 mt-0.5 break-all">
                {testCase.assertion_spec || "—"}
              </div>
            </div>
            {testCase.target_url && (
              <div className="col-span-2">
                <div className="text-slate-400">目标待测 URL</div>
                <div className="font-mono text-blue-700 mt-0.5 break-all">{testCase.target_url}</div>
              </div>
            )}
            {testCase.feishu_record_url && (
              <div className="col-span-2">
                <button
                  type="button"
                  onClick={() => void adapter.system.openExternalUrl(testCase.feishu_record_url!)}
                  className="inline-flex items-center gap-1 text-blue-600 hover:underline font-medium"
                >
                  <ExternalLink className="w-3.5 h-3.5" />
                  在飞书多维表格中打开对应记录
                </button>
              </div>
            )}
          </div>

          {testCase.preconditions && (
            <div className="space-y-1">
              <div className="text-xs font-semibold text-slate-700">前置条件</div>
              <div className="rounded-lg border border-slate-200 bg-white p-3 text-xs text-slate-700 whitespace-pre-wrap">
                {testCase.preconditions}
              </div>
            </div>
          )}

          <div className="space-y-1.5">
            <div className="text-xs font-semibold text-slate-700">
              执行步骤（共 {testCase.steps.length} 步）
            </div>
            {testCase.steps.length === 0 ? (
              <div className="text-xs text-slate-400">暂无步骤定义</div>
            ) : (
              <ol className="space-y-2">
                {testCase.steps.map((st, idx) => (
                  <li
                    key={idx}
                    className="rounded-lg border border-slate-200 bg-white p-3 text-xs space-y-1"
                  >
                    <div className="font-medium text-slate-900">
                      {idx + 1}. {st.action}
                    </div>
                    {st.expected && (
                      <div className="text-emerald-700 flex items-start gap-1">
                        <CheckCircle2 className="w-3.5 h-3.5 mt-0.5 shrink-0" />
                        <span>预期：{st.expected}</span>
                      </div>
                    )}
                  </li>
                ))}
              </ol>
            )}
          </div>
        </div>

        <div className="px-5 py-3.5 border-t border-slate-200 bg-slate-50 flex flex-wrap items-center justify-between gap-2">
          <button
            type="button"
            onClick={() => onOpenRevisions(testCase)}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs text-slate-700 hover:bg-slate-100"
          >
            <History className="w-3.5 h-3.5" />
            修订历史
          </button>
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={() => onEdit(testCase)}
              className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs text-slate-700 hover:bg-slate-100"
            >
              <Pencil className="w-3.5 h-3.5" />
              编辑用例
            </button>
            {!testCase.archived && (
              <button
                type="button"
                onClick={() => onRun(testCase)}
                className="inline-flex items-center gap-1.5 rounded-lg bg-emerald-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-emerald-700"
              >
                <Play className="w-3.5 h-3.5" />
                立即执行
              </button>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}

// ============================================================================
// 2. 用例新增 / 人工编辑抽屉（含乐观锁修订号与执行预检）
// ============================================================================

interface CaseEditorDrawerProps {
  open: boolean;
  editingCase: TestCaseItem | null;
  defaultRequirementId: string | null;
  defaultAcceptanceId?: string;
  onClose: () => void;
  onSaved: (saved: TestCaseItem, isNew: boolean) => Promise<void>;
}

export function CaseEditorDrawer({
  open,
  editingCase,
  defaultRequirementId,
  defaultAcceptanceId = "AC-01",
  onClose,
  onSaved,
}: CaseEditorDrawerProps) {
  const adapter = usePlatformAdapter();
  const [title, setTitle] = useState("");
  const [acceptanceId, setAcceptanceId] = useState("");
  const [modulePath, setModulePath] = useState("");
  const [platform, setPlatform] = useState("web");
  const [priority, setPriority] = useState("P1");
  const [preconditions, setPreconditions] = useState("");
  const [targetUrl, setTargetUrl] = useState("");
  const [assertionSpec, setAssertionSpec] = useState("status_ok");
  const [stepsText, setStepsText] = useState("");
  const [changeReason, setChangeReason] = useState("");
  const [saving, setSaving] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [preflight, setPreflight] = useState<CasePreflightResult | null>(null);
  const [loadingPf, setLoadingPf] = useState(false);

  useDrawerEscapeFocus(open, onClose);

  useEffect(() => {
    if (!open) return;
    setErrorMsg(null);
    setChangeReason("");
    if (editingCase) {
      setTitle(editingCase.title);
      setAcceptanceId(editingCase.acceptance_id);
      setModulePath(editingCase.module_path);
      setPlatform(editingCase.platform);
      setPriority(editingCase.priority);
      setPreconditions(editingCase.preconditions);
      setTargetUrl(editingCase.target_url);
      setAssertionSpec(editingCase.assertion_spec);
      setStepsText(editingCase.steps.map((s) => `${s.action} | ${s.expected}`).join("\n"));
      setLoadingPf(true);
      void adapter.requirements
        .preflightTestCase(editingCase.id)
        .then(setPreflight)
        .catch(() => setPreflight(null))
        .finally(() => setLoadingPf(false));
    } else {
      setTitle("");
      setAcceptanceId(defaultAcceptanceId);
      setModulePath("核心模块/主流程");
      setPlatform("web");
      setPriority("P1");
      setPreconditions("");
      setTargetUrl("");
      setAssertionSpec("status_ok");
      setStepsText("打开待测页面或应用 | 页面正常加载无异常");
      setPreflight(null);
      setLoadingPf(false);
    }
  }, [open, editingCase, defaultAcceptanceId, adapter]);

  if (!open) return null;

  async function handleSubmit(e: FormEvent) {
    e.preventDefault();
    if (!title.trim()) {
      setErrorMsg("用例标题不能为空");
      return;
    }
    setSaving(true);
    setErrorMsg(null);
    try {
      const steps = stepsText
        .split("\n")
        .map((line) => line.trim())
        .filter(Boolean)
        .map((line) => {
          const [action, expected] = line.split("|").map((s) => s.trim());
          return { action: action || line, expected: expected || "符合预期" };
        });

      const payload: UpsertTestCasePayload = {
        requirement_id: editingCase ? editingCase.requirement_id : defaultRequirementId,
        acceptance_id: acceptanceId.trim(),
        module_path: modulePath.trim(),
        title: title.trim(),
        platform,
        priority,
        preconditions: preconditions.trim(),
        target_url: targetUrl.trim(),
        steps,
        assertion_spec: assertionSpec.trim() || "status_ok",
        review_status: editingCase?.review_status ?? "approved",
        expected_revision: editingCase ? editingCase.revision : null,
        change_reason: changeReason.trim() || null,
      };

      const saved = editingCase
        ? await adapter.requirements.updateTestCase(editingCase.id, payload)
        : await adapter.requirements.createTestCase(payload);

      await onSaved(saved, !editingCase);
      onClose();
    } catch (err) {
      setErrorMsg(formatError(err, "保存测试用例失败"));
    } finally {
      setSaving(false);
    }
  }

  return (
    <div
      className="fixed inset-0 z-50 flex justify-end bg-slate-900/40 backdrop-blur-[1px]"
      role="dialog"
      aria-modal="true"
      aria-label={editingCase ? "编辑测试用例" : "新建测试用例"}
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <form
        onSubmit={(e) => void handleSubmit(e)}
        className="w-full max-w-xl bg-white h-full shadow-2xl flex flex-col border-l border-slate-200"
      >
        <div className="px-5 py-4 border-b border-slate-200 flex items-start justify-between gap-3">
          <div>
            <h3 className="text-base font-semibold text-slate-900">
              {editingCase ? "编辑测试用例" : defaultRequirementId ? "新增需求用例" : "新建跨端独立用例"}
            </h3>
            <p className="text-xs text-slate-500 mt-0.5">
              {editingCase
                ? `当前版本 rev ${editingCase.revision} → 保存后将递增为 rev ${editingCase.revision + 1}（乐观锁校验防覆盖）`
                : "创建后自动记录初始修订 rev 1，支持随时执行预检与自动化测试。"}
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭编辑抽屉"
            className="rounded-lg p-1.5 text-slate-400 hover:bg-slate-100 hover:text-slate-700"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <div className="flex-1 overflow-y-auto p-5 space-y-4">
          {editingCase && <PreflightBanner loading={loadingPf} result={preflight} />}
          {errorMsg && (
            <div className="rounded-lg border border-rose-200 bg-rose-50 px-3 py-2 text-xs text-rose-700">
              {errorMsg}
            </div>
          )}

          <label className="block space-y-1">
            <span className="text-xs font-medium text-slate-700">用例标题 *</span>
            <input
              required
              value={title}
              onChange={(e) => setTitle(e.target.value)}
              placeholder="例如：账号密码正确时登录成功并进入首页"
              className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm"
            />
          </label>

          <div className="grid grid-cols-2 gap-3">
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">验收编号 (AC)</span>
              <input
                value={acceptanceId}
                onChange={(e) => setAcceptanceId(e.target.value)}
                placeholder="AC-01"
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm font-mono"
              />
            </label>
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">所属模块路径</span>
              <input
                value={modulePath}
                onChange={(e) => setModulePath(e.target.value)}
                placeholder="核心模块/登录流程"
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm"
              />
            </label>
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">测试平台</span>
              <select
                value={platform}
                onChange={(e) => setPlatform(e.target.value)}
                className="w-full rounded-lg border border-slate-200 bg-white px-3 py-2 text-sm"
              >
                {Object.entries(platformLabels).map(([k, v]) => (
                  <option key={k} value={k}>
                    {v}
                  </option>
                ))}
              </select>
            </label>
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">优先级</span>
              <select
                value={priority}
                onChange={(e) => setPriority(e.target.value)}
                className="w-full rounded-lg border border-slate-200 bg-white px-3 py-2 text-sm"
              >
                <option value="P0">P0 核心阻断</option>
                <option value="P1">P1 高优先</option>
                <option value="P2">P2 常规</option>
              </select>
            </label>
          </div>

          <label className="block space-y-1">
            <span className="text-xs font-medium text-slate-700">断言规格 *</span>
            <input
              value={assertionSpec}
              onChange={(e) => setAssertionSpec(e.target.value)}
              placeholder="Web 支持 status_ok / visible_text:... / title_equals:... / url_contains:..."
              className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm font-mono"
            />
          </label>

          <label className="block space-y-1">
            <span className="text-xs font-medium text-slate-700">目标 URL（Web 用例必填）</span>
            <input
              value={targetUrl}
              onChange={(e) => setTargetUrl(e.target.value)}
              placeholder="https://example.com"
              className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm font-mono"
            />
          </label>

          <label className="block space-y-1">
            <span className="text-xs font-medium text-slate-700">前置条件</span>
            <input
              value={preconditions}
              onChange={(e) => setPreconditions(e.target.value)}
              placeholder="例如：已安装洋葱学园 APP 且处于未登录状态（支持 {{CRED:<id>:username}} 占位符）"
              className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm"
            />
          </label>

          <label className="block space-y-1">
            <span className="text-xs font-medium text-slate-700">
              执行步骤（每行一步，格式：操作动作 | 预期结果）
            </span>
            <textarea
              rows={5}
              value={stepsText}
              onChange={(e) => setStepsText(e.target.value)}
              placeholder={"打开登录页 | 展示用户名与密码输入框\n输入 {{CRED:xxx:username}} 与 {{CRED:xxx:password}} 并提交 | 成功进入首页"}
              className="w-full rounded-lg border border-slate-200 px-3 py-2 text-xs font-mono"
            />
          </label>

          {editingCase && (
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">变更说明（写入修订历史）</span>
              <input
                value={changeReason}
                onChange={(e) => setChangeReason(e.target.value)}
                placeholder="例如：补全可见文本断言与弱网异常步骤"
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm"
              />
            </label>
          )}
        </div>

        <div className="px-5 py-3.5 border-t border-slate-200 bg-slate-50 flex justify-end gap-2">
          <button
            type="button"
            onClick={onClose}
            className="rounded-lg border border-slate-200 bg-white px-4 py-2 text-xs text-slate-700 hover:bg-slate-100"
          >
            取消
          </button>
          <button
            type="submit"
            disabled={saving}
            className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-4 py-2 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
          >
            {saving && <Loader2 className="w-3.5 h-3.5 animate-spin" />}
            {editingCase ? "保存为新修订" : "创建测试用例"}
          </button>
        </div>
      </form>
    </div>
  );
}

// ============================================================================
// 3. 用例修订历史抽屉
// ============================================================================

interface CaseRevisionsDrawerProps {
  testCase: TestCaseItem | null;
  onClose: () => void;
}

export function CaseRevisionsDrawer({ testCase, onClose }: CaseRevisionsDrawerProps) {
  const adapter = usePlatformAdapter();
  const [revisions, setRevisions] = useState<TestCaseRevisionItem[]>([]);
  const [loading, setLoading] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  useDrawerEscapeFocus(testCase !== null, onClose);

  useEffect(() => {
    if (!testCase) {
      setRevisions([]);
      return;
    }
    let active = true;
    setLoading(true);
    setErrorMsg(null);
    void adapter.requirements
      .listTestCaseRevisions(testCase.id)
      .then((list) => {
        if (active) setRevisions(list);
      })
      .catch((err) => {
        if (active) setErrorMsg(formatError(err, "加载修订历史失败"));
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [adapter, testCase]);

  if (!testCase) return null;

  return (
    <div
      className="fixed inset-0 z-50 flex justify-end bg-slate-900/40 backdrop-blur-[1px]"
      role="dialog"
      aria-modal="true"
      aria-label="测试用例修订历史"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="w-full max-w-xl bg-white h-full shadow-2xl flex flex-col border-l border-slate-200">
        <div className="px-5 py-4 border-b border-slate-200 flex items-start justify-between gap-3">
          <div>
            <div className="flex items-center gap-2">
              <History className="w-4 h-4 text-blue-600" />
              <h3 className="text-base font-semibold text-slate-900">修订历史</h3>
            </div>
            <p className="text-xs text-slate-500 mt-0.5 line-clamp-1">{testCase.title}</p>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭修订历史抽屉"
            className="rounded-lg p-1.5 text-slate-400 hover:bg-slate-100 hover:text-slate-700"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <div className="flex-1 overflow-y-auto p-5 space-y-3">
          {loading ? (
            <div className="flex items-center justify-center py-10 text-xs text-slate-500 gap-2">
              <Loader2 className="w-4 h-4 animate-spin" />
              正在加载修订记录...
            </div>
          ) : errorMsg ? (
            <div className="rounded-lg border border-rose-200 bg-rose-50 px-3 py-2 text-xs text-rose-700">
              {errorMsg}
            </div>
          ) : revisions.length === 0 ? (
            <div className="text-center py-10 text-xs text-slate-400">暂无修订历史记录</div>
          ) : (
            revisions.map((rev) => (
              <div
                key={rev.id}
                className="rounded-xl border border-slate-200 bg-slate-50/70 p-3.5 space-y-2"
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-center gap-1.5">
                    <span className={`rounded border px-1.5 py-0.5 text-[11px] font-mono ${badgeClass("blue")}`}>
                      rev {rev.revision}
                    </span>
                    <span
                      className={`rounded border px-1.5 py-0.5 text-[11px] ${badgeClass(
                        rev.source === "agent_edit"
                          ? "emerald"
                          : rev.source === "human_edit"
                            ? "amber"
                            : "neutral",
                      )}`}
                    >
                      {revisionSourceLabels[rev.source] ?? rev.source}
                    </span>
                  </div>
                  <span className="text-[11px] text-slate-400">{formatDateTime(rev.created_at)}</span>
                </div>
                <div className="text-xs font-semibold text-slate-900">{rev.title}</div>
                {rev.change_reason && (
                  <div className="text-xs text-slate-600">变更说明：{rev.change_reason}</div>
                )}
                <div className="flex flex-wrap gap-2 text-[11px] text-slate-500">
                  <span>平台：{platformLabels[rev.platform] ?? rev.platform}</span>
                  <span>优先级：{rev.priority}</span>
                  <span className="font-mono">断言：{rev.assertion_spec}</span>
                </div>
                {rev.steps.length > 0 && (
                  <ol className="list-decimal list-inside text-[11px] text-slate-600 bg-white rounded-lg border border-slate-100 p-2 space-y-0.5">
                    {rev.steps.map((st, i) => (
                      <li key={i}>
                        {st.action}
                        {st.expected ? ` → ${st.expected}` : ""}
                      </li>
                    ))}
                  </ol>
                )}
              </div>
            ))
          )}
        </div>
      </div>
    </div>
  );
}
