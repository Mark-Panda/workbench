import { useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import {
  AlertTriangle,
  Bot,
  CheckCircle2,
  Loader2,
  MessageSquare,
  RotateCcw,
  Send,
  Sparkles,
  X,
  XCircle,
} from "lucide-react";
import { badgeClass, formatDateTime, formatError } from "../../lib/labels";
import type {
  AgentItem,
  CaseContentSnapshot,
  CaseEditSession,
  ProposalItem,
  RequirementItem,
} from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";

interface CaseEditDrawerProps {
  open: boolean;
  requirement: RequirementItem;
  selectedCaseIds: string[];
  agents: AgentItem[];
  onClose: () => void;
  onApplied: (summaryMsg: string) => Promise<void>;
}

const proposalActionMeta: Record<
  string,
  { label: string; tone: "blue" | "emerald" | "amber" | "rose" | "neutral" }
> = {
  create: { label: "新增用例", tone: "emerald" },
  update: { label: "修改用例", tone: "blue" },
  archive: { label: "归档用例", tone: "amber" },
};

const proposalStatusMeta: Record<
  string,
  { label: string; tone: "blue" | "emerald" | "amber" | "rose" | "neutral" }
> = {
  pending: { label: "待审核确认", tone: "amber" },
  partially_applied: { label: "已部分应用", tone: "blue" },
  applied: { label: "已全部应用", tone: "emerald" },
  rejected: { label: "已拒绝", tone: "rose" },
  superseded: { label: "已被新提案取代", tone: "neutral" },
};

const fieldLabels: Record<string, string> = {
  title: "用例标题",
  acceptance_id: "验收编号",
  module_path: "所属模块",
  platform: "测试平台",
  priority: "优先级",
  preconditions: "前置条件",
  target_url: "目标 URL",
  steps: "执行步骤",
  assertion_spec: "断言规格",
  archived: "归档状态",
};

function readSnapshotField(snapshot: CaseContentSnapshot | null, field: string): string {
  if (!snapshot) return "—";
  const record = snapshot as unknown as Record<string, unknown>;
  const val = record[field];
  if (val === null || val === undefined || val === "") return "—";
  if (field === "steps" && Array.isArray(val)) {
    return val
      .map((s, i) => {
        if (s && typeof s === "object") {
          const item = s as { action?: string; expected?: string };
          return `${i + 1}. ${item.action ?? ""}${item.expected ? ` → ${item.expected}` : ""}`;
        }
        return `${i + 1}. ${String(s)}`;
      })
      .join("\n");
  }
  if (typeof val === "boolean") {
    return val ? "是（已归档）" : "否（活跃）";
  }
  return String(val);
}

export function CaseEditDrawer({
  open,
  requirement,
  selectedCaseIds,
  agents,
  onClose,
  onApplied,
}: CaseEditDrawerProps) {
  const adapter = usePlatformAdapter();
  const returnFocusRef = useRef<HTMLElement | null>(null);
  const enabledAgents = useMemo(() => agents.filter((a) => a.enabled), [agents]);

  const [agentId, setAgentId] = useState<string>("");
  const [session, setSession] = useState<CaseEditSession | null>(null);
  const [historySessions, setHistorySessions] = useState<CaseEditSession[]>([]);
  const [input, setInput] = useState("");
  const [sending, setSending] = useState(false);
  const [applying, setApplying] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [noticeMsg, setNoticeMsg] = useState<string | null>(null);
  const [checkedItems, setCheckedItems] = useState<Record<string, boolean>>({});

  useEffect(() => {
    if (!open) return;
    const defaultAgent =
      enabledAgents.find((a) => a.category === "prd") ??
      enabledAgents.find((a) => a.category === "test") ??
      enabledAgents[0];
    setAgentId((prev) => prev || defaultAgent?.id || "");
    setErrorMsg(null);
    setNoticeMsg(null);
    void adapter.caseEdit
      .listSessions(requirement.id)
      .then((list) => setHistorySessions(list))
      .catch(() => setHistorySessions([]));
  }, [open, adapter, requirement.id, enabledAgents]);

  useEffect(() => {
    if (open) {
      if (!returnFocusRef.current && document.activeElement instanceof HTMLElement) {
        returnFocusRef.current = document.activeElement;
      }
      const onKey = (e: KeyboardEvent) => {
        if (e.key === "Escape") onClose();
      };
      window.addEventListener("keydown", onKey);
      return () => window.removeEventListener("keydown", onKey);
    }
    const target = returnFocusRef.current;
    returnFocusRef.current = null;
    if (target && document.contains(target)) {
      target.focus();
    }
    return undefined;
  }, [open, onClose]);

  function syncCheckedFromSession(next: CaseEditSession) {
    const map: Record<string, boolean> = {};
    for (const item of next.proposal?.items ?? []) {
      map[item.item_id] = !item.applied && !item.stale;
    }
    setCheckedItems(map);
  }

  if (!open) return null;

  const activeProposal = session?.proposal ?? null;
  const selectableItems: ProposalItem[] = (activeProposal?.items ?? []).filter((i) => !i.applied);
  const selectedIds = selectableItems
    .filter((i) => checkedItems[i.item_id])
    .map((i) => i.item_id);
  const proposalEditable =
    activeProposal !== null &&
    (activeProposal.status === "pending" || activeProposal.status === "partially_applied");

  async function handleSend(e: FormEvent) {
    e.preventDefault();
    const text = input.trim();
    if (!text || sending) return;
    setSending(true);
    setErrorMsg(null);
    setNoticeMsg(null);
    try {
      let current = session;
      if (!current) {
        current = await adapter.caseEdit.createSession({
          requirement_id: requirement.id,
          case_ids: selectedCaseIds,
          agent_id: agentId || null,
        });
      }
      const updated = await adapter.caseEdit.sendMessage({
        session_id: current.id,
        content: text,
      });
      setSession(updated);
      syncCheckedFromSession(updated);
      setInput("");
      const list = await adapter.caseEdit.listSessions(requirement.id).catch(() => historySessions);
      setHistorySessions(list);
    } catch (err) {
      setErrorMsg(formatError(err, "生成用例修改提案失败"));
    } finally {
      setSending(false);
    }
  }

  async function handleApplySelected() {
    if (!activeProposal || selectedIds.length === 0 || applying) return;
    setApplying(true);
    setErrorMsg(null);
    setNoticeMsg(null);
    try {
      const res = await adapter.caseEdit.applyProposal({
        proposal_id: activeProposal.id,
        item_ids: selectedIds,
        allow_partial: true,
      });
      if (session) {
        const refreshed = await adapter.caseEdit.getSession(session.id);
        setSession(refreshed);
        syncCheckedFromSession(refreshed);
      }
      const msg =
        res.conflicts.length > 0
          ? `已应用 ${res.applied_item_ids.length} 项变更，${res.conflicts.length} 项因版本冲突跳过。`
          : `已成功应用 ${res.applied_item_ids.length} 项用例变更并记录修订历史（来源：Agent 修改）。`;
      setNoticeMsg(msg);
      await onApplied(msg);
    } catch (err) {
      setErrorMsg(formatError(err, "应用变更提案失败"));
    } finally {
      setApplying(false);
    }
  }

  async function handleReject() {
    if (!activeProposal || applying) return;
    setApplying(true);
    setErrorMsg(null);
    try {
      await adapter.caseEdit.rejectProposal(activeProposal.id);
      if (session) {
        const refreshed = await adapter.caseEdit.getSession(session.id);
        setSession(refreshed);
        syncCheckedFromSession(refreshed);
      }
      setNoticeMsg("已拒绝该提案，未修改任何测试用例。");
    } catch (err) {
      setErrorMsg(formatError(err, "拒绝提案失败"));
    } finally {
      setApplying(false);
    }
  }

  async function handleSelectHistory(sessionId: string) {
    setErrorMsg(null);
    setNoticeMsg(null);
    try {
      const loaded = await adapter.caseEdit.getSession(sessionId);
      setSession(loaded);
      syncCheckedFromSession(loaded);
    } catch (err) {
      setErrorMsg(formatError(err, "加载历史对话失败"));
    }
  }

  function handleStartFresh() {
    setSession(null);
    setCheckedItems({});
    setErrorMsg(null);
    setNoticeMsg(null);
  }

  const scopeLabel =
    (session ? session.scope_case_ids.length : selectedCaseIds.length) > 0
      ? `已勾选 ${session ? session.scope_case_ids.length : selectedCaseIds.length} 条用例`
      : `当前需求全部未归档用例（${requirement.cases.filter((c) => !c.archived).length} 条）`;

  return (
    <div
      className="fixed inset-0 z-50 flex justify-end bg-slate-900/40 backdrop-blur-[1px]"
      role="dialog"
      aria-modal="true"
      aria-label="对话式修改测试用例"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="w-full max-w-2xl bg-white h-full shadow-2xl flex flex-col border-l border-slate-200">
        {/* 头部 */}
        <div className="px-5 py-4 border-b border-slate-200 flex items-start justify-between gap-3">
          <div className="space-y-1">
            <div className="flex items-center gap-2">
              <MessageSquare className="w-4 h-4 text-blue-600" />
              <h3 className="text-base font-semibold text-slate-900">
                对话式修改用例（ADK-Rust 提案审核）
              </h3>
            </div>
            <p className="text-xs text-slate-500">
              所有修改均先生成结构化字段 Diff 提案，经人工逐项勾选确认后才落库并写入修订历史。
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭对话修改抽屉"
            className="rounded-lg p-1.5 text-slate-400 hover:bg-slate-100 hover:text-slate-700"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* 作用域与 Agent 配置条 */}
        <div className="px-5 py-3 bg-slate-50 border-b border-slate-200 flex flex-wrap items-center justify-between gap-2 text-xs">
          <div className="flex flex-wrap items-center gap-2">
            <span className={`rounded border px-2 py-0.5 font-medium ${badgeClass("blue")}`}>
              作用范围：{scopeLabel}
            </span>
            {!session && (
              <div className="flex items-center gap-1.5">
                <Bot className="w-3.5 h-3.5 text-slate-500" />
                <select
                  value={agentId}
                  onChange={(e) => setAgentId(e.target.value)}
                  className="rounded-md border border-slate-200 bg-white px-2 py-1 text-xs"
                >
                  <option value="">默认已启用模型</option>
                  {enabledAgents.map((a) => (
                    <option key={a.id} value={a.id}>
                      {a.name}
                    </option>
                  ))}
                </select>
              </div>
            )}
          </div>
          <div className="flex items-center gap-2">
            {historySessions.length > 0 && (
              <select
                value={session?.id ?? ""}
                onChange={(e) => {
                  if (e.target.value) void handleSelectHistory(e.target.value);
                  else handleStartFresh();
                }}
                className="rounded-md border border-slate-200 bg-white px-2 py-1 text-xs max-w-[180px]"
              >
                <option value="">新对话会话</option>
                {historySessions.map((s, idx) => (
                  <option key={s.id} value={s.id}>
                    历史会话 #{historySessions.length - idx} ({formatDateTime(s.updated_at)})
                  </option>
                ))}
              </select>
            )}
            {session && (
              <button
                type="button"
                onClick={handleStartFresh}
                className="inline-flex items-center gap-1 rounded-md border border-slate-200 bg-white px-2 py-1 text-xs text-slate-600 hover:bg-slate-100"
              >
                <RotateCcw className="w-3 h-3" />
                新会话
              </button>
            )}
          </div>
        </div>

        {/* 主内容滚动区：对话消息 + 提案 Diff */}
        <div className="flex-1 overflow-y-auto px-5 py-4 space-y-4">
          {errorMsg && (
            <div className="rounded-lg border border-rose-200 bg-rose-50 px-3 py-2 text-xs text-rose-700">
              {errorMsg}
            </div>
          )}
          {noticeMsg && (
            <div className="rounded-lg border border-emerald-200 bg-emerald-50 px-3 py-2 text-xs text-emerald-800">
              {noticeMsg}
            </div>
          )}

          {/* 对话历史 */}
          {!session || session.messages.length === 0 ? (
            <div className="rounded-xl border border-dashed border-slate-200 bg-slate-50/70 p-4 space-y-2.5 text-xs text-slate-600">
              <div className="font-medium text-slate-800 flex items-center gap-1.5">
                <Sparkles className="w-3.5 h-3.5 text-blue-600" />
                可直接用自然语言或结构化指令描述修改意图：
              </div>
              <div className="flex flex-wrap gap-1.5">
                {[
                  "把所有选中用例的断言补全为更具体的可见文本校验，并补充异常边界步骤",
                  "新增：弱网超时断网恢复后的页面重试校验",
                  "为登录相关用例补充加密测试账号占位符与前置条件",
                ].map((sample) => (
                  <button
                    key={sample}
                    type="button"
                    onClick={() => setInput(sample)}
                    className="rounded-lg border border-slate-200 bg-white px-2.5 py-1 text-left text-[11px] text-slate-700 hover:border-blue-300 hover:text-blue-700 transition"
                  >
                    {sample}
                  </button>
                ))}
              </div>
            </div>
          ) : (
            <div className="space-y-2.5">
              {session.messages.map((m) => (
                <div
                  key={m.id}
                  className={`rounded-xl px-3.5 py-2.5 text-xs leading-relaxed ${
                    m.role === "user"
                      ? "bg-blue-600 text-white ml-10"
                      : "bg-slate-100 text-slate-800 mr-6"
                  }`}
                >
                  <div className="flex items-center justify-between gap-2 mb-1 opacity-75 text-[10px]">
                    <span>{m.role === "user" ? "我" : "用例编辑 Agent"}</span>
                    <span>{formatDateTime(m.created_at)}</span>
                  </div>
                  <div className="whitespace-pre-wrap">{m.content}</div>
                </div>
              ))}
            </div>
          )}

          {/* 提案审核区 */}
          {activeProposal && (
            <div className="rounded-xl border border-slate-200 bg-white overflow-hidden shadow-2xs">
              <div className="px-4 py-3 bg-slate-50 border-b border-slate-200 flex flex-wrap items-center justify-between gap-2">
                <div className="space-y-0.5">
                  <div className="flex items-center gap-2">
                    <span className="text-xs font-semibold text-slate-900">
                      变更提案（共 {activeProposal.items.length} 项）
                    </span>
                    <span
                      className={`rounded border px-1.5 py-0.5 text-[10px] font-medium ${badgeClass(
                        proposalStatusMeta[activeProposal.status]?.tone ?? "neutral",
                      )}`}
                    >
                      {proposalStatusMeta[activeProposal.status]?.label ?? activeProposal.status}
                    </span>
                  </div>
                  <div className="text-[11px] text-slate-600">{activeProposal.summary}</div>
                </div>

                {proposalEditable && selectableItems.length > 0 && (
                  <div className="flex items-center gap-2">
                    <button
                      type="button"
                      disabled={applying}
                      onClick={() => void handleReject()}
                      className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs text-slate-700 hover:bg-rose-50 hover:text-rose-700 disabled:opacity-50"
                    >
                      <XCircle className="w-3.5 h-3.5" />
                      拒绝提案
                    </button>
                    <button
                      type="button"
                      disabled={applying || selectedIds.length === 0}
                      onClick={() => void handleApplySelected()}
                      className="inline-flex items-center gap-1 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
                    >
                      {applying ? (
                        <Loader2 className="w-3.5 h-3.5 animate-spin" />
                      ) : (
                        <CheckCircle2 className="w-3.5 h-3.5" />
                      )}
                      应用已勾选 ({selectedIds.length})
                    </button>
                  </div>
                )}
              </div>

              {activeProposal.items.length === 0 ? (
                <div className="p-4 text-xs text-slate-500">
                  本次对话未产生可应用的字段变更，可继续补充更具体的修改说明。
                </div>
              ) : (
                <div className="divide-y divide-slate-100">
                  {activeProposal.items.map((item) => {
                    const actMeta = proposalActionMeta[item.action] ?? {
                      label: item.action,
                      tone: "neutral" as const,
                    };
                    const isChecked = Boolean(checkedItems[item.item_id]);
                    const diffFields =
                      item.changed_fields.length > 0
                        ? item.changed_fields
                        : item.action === "create"
                          ? ["title", "platform", "steps", "assertion_spec"]
                          : ["archived"];

                    return (
                      <div key={item.item_id} className="p-3.5 space-y-2.5">
                        <div className="flex items-start justify-between gap-2">
                          <label className="flex items-start gap-2 cursor-pointer">
                            {proposalEditable && !item.applied && (
                              <input
                                type="checkbox"
                                checked={isChecked}
                                onChange={(e) =>
                                  setCheckedItems((prev) => ({
                                    ...prev,
                                    [item.item_id]: e.target.checked,
                                  }))
                                }
                                className="mt-0.5"
                              />
                            )}
                            <div className="space-y-1">
                              <div className="flex flex-wrap items-center gap-1.5">
                                <span
                                  className={`rounded border px-1.5 py-0.5 text-[10px] font-medium ${badgeClass(
                                    actMeta.tone,
                                  )}`}
                                >
                                  {actMeta.label}
                                </span>
                                <span className="text-xs font-semibold text-slate-900">
                                  {item.after?.title ?? item.case_title ?? "未命名用例"}
                                </span>
                                {item.base_revision !== null && (
                                  <span className="text-[10px] font-mono text-slate-500">
                                    rev {item.base_revision}
                                    {item.current_revision !== null &&
                                    item.current_revision !== item.base_revision
                                      ? ` (当前已是 rev ${item.current_revision})`
                                      : ""}
                                  </span>
                                )}
                                {item.applied && (
                                  <span
                                    className={`rounded border px-1.5 py-0.5 text-[10px] ${badgeClass(
                                      "emerald",
                                    )}`}
                                  >
                                    已应用
                                  </span>
                                )}
                                {item.stale && !item.applied && (
                                  <span
                                    className={`inline-flex items-center gap-0.5 rounded border px-1.5 py-0.5 text-[10px] ${badgeClass(
                                      "rose",
                                    )}`}
                                  >
                                    <AlertTriangle className="w-3 h-3" />
                                    基线修订已变更（可能冲突）
                                  </span>
                                )}
                              </div>
                              {item.change_reason && (
                                <div className="text-[11px] text-slate-500">
                                  原因：{item.change_reason}
                                </div>
                              )}
                            </div>
                          </label>
                        </div>

                        {/* 字段级 Diff */}
                        <div className="space-y-1.5 pl-5">
                          {diffFields.map((field) => (
                            <div
                              key={field}
                              className="rounded-lg border border-slate-100 bg-slate-50 p-2 text-[11px] space-y-1"
                            >
                              <div className="font-medium text-slate-600">
                                {fieldLabels[field] ?? field}
                              </div>
                              <div className="grid grid-cols-1 md:grid-cols-2 gap-2">
                                {item.before && (
                                  <div className="rounded bg-rose-50/70 border border-rose-100 px-2 py-1 text-rose-800 whitespace-pre-wrap font-mono break-all">
                                    <span className="text-[10px] text-rose-500 block">修改前</span>
                                    {readSnapshotField(item.before, field)}
                                  </div>
                                )}
                                {item.after && (
                                  <div
                                    className={`rounded bg-emerald-50/70 border border-emerald-100 px-2 py-1 text-emerald-900 whitespace-pre-wrap font-mono break-all ${
                                      item.before ? "" : "md:col-span-2"
                                    }`}
                                  >
                                    <span className="text-[10px] text-emerald-600 block">修改后</span>
                                    {readSnapshotField(item.after, field)}
                                  </div>
                                )}
                              </div>
                            </div>
                          ))}
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          )}
        </div>

        {/* 底部输入框 */}
        <form
          onSubmit={(e) => void handleSend(e)}
          className="px-5 py-3.5 border-t border-slate-200 bg-white flex items-end gap-2"
        >
          <textarea
            rows={2}
            value={input}
            onChange={(e) => setInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.shiftKey) {
                e.preventDefault();
                void handleSend(e);
              }
            }}
            placeholder="输入修改要求（Enter 发送，Shift+Enter 换行）。例如：把断言细化为 visible_text:登录成功，并补充弱网异常用例..."
            className="flex-1 rounded-xl border border-slate-200 px-3 py-2 text-xs outline-none focus:border-blue-400 resize-none"
          />
          <button
            type="submit"
            disabled={sending || !input.trim()}
            className="inline-flex items-center gap-1.5 rounded-xl bg-blue-600 px-4 py-2.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50 shrink-0"
          >
            {sending ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Send className="w-3.5 h-3.5" />}
            生成提案
          </button>
        </form>
      </div>
    </div>
  );
}
