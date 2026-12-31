import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  Bot,
  Plus,
  RefreshCw,
  Pencil,
  Trash2,
  Wifi,
  WifiOff,
  Link2,
  Unlink,
  Activity,
  CheckCircle2,
  AlertTriangle,
  MessageSquare,
  HelpCircle,
  ChevronDown,
  ChevronRight,
  Bell,
  Send,
} from "lucide-react";
import { ConfirmDialog } from "../../components/ConfirmDialog";
import { SlideOverDrawer } from "../../components/SlideOverDrawer";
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
  FeishuBotItem,
  FeishuBotProbeResult,
  UpsertFeishuBotPayload,
} from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";

interface FeishuBotsFeatureProps {
  agents: AgentItem[];
  bots: FeishuBotItem[];
  onRefreshGlobal: () => Promise<void>;
  onOpenAgentChat: (agentId: string) => void;
}

function emptyBotForm(): UpsertFeishuBotPayload {
  return {
    name: "",
    description: "",
    app_id: "",
    app_secret: "",
    api_base: "https://open.feishu.cn",
    notify_receive_id: "",
    notify_receive_id_type: "open_id",
    enabled: true,
  };
}

export function FeishuBotsFeature({
  agents,
  bots,
  onRefreshGlobal,
  onOpenAgentChat,
}: FeishuBotsFeatureProps) {
  const adapter = usePlatformAdapter();
  const { pushToast } = useToast();
  const [busyId, setBusyId] = useState<string | null>(null);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);
  const [probeResults, setProbeResults] = useState<Record<string, FeishuBotProbeResult>>({});
  const [bindSelections, setBindSelections] = useState<Record<string, string>>({});
  const [showGuide, setShowGuide] = useState(bots.length === 0);
  const [confirmDeleteBot, setConfirmDeleteBot] = useState<FeishuBotItem | null>(null);

  // Create / Edit modal state
  const [editorOpen, setEditorOpen] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [form, setForm] = useState<UpsertFeishuBotPayload>(emptyBotForm);

  useEffect(() => {
    const next: Record<string, string> = {};
    for (const b of bots) {
      next[b.id] = b.bound_agent_id ?? "";
    }
    setBindSelections(next);
  }, [bots]);

  const refresh = useCallback(async () => {
    setFeedback(null);
    await onRefreshGlobal();
  }, [onRefreshGlobal]);

  function openNew() {
    setEditingId(null);
    setForm(emptyBotForm());
    setEditorOpen(true);
    setFeedback(null);
  }

  function openEdit(bot: FeishuBotItem) {
    setEditingId(bot.id);
    setForm({
      name: bot.name,
      description: bot.description,
      app_id: bot.app_id,
      app_secret: "",
      api_base: bot.api_base,
      notify_receive_id: bot.notify_receive_id ?? "",
      notify_receive_id_type: bot.notify_receive_id_type ?? "open_id",
      enabled: bot.enabled,
    });
    setEditorOpen(true);
    setFeedback(null);
  }

  async function handleSave(e: FormEvent) {
    e.preventDefault();
    setBusyId("save");
    setFeedback(null);
    try {
      const payload: UpsertFeishuBotPayload = {
        ...form,
        name: form.name.trim(),
        description: form.description.trim(),
        app_id: form.app_id.trim(),
        api_base: form.api_base.trim() || "https://open.feishu.cn",
        app_secret: form.app_secret?.trim() ? form.app_secret.trim() : undefined,
        notify_receive_id: form.notify_receive_id?.trim() ? form.notify_receive_id.trim() : null,
        notify_receive_id_type: form.notify_receive_id_type || "open_id",
      };
      if (editingId) {
        await adapter.feishuBots.update(editingId, payload);
        setFeedback({ kind: "ok", text: `已更新飞书机器人「${payload.name}」。` });
      } else {
        await adapter.feishuBots.create(payload);
        setFeedback({
          kind: "ok",
          text: `已创建飞书机器人「${payload.name}」。现在可以将其绑定到指定功能的 Agent。`,
        });
      }
      setEditorOpen(false);
      await onRefreshGlobal();
    } catch (err) {
      setFeedback({ kind: "err", text: formatError(err, "保存飞书机器人失败") });
    } finally {
      setBusyId(null);
    }
  }

  async function handleDelete(bot: FeishuBotItem) {
    setBusyId(bot.id);
    setFeedback(null);
    try {
      await adapter.feishuBots.delete(bot.id);
      const msg = `已删除飞书机器人「${bot.name}」。`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
      setConfirmDeleteBot(null);
      await onRefreshGlobal();
    } catch (err) {
      const msg = formatError(err, "删除飞书机器人失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusyId(null);
    }
  }

  async function handleProbe(bot: FeishuBotItem) {
    setBusyId(bot.id);
    setFeedback(null);
    try {
      const res = await adapter.feishuBots.probe(bot.id);
      setProbeResults((prev) => ({ ...prev, [bot.id]: res }));
      setFeedback({
        kind: res.ok ? "ok" : "err",
        text: res.ok
          ? `机器人「${res.bot_name || bot.name}」检测通过：${res.detail}`
          : `检测失败：${res.detail}`,
      });
      await onRefreshGlobal();
    } catch (err) {
      setFeedback({ kind: "err", text: formatError(err, "探测飞书机器人失败") });
    } finally {
      setBusyId(null);
    }
  }

  async function handleBindAgent(bot: FeishuBotItem, targetAgentId: string | null) {
    setBusyId(bot.id);
    setFeedback(null);
    try {
      const updated = await adapter.feishuBots.bindAgent(bot.id, targetAgentId);
      const msg = updated.bound_agent_name
        ? `已将飞书机器人「${updated.name}」唯一绑定到 Agent「${updated.bound_agent_name}」。`
        : `已解除飞书机器人「${updated.name}」的 Agent 绑定。`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
      await onRefreshGlobal();
    } catch (err) {
      const msg = formatError(err, "绑定 Agent 失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusyId(null);
    }
  }

  async function handleToggleConn(bot: FeishuBotItem) {
    setBusyId(bot.id);
    setFeedback(null);
    try {
      if (bot.connection.state === "connected" || bot.connection.state === "connecting") {
        await adapter.feishuBots.disconnect(bot.id);
        setFeedback({ kind: "ok", text: `已断开「${bot.name}」的飞书长连接。` });
      } else {
        await adapter.feishuBots.connect(bot.id);
        setFeedback({ kind: "ok", text: `正在建立「${bot.name}」的官方飞书 WebSocket 长连接...` });
      }
      await onRefreshGlobal();
    } catch (err) {
      setFeedback({ kind: "err", text: formatError(err, "切换长连接状态失败") });
    } finally {
      setBusyId(null);
    }
  }

  async function handleSendTestNotification(bot: FeishuBotItem) {
    setBusyId(bot.id);
    setFeedback(null);
    try {
      const msg = await adapter.feishuBots.sendTestNotification(bot.id);
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
    } catch (err) {
      const msg = formatError(err, "发送测试通知失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusyId(null);
    }
  }

  return (
    <div className="max-w-6xl mx-auto space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <p className="text-xs text-slate-500">
          官方 WebSocket 长连接直连，严格遵守
          <strong className="text-slate-700 font-medium"> 1 对 1 Agent 绑定</strong>
          ，任务完成或失败自动推送飞书通知。
        </p>
        <div className="flex items-center gap-2 shrink-0">
          <button
            type="button"
            onClick={() => void refresh()}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50"
          >
            <RefreshCw className="w-3.5 h-3.5" />
            刷新状态
          </button>
          <button
            type="button"
            onClick={openNew}
            className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700 shadow-2xs"
          >
            <Plus className="w-3.5 h-3.5" />
            新增飞书机器人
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

      {/* 概览统计 + 可折叠配置指引 */}
      <div className="grid grid-cols-1 sm:grid-cols-3 gap-3">
        <div className="rounded-xl border border-slate-200 bg-white p-3.5">
          <div className="text-[11px] text-slate-500">已配置机器人</div>
          <div className="mt-1 text-xl font-bold text-slate-900">{bots.length}</div>
        </div>
        <div className="rounded-xl border border-slate-200 bg-white p-3.5">
          <div className="text-[11px] text-slate-500">长连接实时在线</div>
          <div className="mt-1 text-xl font-bold text-emerald-600">
            {bots.filter((b) => b.connection.state === "connected").length}
          </div>
        </div>
        <div className="rounded-xl border border-slate-200 bg-white p-3.5">
          <div className="text-[11px] text-slate-500">已建立 1 对 1 Agent 绑定</div>
          <div className="mt-1 text-xl font-bold text-blue-600">
            {bots.filter((b) => Boolean(b.bound_agent_id)).length}
          </div>
        </div>
      </div>

      <div className="rounded-xl border border-blue-100 bg-blue-50/40 overflow-hidden">
        <button
          type="button"
          onClick={() => setShowGuide((v) => !v)}
          className="w-full px-4 py-2.5 flex items-center justify-between text-xs font-medium text-blue-900 hover:bg-blue-50/80 transition"
        >
          <span className="inline-flex items-center gap-1.5">
            <HelpCircle className="w-3.5 h-3.5 text-blue-600" />
            飞书开放平台配置指引（官方 WebSocket 长连接，无需公网服务器）
          </span>
          {showGuide ? <ChevronDown className="w-4 h-4" /> : <ChevronRight className="w-4 h-4" />}
        </button>
        {showGuide && (
          <div className="px-4 pb-3.5 pt-1 text-xs text-slate-700 space-y-1 border-t border-blue-100/80">
            <div>
              1. 在飞书开放平台创建企业自建应用，开通「机器人」能力及消息权限（
              <code className="font-mono">im:message</code> /{" "}
              <code className="font-mono">im:message.p2p_msg:readonly</code> /{" "}
              <code className="font-mono">im:message.group_at_msg:readonly</code>）；若需读取飞书需求文档再开通{" "}
              <code className="font-mono">docx:document:readonly</code>。
            </div>
            <div>
              2. 在「事件与回调」中选择<strong>「使用长连接接收事件」</strong>并订阅{" "}
              <code className="font-mono">im.message.receive_v1</code>，即可直接在本机客户端实时收发对话。
            </div>
          </div>
        )}
      </div>

      {/* 新增 / 编辑右侧抽屉 */}
      <SlideOverDrawer
        open={editorOpen}
        title={
          <>
            <Bot className="w-4 h-4 text-blue-600" />
            {editingId ? "编辑飞书机器人" : "新增飞书机器人"}
          </>
        }
        subtitle="App Secret 采用本地 AES-256-GCM 加密保存；配置通知接收 ID 后可接收对应 Agent 任务完成/失败推送。"
        widthClass="max-w-xl"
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
              form="feishu-bot-editor-form"
              disabled={busyId === "save"}
              className="rounded-lg bg-blue-600 px-4 py-2 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
            >
              {busyId === "save" ? "保存中..." : "保存飞书机器人"}
            </button>
          </>
        }
      >
        <form
          id="feishu-bot-editor-form"
          onSubmit={(e) => void handleSave(e)}
          className="space-y-4"
        >
          <div className="grid grid-cols-1 gap-4">
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">机器人名称 *</span>
              <input
                required
                value={form.name}
                onChange={(e) => setForm({ ...form, name: e.target.value })}
                placeholder="例如：需求拆分飞书助手"
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm"
              />
            </label>
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">飞书 App ID *</span>
              <input
                required
                value={form.app_id}
                onChange={(e) => setForm({ ...form, app_id: e.target.value })}
                placeholder="cli_a1b2c3d4e5f6..."
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm font-mono"
              />
            </label>
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">
                飞书 App Secret {editingId ? "（留空保留原加密密钥）" : "*"}
              </span>
              <input
                type="password"
                required={!editingId}
                value={form.app_secret ?? ""}
                onChange={(e) => setForm({ ...form, app_secret: e.target.value })}
                placeholder={editingId ? "••••••••（留空不修改）" : "输入 App Secret（本地 AES-GCM 加密存储）"}
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm font-mono"
              />
            </label>
            <label className="block space-y-1">
              <span className="text-xs font-medium text-slate-700">飞书开放平台 API Base</span>
              <input
                value={form.api_base}
                onChange={(e) => setForm({ ...form, api_base: e.target.value })}
                placeholder="https://open.feishu.cn"
                className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm font-mono"
              />
            </label>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
              <label className="block space-y-1">
                <span className="text-xs font-medium text-slate-700">
                  任务通知接收 ID（可选）
                </span>
                <input
                  value={form.notify_receive_id ?? ""}
                  onChange={(e) => {
                    const val = e.target.value;
                    const trimmed = val.trim();
                    const inferredType = trimmed.startsWith("oc_")
                      ? "chat_id"
                      : trimmed.includes("@")
                        ? "email"
                        : trimmed.startsWith("ou_")
                          ? "open_id"
                          : form.notify_receive_id_type || "open_id";
                    setForm({
                      ...form,
                      notify_receive_id: val,
                      notify_receive_id_type: inferredType,
                    });
                  }}
                  placeholder="个人 ou_xxx / 群聊 oc_xxx"
                  className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm font-mono"
                />
              </label>
              <label className="block space-y-1">
                <span className="text-xs font-medium text-slate-700">通知接收 ID 类型</span>
                <select
                  value={form.notify_receive_id_type ?? "open_id"}
                  onChange={(e) => setForm({ ...form, notify_receive_id_type: e.target.value })}
                  className="w-full rounded-lg border border-slate-200 bg-white px-3 py-2 text-sm"
                >
                  <option value="open_id">个人 open_id（ou_...）</option>
                  <option value="chat_id">群聊 / 会话 chat_id（oc_...）</option>
                  <option value="user_id">用户 user_id</option>
                  <option value="email">飞书绑定邮箱 email</option>
                </select>
              </label>
            </div>
          </div>

          <label className="block space-y-1">
            <span className="text-xs font-medium text-slate-700">备注说明</span>
            <input
              value={form.description}
              onChange={(e) => setForm({ ...form, description: e.target.value })}
              placeholder="描述该机器人负责的群聊或业务场景"
              className="w-full rounded-lg border border-slate-200 px-3 py-2 text-sm"
            />
          </label>

          <label className="inline-flex items-center gap-2 text-sm text-slate-700">
            <input
              type="checkbox"
              checked={form.enabled}
              onChange={(e) => setForm({ ...form, enabled: e.target.checked })}
              className="rounded border-slate-300"
            />
            启用该机器人（启动后自动建立官方 WebSocket 长连接）
          </label>
        </form>
      </SlideOverDrawer>

      {/* 机器人卡片列表 */}
      {bots.length === 0 ? (
        <div className="rounded-xl border border-dashed border-slate-300 bg-white p-10 text-center space-y-2">
          <Bot className="w-8 h-8 text-slate-300 mx-auto" />
          <div className="text-sm font-medium text-slate-700">尚未添加任何飞书机器人</div>
          <p className="text-xs text-slate-500">
            点击右上角「新增飞书机器人」，创建后即可与对应功能的 Agent 建立 1 对 1 绑定。
          </p>
        </div>
      ) : (
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
          {bots.map((bot) => {
            const connBadge = formatFeishuConnState(bot.connection.state);
            const probe = probeResults[bot.id];
            const busy = busyId === bot.id;
            const selectedAgentId = bindSelections[bot.id] ?? "";

            return (
              <div
                key={bot.id}
                className="rounded-xl border border-slate-200 bg-white p-5 space-y-4 shadow-2xs"
              >
                <div className="flex items-start justify-between gap-3">
                  <div className="min-w-0">
                    <div className="flex items-center gap-2 flex-wrap">
                      <Bot className="w-4 h-4 text-blue-600 shrink-0" />
                      <h3 className="text-base font-semibold text-slate-900 truncate">
                        {bot.name}
                      </h3>
                      <span
                        className={`rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(
                          connBadge.tone,
                        )}`}
                      >
                        {connBadge.label}
                      </span>
                      {!bot.enabled && (
                        <span
                          className={`rounded-full border px-2 py-0.5 text-[11px] ${badgeClass("neutral")}`}
                        >
                          已停用
                        </span>
                      )}
                    </div>
                    <div className="mt-1 text-xs text-slate-500 font-mono truncate">
                      App ID: {bot.app_id}
                      {bot.bot_name ? ` · 飞书应用名: ${bot.bot_name}` : ""}
                    </div>
                    {bot.description && (
                      <p className="mt-1 text-xs text-slate-500">{bot.description}</p>
                    )}
                  </div>

                  <div className="flex items-center gap-1 shrink-0">
                    <button
                      type="button"
                      onClick={() => openEdit(bot)}
                      title="编辑机器人"
                      className="rounded-lg p-1.5 text-slate-500 hover:bg-slate-100 hover:text-slate-800"
                    >
                      <Pencil className="w-4 h-4" />
                    </button>
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => setConfirmDeleteBot(bot)}
                      title="删除机器人"
                      className="rounded-lg p-1.5 text-slate-500 hover:bg-rose-50 hover:text-rose-600"
                    >
                      <Trash2 className="w-4 h-4" />
                    </button>
                  </div>
                </div>

                {/* 1-to-1 Agent 绑定区 */}
                <div className="rounded-lg border border-slate-200 bg-slate-50 p-3 space-y-2.5">
                  <div className="flex items-center justify-between gap-2 text-xs">
                    <span className="font-medium text-slate-700 flex items-center gap-1.5">
                      <Link2 className="w-3.5 h-3.5 text-blue-600" />
                      唯一绑定的 Agent（1 对 1）
                    </span>
                    {bot.bound_agent_id && (
                      <button
                        type="button"
                        onClick={() => onOpenAgentChat(bot.bound_agent_id!)}
                        className="inline-flex items-center gap-1 text-blue-600 hover:underline font-medium"
                      >
                        <MessageSquare className="w-3 h-3" />
                        打开该 Agent 对话
                      </button>
                    )}
                  </div>

                  {bot.bound_agent_id ? (
                    (() => {
                      const boundAgent = agents.find((a) => a.id === bot.bound_agent_id);
                      const isDisabled = boundAgent ? !boundAgent.enabled : false;
                      return (
                        <div
                          className={`flex items-center justify-between gap-2 rounded-lg bg-white border px-3 py-2 ${
                            isDisabled ? "border-amber-300" : "border-emerald-200"
                          }`}
                        >
                          <div className="min-w-0">
                            <div className="flex items-center gap-1.5 flex-wrap">
                              <span className="text-sm font-medium text-slate-900 truncate">
                                {bot.bound_agent_name}
                              </span>
                              {isDisabled && (
                                <span
                                  className={`rounded-full border px-1.5 py-0.2 text-[10px] font-medium ${badgeClass("amber")}`}
                                >
                                  已停用（暂停响应飞书）
                                </span>
                              )}
                            </div>
                            <div className="text-[11px] text-slate-500">
                              功能分类：
                              {agentCategoryLabels[bot.bound_agent_category ?? ""] ??
                                bot.bound_agent_category}
                            </div>
                          </div>
                          <button
                            type="button"
                            disabled={busy}
                            onClick={() => void handleBindAgent(bot, null)}
                            className="inline-flex items-center gap-1 rounded-lg border border-rose-200 bg-rose-50 px-2.5 py-1 text-xs font-medium text-rose-700 hover:bg-rose-100 disabled:opacity-50 shrink-0"
                          >
                            <Unlink className="w-3.5 h-3.5" />
                            解绑
                          </button>
                        </div>
                      );
                    })()
                  ) : (
                    <div className="flex items-center gap-2">
                      <select
                        value={selectedAgentId}
                        onChange={(e) =>
                          setBindSelections((prev) => ({ ...prev, [bot.id]: e.target.value }))
                        }
                        className="flex-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs text-slate-800"
                      >
                        <option value="">选择要绑定的空闲 Agent...</option>
                        {agents.map((ag) => {
                          const occupiedByOther =
                            Boolean(ag.feishu_bot_id) && ag.feishu_bot_id !== bot.id;
                          return (
                            <option key={ag.id} value={ag.id} disabled={occupiedByOther}>
                              {ag.name}（{agentCategoryLabels[ag.category] ?? ag.category}）
                              {!ag.enabled ? " [已停用]" : ""}
                              {occupiedByOther ? ` [已绑定: ${ag.feishu_bot_name}]` : ""}
                            </option>
                          );
                        })}
                      </select>
                      <button
                        type="button"
                        disabled={busy || !selectedAgentId}
                        onClick={() => void handleBindAgent(bot, selectedAgentId)}
                        className="rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-40"
                      >
                        绑定
                      </button>
                    </div>
                  )}
                </div>

                {/* 主动任务结果通知配置状态 */}
                <div className="rounded-lg border border-slate-200 bg-slate-50/70 px-3 py-2 flex flex-wrap items-center justify-between gap-2 text-xs">
                  <div className="min-w-0 flex items-center gap-1.5">
                    <Bell className="w-3.5 h-3.5 text-amber-600 shrink-0" />
                    <span className="text-slate-600 shrink-0">任务通知目标：</span>
                    {bot.notify_receive_id ? (
                      <span className="font-mono text-slate-800 truncate">
                        {bot.notify_receive_id}{" "}
                        <span className="text-slate-400">
                          ({bot.notify_receive_id_type || "open_id"})
                        </span>
                      </span>
                    ) : (
                      <span className="text-amber-700">
                        未设置（在飞书给机器人发条消息即可自动捕获，或点右上角编辑手填）
                      </span>
                    )}
                  </div>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => void handleSendTestNotification(bot)}
                    className="inline-flex items-center gap-1 rounded-md border border-slate-200 bg-white px-2.5 py-1 text-[11px] font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-50 shrink-0"
                  >
                    <Send className="w-3 h-3 text-blue-600" />
                    发测试通知
                  </button>
                </div>

                {/* 长连接实时状态与操作 */}
                <div className="text-[11px] text-slate-500 space-y-1">
                  <div className="flex flex-wrap gap-x-4 gap-y-1">
                    <span>收包计数：{bot.connection.events_received}</span>
                    <span>最近连接：{formatDateTime(bot.connection.last_connected_at)}</span>
                    <span>最近事件：{formatDateTime(bot.connection.last_event_at)}</span>
                  </div>
                  {bot.connection.last_error && (
                    <div className="text-rose-600 break-all">
                      最近错误：{bot.connection.last_error}
                    </div>
                  )}
                </div>

                {probe && (
                  <div
                    className={`rounded-lg border px-3 py-2 text-xs flex items-start gap-2 ${
                      probe.ok
                        ? "border-emerald-200 bg-emerald-50 text-emerald-800"
                        : "border-amber-200 bg-amber-50 text-amber-800"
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

                <div className="flex flex-wrap items-center gap-2 pt-1 border-t border-slate-100">
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => void handleToggleConn(bot)}
                    className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-50"
                  >
                    {bot.connection.state === "connected" ||
                    bot.connection.state === "connecting" ? (
                      <>
                        <WifiOff className="w-3.5 h-3.5 text-rose-600" />
                        断开长连接
                      </>
                    ) : (
                      <>
                        <Wifi className="w-3.5 h-3.5 text-emerald-600" />
                        启动长连接
                      </>
                    )}
                  </button>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => void handleProbe(bot)}
                    className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-50"
                  >
                    <Activity className="w-3.5 h-3.5 text-blue-600" />
                    连通性检测
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      )}
      <ConfirmDialog
        open={confirmDeleteBot !== null}
        title={`删除飞书机器人「${confirmDeleteBot?.name ?? ""}」？`}
        description="删除后会立即断开该机器人的长连接并自动解除其与 Agent 的 1 对 1 绑定。"
        busy={busyId !== null}
        onCancel={() => setConfirmDeleteBot(null)}
        onConfirm={() => confirmDeleteBot && void handleDelete(confirmDeleteBot)}
      />
    </div>
  );
}
