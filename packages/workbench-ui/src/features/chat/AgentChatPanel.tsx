import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import {
  Bot,
  Send,
  Trash2,
  Sparkles,
  Wrench,
  CheckCircle2,
  AlertTriangle,
  ExternalLink,
  Wifi,
  WifiOff,
  Loader2,
  Copy,
  Check,
  ZoomIn,
  X,
  ChevronDown,
  ChevronRight,
} from "lucide-react";
import { CategoryAvatar } from "../../components/CategoryAvatar";
import { ConfirmDialog } from "../../components/ConfirmDialog";
import { MarkdownContent } from "../../components/MarkdownContent";
import { useToast } from "../../components/ToastContext";
import {
  agentCategoryLabels,
  badgeClass,
  formatDateTime,
  formatError,
  formatFeishuConnState,
} from "../../lib/labels";
import type {
  AgentItem,
  ChatMessageItem,
  FeishuBotItem,
  NavSection,
  ToolExecutionRecord,
} from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";

interface AgentChatPanelProps {
  agents: AgentItem[];
  feishuBots: FeishuBotItem[];
  selectedAgentId: string | null;
  onSelectAgent: (agentId: string) => void;
  onNavigate?: (section: NavSection) => void;
  compact?: boolean;
}

const QUICK_PROMPTS_BY_CATEGORY: Record<string, Array<{ label: string; prompt: string }>> = {
  prd: [
    {
      label: "拆解商品搜索需求",
      prompt:
        "拆分需求：\n## 商品搜索模块\n- 支持关键词模糊搜索与历史记录展示\n- 无结果时展示空状态与推荐商品",
    },
    { label: "查看已有需求清单", prompt: "查看当前所有已保存的需求列表" },
    { label: "查看已有测试用例", prompt: "列出当前全部测试用例" },
  ],
  test: [
    { label: "执行 Web 自动化冒烟", prompt: "测试 https://example.com 页面是否正常访问" },
    { label: "查看最近测试报告", prompt: "查看最近的自动化测试执行记录" },
    { label: "查看待测用例", prompt: "列出当前全部测试用例" },
  ],
  device: [
    { label: "扫描本机在线设备", prompt: "扫描当前本机在线设备" },
    { label: "运行本机环境诊断", prompt: "运行本机环境依赖诊断" },
  ],
  general: [
    { label: "扫描本机在线设备", prompt: "扫描当前本机在线设备" },
    { label: "查看全部需求与用例", prompt: "查看当前所有需求与用例" },
    { label: "查看最近测试记录", prompt: "查看最近的自动化测试记录" },
  ],
};

function ToolCard({
  tc,
  onNavigate,
  onPreviewImage,
}: {
  tc: ToolExecutionRecord;
  onNavigate?: (section: NavSection) => void;
  onPreviewImage: (url: string) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const hasArgs = tc.arguments && Object.keys(tc.arguments).length > 0;

  return (
    <div className="rounded-xl border border-slate-200/90 bg-slate-50/90 p-2.5 text-xs space-y-1.5">
      <div className="flex items-center justify-between gap-2">
        <button
          type="button"
          onClick={() => hasArgs && setExpanded((v) => !v)}
          className="inline-flex items-center gap-1.5 font-medium text-slate-800 text-left min-w-0"
        >
          {tc.ok ? (
            <CheckCircle2 className="w-3.5 h-3.5 text-emerald-600 shrink-0" />
          ) : (
            <AlertTriangle className="w-3.5 h-3.5 text-amber-600 shrink-0" />
          )}
          <Wrench className="w-3 h-3 text-slate-400 shrink-0" />
          <span className="font-mono truncate">{tc.tool_name}</span>
          {hasArgs &&
            (expanded ? (
              <ChevronDown className="w-3 h-3 text-slate-400 shrink-0" />
            ) : (
              <ChevronRight className="w-3 h-3 text-slate-400 shrink-0" />
            ))}
        </button>
        {tc.navigate_target && onNavigate && (
          <button
            type="button"
            onClick={() => onNavigate(tc.navigate_target as NavSection)}
            className="inline-flex items-center gap-1 text-[11px] font-medium text-blue-600 hover:underline shrink-0"
          >
            前往查看
            <ExternalLink className="w-3 h-3" />
          </button>
        )}
      </div>
      <div className="text-slate-600 leading-relaxed">{tc.summary}</div>
      {expanded && hasArgs && (
        <pre className="rounded-lg bg-slate-900 text-slate-200 p-2 text-[11px] font-mono overflow-x-auto">
          {JSON.stringify(tc.arguments, null, 2)}
        </pre>
      )}
      {tc.image_data_url && (
        <button
          type="button"
          onClick={() => onPreviewImage(tc.image_data_url!)}
          className="group relative mt-1 inline-block rounded-lg overflow-hidden border border-slate-200 bg-slate-950"
        >
          <img
            src={tc.image_data_url}
            alt={tc.tool_name}
            className="max-h-52 object-contain"
          />
          <span className="absolute right-2 bottom-2 rounded-md bg-slate-900/75 px-1.5 py-1 text-[10px] text-white inline-flex items-center gap-1 opacity-0 group-hover:opacity-100 transition">
            <ZoomIn className="w-3 h-3" />
            放大
          </span>
        </button>
      )}
    </div>
  );
}

export function AgentChatPanel({
  agents,
  feishuBots,
  selectedAgentId,
  onSelectAgent,
  onNavigate,
  compact = false,
}: AgentChatPanelProps) {
  const adapter = usePlatformAdapter();
  const { pushToast } = useToast();
  const [messages, setMessages] = useState<ChatMessageItem[]>([]);
  const [pendingUserMsg, setPendingUserMsg] = useState<ChatMessageItem | null>(null);
  const [loading, setLoading] = useState(false);
  const [sending, setSending] = useState(false);
  const [input, setInput] = useState("");
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [lightboxImg, setLightboxImg] = useState<string | null>(null);
  const [confirmClearOpen, setConfirmClearOpen] = useState(false);
  const endRef = useRef<HTMLDivElement | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);

  const enabledAgents = useMemo(() => agents.filter((a) => a.enabled), [agents]);
  const disabledAgents = useMemo(() => agents.filter((a) => !a.enabled), [agents]);
  const activeAgent = useMemo(
    () =>
      enabledAgents.find((a) => a.id === selectedAgentId) ??
      agents.find((a) => a.id === selectedAgentId) ??
      enabledAgents[0] ??
      agents[0] ??
      null,
    [agents, enabledAgents, selectedAgentId],
  );
  const compactAgents = useMemo(() => {
    if (activeAgent && !activeAgent.enabled) {
      return [...enabledAgents, activeAgent];
    }
    return enabledAgents;
  }, [activeAgent, enabledAgents]);

  const boundBot = useMemo(() => {
    if (!activeAgent?.feishu_bot_id) return null;
    return feishuBots.find((b) => b.id === activeAgent.feishu_bot_id) ?? null;
  }, [activeAgent, feishuBots]);

  const loadMessages = useCallback(async () => {
    if (!activeAgent) {
      setMessages([]);
      return;
    }
    setLoading(true);
    setErrorMsg(null);
    try {
      const list = await adapter.chat.listMessages(activeAgent.id);
      setMessages(list);
    } catch (err) {
      setErrorMsg(formatError(err, "加载对话记录失败"));
    } finally {
      setLoading(false);
    }
  }, [adapter, activeAgent]);

  useEffect(() => {
    setPendingUserMsg(null);
    void loadMessages();
  }, [loadMessages]);

  // 自动调整输入框高度（1~5 行）
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 132)}px`;
  }, [input]);

  // 实时同步飞书机器人对话或后台对话更新
  useEffect(() => {
    if (!activeAgent) return;
    let active = true;
    let unlisten: (() => void) | undefined;
    void adapter.events
      .subscribe((evt) => {
        if (!active) return;
        if (evt.type === "chat_updated" && evt.agent_id === activeAgent.id) {
          void loadMessages();
        }
      })
      .then((fn) => {
        if (active) unlisten = fn;
        else fn();
      });
    return () => {
      active = false;
      unlisten?.();
    };
  }, [adapter, activeAgent, loadMessages]);

  useEffect(() => {
    endRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [messages.length, pendingUserMsg, sending]);

  useEffect(() => {
    if (!lightboxImg) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setLightboxImg(null);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [lightboxImg]);

  async function handleSend(e?: FormEvent, overrideText?: string) {
    e?.preventDefault();
    if (!activeAgent || sending) return;
    const text = (overrideText ?? input).trim();
    if (!text) return;

    setSending(true);
    setErrorMsg(null);
    if (!overrideText) {
      setInput("");
    }
    // 乐观渲染用户消息，消除等待模型返回期间的“假死”感
    setPendingUserMsg({
      id: `optimistic_${Date.now()}`,
      agent_id: activeAgent.id,
      role: "user",
      content: text,
      source: "desktop",
      feishu_chat_id: null,
      feishu_sender_name: null,
      tool_calls: [],
      created_at: new Date().toISOString(),
    });

    try {
      const res = await adapter.chat.sendMessage(activeAgent.id, text);
      setPendingUserMsg(null);
      setMessages((prev) => {
        const ids = new Set(prev.map((m) => m.id));
        const next = [...prev];
        if (!ids.has(res.user_message.id)) next.push(res.user_message);
        if (!ids.has(res.assistant_message.id)) next.push(res.assistant_message);
        return next;
      });
    } catch (err) {
      setPendingUserMsg(null);
      const msg = formatError(err, "发送消息失败");
      setErrorMsg(msg);
      pushToast("error", msg);
    } finally {
      setSending(false);
    }
  }

  async function handleClear() {
    if (!activeAgent) return;
    try {
      await adapter.chat.clearMessages(activeAgent.id);
      setMessages([]);
      setConfirmClearOpen(false);
      pushToast("success", `已清空「${activeAgent.name}」的本地对话记录`);
    } catch (err) {
      const msg = formatError(err, "清空对话失败");
      setErrorMsg(msg);
      pushToast("error", msg);
    }
  }

  function handleCopyMessage(msg: ChatMessageItem) {
    void navigator.clipboard?.writeText(msg.content).then(() => {
      setCopiedId(msg.id);
      setTimeout(() => setCopiedId(null), 1500);
    });
  }

  const displayedMessages = useMemo(() => {
    if (!pendingUserMsg) return messages;
    const alreadySynced = messages.some(
      (m) => m.role === "user" && m.content === pendingUserMsg.content && m.created_at >= pendingUserMsg.created_at.slice(0, 16),
    );
    return alreadySynced ? messages : [...messages, pendingUserMsg];
  }, [messages, pendingUserMsg]);

  const quickPrompts =
    QUICK_PROMPTS_BY_CATEGORY[activeAgent?.category ?? "general"] ??
    QUICK_PROMPTS_BY_CATEGORY.general;

  return (
    <div className={`flex h-full min-h-0 ${compact ? "flex-col" : "gap-4"}`}>
      {/* 独立全屏页面时的左侧 Agent 切换栏 */}
      {!compact && (
        <aside className="w-72 shrink-0 rounded-2xl border border-slate-200/90 bg-white flex flex-col overflow-hidden shadow-2xs">
          <div className="px-4 py-3.5 border-b border-slate-100 flex items-center justify-between">
            <div className="text-sm font-semibold text-slate-900 flex items-center gap-2">
              <Sparkles className="w-4 h-4 text-blue-600" />
              切换功能 Agent
            </div>
            <span className="rounded-full bg-emerald-50 border border-emerald-200 px-2 py-0.5 text-[11px] font-medium text-emerald-700">
              {enabledAgents.length} 个生效
            </span>
          </div>
          <div className="flex-1 overflow-y-auto p-2.5 space-y-1.5">
            {enabledAgents.map((ag) => {
              const selected = activeAgent?.id === ag.id;
              const bot = ag.feishu_bot_id
                ? feishuBots.find((b) => b.id === ag.feishu_bot_id)
                : null;
              return (
                <button
                  key={ag.id}
                  type="button"
                  onClick={() => onSelectAgent(ag.id)}
                  className={`w-full text-left rounded-xl px-3 py-2.5 transition border ${
                    selected
                      ? "bg-blue-50/90 border-blue-200 shadow-2xs"
                      : "bg-white border-transparent hover:bg-slate-50 hover:border-slate-200/70"
                  }`}
                >
                  <div className="flex items-start gap-2.5">
                    <CategoryAvatar category={ag.category} size="md" />
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center justify-between gap-1.5">
                        <span
                          className={`text-sm font-semibold truncate ${
                            selected ? "text-blue-900" : "text-slate-800"
                          }`}
                        >
                          {ag.name}
                        </span>
                        <span
                          className={`shrink-0 rounded-full border px-1.5 py-0.2 text-[10px] ${badgeClass(
                            selected ? "blue" : "neutral",
                          )}`}
                        >
                          {agentCategoryLabels[ag.category] ?? ag.category}
                        </span>
                      </div>
                      <p className="text-[11px] text-slate-500 line-clamp-1 mt-0.5">
                        {ag.description || "自定义智能体"}
                      </p>
                      {bot && (
                        <div className="mt-1.5 flex items-center gap-1 flex-wrap">
                          <span className="inline-flex items-center gap-1 text-[10px] font-medium text-emerald-700 bg-emerald-50 border border-emerald-200/80 rounded-full px-2 py-0.2 max-w-full">
                            <span
                              className={`w-1.5 h-1.5 rounded-full shrink-0 ${
                                bot.connection.state === "connected"
                                  ? "bg-emerald-500"
                                  : "bg-slate-400"
                              }`}
                            />
                            <Bot className="w-3 h-3 shrink-0" />
                            <span className="truncate">{bot.name}</span>
                          </span>
                          {bot.notify_receive_id && (
                            <span className="rounded-full bg-blue-50 border border-blue-200/80 text-blue-700 px-1.5 py-0.2 text-[9px] font-medium">
                              通知就绪
                            </span>
                          )}
                        </div>
                      )}
                    </div>
                  </div>
                </button>
              );
            })}

            {disabledAgents.length > 0 && (
              <div className="pt-2.5 mt-2 border-t border-slate-100 space-y-1">
                <div className="px-2 text-[10px] font-medium text-slate-400">
                  已停用（仅查看历史记录）
                </div>
                {disabledAgents.map((ag) => {
                  const selected = activeAgent?.id === ag.id;
                  return (
                    <button
                      key={ag.id}
                      type="button"
                      onClick={() => onSelectAgent(ag.id)}
                      className={`w-full text-left rounded-xl px-3 py-2 transition border opacity-65 hover:opacity-90 ${
                        selected
                          ? "bg-slate-100 border-slate-300"
                          : "bg-white border-transparent hover:bg-slate-50"
                      }`}
                    >
                      <div className="flex items-center justify-between gap-1.5">
                        <span className="text-xs font-medium text-slate-700 truncate">
                          {ag.name}
                        </span>
                        <span className="shrink-0 rounded-full bg-slate-100 border border-slate-200 px-1.5 py-0.2 text-[10px] text-slate-500">
                          {agentCategoryLabels[ag.category] ?? ag.category} · 停用
                        </span>
                      </div>
                    </button>
                  );
                })}
              </div>
            )}
          </div>
        </aside>
      )}

      {/* 主对话区域 */}
      <div className="flex-1 min-w-0 flex flex-col rounded-2xl border border-slate-200/90 bg-white overflow-hidden shadow-2xs">
        {/* 顶部栏 */}
        <div className="px-4 py-3 border-b border-slate-100 bg-slate-50/70 space-y-2.5">
          {compact && (
            <div className="flex items-center gap-1.5 overflow-x-auto pb-1">
              {compactAgents.map((ag) => {
                const selected = activeAgent?.id === ag.id;
                return (
                  <button
                    key={ag.id}
                    type="button"
                    onClick={() => onSelectAgent(ag.id)}
                    className={`shrink-0 inline-flex items-center gap-1.5 rounded-xl border px-2.5 py-1.5 text-xs font-medium transition ${
                      selected
                        ? "bg-blue-600 text-white border-blue-600 shadow-2xs"
                        : "bg-white text-slate-700 border-slate-200 hover:bg-slate-100"
                    } ${!ag.enabled ? "opacity-65" : ""}`}
                  >
                    <span>
                      {ag.name}
                      {!ag.enabled ? " (停用)" : ""}
                    </span>
                    {ag.feishu_bot_id && (
                      <Bot
                        className={`w-3 h-3 ${selected ? "text-blue-100" : "text-emerald-600"}`}
                      />
                    )}
                  </button>
                );
              })}
            </div>
          )}

          {activeAgent ? (
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2.5 min-w-0">
                <CategoryAvatar category={activeAgent.category} size="md" />
                <div className="min-w-0">
                  <div className="flex items-center gap-2 flex-wrap">
                    <h3 className="text-sm font-semibold text-slate-900 truncate">
                      {activeAgent.name}
                    </h3>
                    <span
                      className={`rounded-full border px-2 py-0.2 text-[10px] font-medium ${badgeClass("blue")}`}
                    >
                      {agentCategoryLabels[activeAgent.category] ?? activeAgent.category}
                    </span>
                    <span className="text-[11px] text-slate-500">
                      {activeAgent.model_label} · SKILL {activeAgent.bound_skill_ids.length} · MCP{" "}
                      {activeAgent.bound_mcp_ids.length}
                    </span>
                  </div>
                  <div className="mt-0.5 flex items-center gap-2 flex-wrap text-xs">
                    {boundBot ? (
                      <span
                        className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.2 text-[10px] font-medium ${badgeClass(
                          formatFeishuConnState(boundBot.connection.state).tone,
                        )}`}
                      >
                        {boundBot.connection.state === "connected" ? (
                          <Wifi className="w-3 h-3" />
                        ) : (
                          <WifiOff className="w-3 h-3" />
                        )}
                        飞书机器人「{boundBot.name}」·{" "}
                        {formatFeishuConnState(boundBot.connection.state).label}
                      </span>
                    ) : (
                      <button
                        type="button"
                        onClick={() => onNavigate?.("feishu-bots")}
                        className="inline-flex items-center gap-1 text-[11px] text-slate-500 hover:text-blue-600 transition"
                      >
                        <Bot className="w-3 h-3" />
                        未绑定飞书机器人（前往绑定）
                      </button>
                    )}
                  </div>
                </div>
              </div>

              <button
                type="button"
                onClick={() => setConfirmClearOpen(true)}
                disabled={messages.length === 0 || sending}
                className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs text-slate-600 hover:bg-slate-50 hover:text-rose-600 disabled:opacity-40 transition"
              >
                <Trash2 className="w-3.5 h-3.5" />
                清空
              </button>
            </div>
          ) : (
            <div className="text-sm text-slate-500">暂无可用 Agent，请先在 Agent 管理中创建。</div>
          )}
        </div>

        {/* 消息内容区 */}
        <div className="flex-1 overflow-y-auto p-4 md:p-5 space-y-4 bg-gradient-to-b from-slate-50/40 to-white">
          {errorMsg && (
            <div className="rounded-xl border border-rose-200 bg-rose-50 px-3.5 py-2.5 text-xs text-rose-700 flex items-center gap-2">
              <AlertTriangle className="w-4 h-4 shrink-0" />
              <span>{errorMsg}</span>
            </div>
          )}

          {loading ? (
            <div className="py-16 text-center text-xs text-slate-400 flex items-center justify-center gap-2">
              <Loader2 className="w-4 h-4 animate-spin text-blue-500" />
              正在加载对话历史...
            </div>
          ) : displayedMessages.length === 0 ? (
            <div className="py-12 px-4 text-center space-y-4 max-w-lg mx-auto">
              <div className="flex justify-center">
                <CategoryAvatar category={activeAgent?.category ?? "general"} size="md" />
              </div>
              <div>
                <div className="text-base font-semibold text-slate-900">
                  你好，我是「{activeAgent?.name ?? "Agent"}」
                </div>
                <p className="text-xs text-slate-500 mt-1.5 leading-relaxed">
                  {activeAgent?.description ||
                    "切换不同功能的 Agent 后，对话历史自动独立隔离并启用对应的专业工具集。"}
                  {boundBot
                    ? ` 你也可以直接在飞书私聊或 @「${boundBot.name}」，对话与执行结果将实时同步到这里。`
                    : ""}
                </p>
              </div>
              <div className="flex flex-wrap justify-center gap-2 pt-1">
                {quickPrompts.map((item) => (
                  <button
                    key={item.label}
                    type="button"
                    onClick={() => void handleSend(undefined, item.prompt)}
                    className="rounded-xl border border-slate-200 bg-white px-3.5 py-2 text-xs font-medium text-slate-700 hover:border-blue-300 hover:bg-blue-50/50 hover:text-blue-700 transition shadow-2xs"
                  >
                    {item.label}
                  </button>
                ))}
              </div>
            </div>
          ) : (
            displayedMessages.map((msg) => {
              const isUser = msg.role === "user";
              const isFeishu = msg.source === "feishu";
              return (
                <div
                  key={msg.id}
                  className={`group flex flex-col ${isUser ? "items-end" : "items-start"}`}
                >
                  <div className="flex items-center gap-1.5 mb-1 px-1 text-[11px] text-slate-400">
                    <span className="font-medium text-slate-500">
                      {isUser
                        ? isFeishu
                          ? msg.feishu_sender_name || "飞书用户"
                          : "我"
                        : activeAgent?.name ?? "Agent"}
                    </span>
                    {isFeishu && (
                      <span className="inline-flex items-center gap-1 rounded-full bg-indigo-50 text-indigo-700 border border-indigo-200 px-1.5 py-0.2 text-[10px] font-medium">
                        <Bot className="w-2.5 h-2.5" />
                        飞书同步
                      </span>
                    )}
                    <span>{formatDateTime(msg.created_at)}</span>
                    {!isUser && (
                      <button
                        type="button"
                        onClick={() => handleCopyMessage(msg)}
                        title="复制回复内容"
                        className="opacity-0 group-hover:opacity-100 inline-flex items-center gap-0.5 rounded px-1 py-0.5 text-[10px] text-slate-400 hover:bg-slate-100 hover:text-slate-700 transition"
                      >
                        {copiedId === msg.id ? (
                          <>
                            <Check className="w-3 h-3 text-emerald-600" />
                            已复制
                          </>
                        ) : (
                          <>
                            <Copy className="w-3 h-3" />
                            复制
                          </>
                        )}
                      </button>
                    )}
                  </div>

                  <div
                    className={`max-w-[88%] rounded-2xl px-4 py-3 shadow-2xs ${
                      isUser
                        ? "bg-blue-600 text-white rounded-tr-md"
                        : "bg-white border border-slate-200/90 text-slate-800 rounded-tl-md"
                    }`}
                  >
                    {isUser ? (
                      <div className="text-sm whitespace-pre-wrap break-words leading-relaxed">
                        {msg.content}
                      </div>
                    ) : (
                      <MarkdownContent content={msg.content} />
                    )}

                    {!isUser &&
                      onNavigate &&
                      (msg.content.includes("HTTP 401") ||
                        msg.content.includes("Invalid token") ||
                        msg.content.includes("调用模型「") ||
                        msg.content.includes("模型配置")) && (
                        <div className="mt-3 pt-2.5 border-t border-rose-100 flex flex-wrap items-center gap-2">
                          <button
                            type="button"
                            onClick={() => onNavigate("models")}
                            className="inline-flex items-center gap-1.5 rounded-lg border border-blue-200 bg-blue-50 px-2.5 py-1 text-xs font-medium text-blue-700 hover:bg-blue-100 transition"
                          >
                            <ExternalLink className="w-3 h-3" />
                            前往「模型配置」检查 API 密钥
                          </button>
                        </div>
                      )}

                    {!isUser &&
                      onNavigate &&
                      (msg.content.includes("飞书机器人") || msg.content.includes("99991672")) &&
                      !msg.content.includes("调用模型「") && (
                        <div className="mt-3 pt-2.5 border-t border-slate-100 flex flex-wrap items-center gap-2">
                          <button
                            type="button"
                            onClick={() => onNavigate("feishu-bots")}
                            className="inline-flex items-center gap-1.5 rounded-lg border border-indigo-200 bg-indigo-50 px-2.5 py-1 text-xs font-medium text-indigo-700 hover:bg-indigo-100 transition"
                          >
                            <Bot className="w-3 h-3" />
                            前往「飞书机器人管理」
                          </button>
                        </div>
                      )}

                    {!isUser && msg.tool_calls.length > 0 && (
                      <div className="mt-3 pt-2.5 border-t border-slate-100 space-y-2">
                        {msg.tool_calls.map((tc, idx) => (
                          <ToolCard
                            key={`${msg.id}_tc_${idx}`}
                            tc={tc}
                            onNavigate={onNavigate}
                            onPreviewImage={setLightboxImg}
                          />
                        ))}
                      </div>
                    )}
                  </div>
                </div>
              );
            })
          )}

          {sending && (
            <div className="flex items-start gap-2.5">
              <CategoryAvatar category={activeAgent?.category ?? "general"} size="sm" />
              <div className="inline-flex items-center gap-2 rounded-2xl rounded-tl-md border border-slate-200 bg-white px-3.5 py-2 text-xs text-slate-600 shadow-2xs">
                <Loader2 className="w-3.5 h-3.5 animate-spin text-blue-600" />
                <span>「{activeAgent?.name}」正在思考并调度本地工具...</span>
              </div>
            </div>
          )}
          <div ref={endRef} />
        </div>

        {/* 底部输入栏（支持中文输入法防误触发 + 自动增高） */}
        <form
          onSubmit={(e) => void handleSend(e)}
          className="p-3 border-t border-slate-200/80 bg-white space-y-2"
        >
          {activeAgent && !activeAgent.enabled && (
            <div className="rounded-xl border border-amber-200 bg-amber-50 px-3 py-2 text-xs text-amber-800 flex items-center justify-between gap-2">
              <span>
                该 Agent 当前已停用（每种类型仅允许 1 个 Agent 生效），历史消息只读。
              </span>
              {onNavigate && (
                <button
                  type="button"
                  onClick={() => onNavigate("agents")}
                  className="font-medium text-blue-700 hover:underline shrink-0"
                >
                  前往 Agent 管理启用
                </button>
              )}
            </div>
          )}
          <div className="flex items-end gap-2 rounded-2xl border border-slate-200 bg-slate-50/80 p-1.5 focus-within:border-blue-400 focus-within:bg-white focus-within:ring-2 focus-within:ring-blue-100 transition">
            <textarea
              ref={textareaRef}
              rows={1}
              value={input}
              onChange={(e) => setInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
                  e.preventDefault();
                  void handleSend();
                }
              }}
              placeholder={
                !activeAgent
                  ? "请先选择 Agent..."
                  : !activeAgent.enabled
                    ? "该 Agent 已停用，请先在 Agent 管理中设为生效..."
                    : `给「${activeAgent.name}」发送指令（Enter 发送，Shift+Enter 换行）...`
              }
              disabled={!activeAgent || !activeAgent.enabled || sending}
              className="flex-1 resize-none bg-transparent px-2.5 py-1.5 text-sm text-slate-900 outline-none max-h-36 leading-relaxed"
            />
            <button
              type="submit"
              disabled={!activeAgent || !activeAgent.enabled || sending || !input.trim()}
              className="inline-flex items-center gap-1.5 rounded-xl bg-blue-600 px-3.5 py-2 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-40 transition shrink-0"
            >
              {sending ? (
                <Loader2 className="w-3.5 h-3.5 animate-spin" />
              ) : (
                <Send className="w-3.5 h-3.5" />
              )}
              发送
            </button>
          </div>
        </form>
      </div>

      {/* 截图放大灯箱 */}
      {lightboxImg && (
        <div
          role="dialog"
          aria-modal="true"
          className="fixed inset-0 z-[80] bg-slate-950/80 backdrop-blur-xs flex items-center justify-center p-6"
          onClick={() => setLightboxImg(null)}
        >
          <button
            type="button"
            onClick={() => setLightboxImg(null)}
            aria-label="关闭大图预览"
            className="absolute top-4 right-4 rounded-xl bg-white/15 p-2 text-white hover:bg-white/25"
          >
            <X className="w-5 h-5" />
          </button>
          <img
            src={lightboxImg}
            alt="工具截图预览"
            className="max-h-[90vh] max-w-[90vw] rounded-xl shadow-2xl object-contain"
            onClick={(e) => e.stopPropagation()}
          />
        </div>
      )}

      {/* 清空会话确认弹窗 */}
      <ConfirmDialog
        open={confirmClearOpen}
        title={`清空「${activeAgent?.name ?? "Agent"}」对话记录？`}
        description="清空后仅删除该 Agent 的本地历史消息，不会影响其他 Agent 或已保存的需求与测试报告。"
        confirmLabel="确认清空"
        onCancel={() => setConfirmClearOpen(false)}
        onConfirm={() => void handleClear()}
      />
    </div>
  );
}
