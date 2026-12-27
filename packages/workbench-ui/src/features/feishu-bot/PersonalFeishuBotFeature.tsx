import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  Bot,
  CheckCircle2,
  KeyRound,
  RefreshCw,
  Send,
  ShieldAlert,
  Unlink,
  Plus,
  Wifi,
  WifiOff,
  Activity,
  Sparkles,
} from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import { badgeClass, formatDateTime, formatRunStatus } from "../../lib/labels";
import type {
  BindAttemptCreated,
  BotPreferences,
  FeishuBotDebugProbeResult,
  FeishuLongConnStatus,
  MyRunItem,
  PersonalBotOverview,
} from "../../lib/types";

interface PersonalFeishuBotFeatureProps {
  api: WorkbenchApiClient;
  tenantId: string;
  tenantRole: string;
}

export function PersonalFeishuBotFeature({
  api,
  tenantId,
  tenantRole,
}: PersonalFeishuBotFeatureProps) {
  const isTenantAdmin = tenantRole === "owner" || tenantRole === "admin";

  const [overview, setOverview] = useState<PersonalBotOverview | null>(null);
  const [myRuns, setMyRuns] = useState<MyRunItem[]>([]);
  const [longConn, setLongConn] = useState<FeishuLongConnStatus | null>(null);
  const [probeResult, setProbeResult] = useState<FeishuBotDebugProbeResult | null>(null);
  const [probing, setProbing] = useState(false);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  // Step-up verification state
  const [stepUpPassword, setStepUpPassword] = useState("");
  const [stepUpExpiresAt, setStepUpExpiresAt] = useState<string | null>(null);

  // Bind wizard state
  const [bindMode, setBindMode] = useState<"tenant_shared" | "dedicated">("dedicated");
  const [selectedSharedConnId, setSelectedSharedConnId] = useState("");
  const [appName, setAppName] = useState("我的测试助手机器人");
  const [feishuTenantKey, setFeishuTenantKey] = useState("");
  const [appId, setAppId] = useState("");
  const [appSecret, setAppSecret] = useState("");
  const [verificationToken, setVerificationToken] = useState("");
  const [activeAttempt, setActiveAttempt] = useState<BindAttemptCreated | null>(null);

  // Admin register shared connection panel
  const [showSharedForm, setShowSharedForm] = useState(false);
  const [sharedAppName, setSharedAppName] = useState("企业统一测试机器人");
  const [sharedTenantKey, setSharedTenantKey] = useState("");
  const [sharedAppId, setSharedAppId] = useState("");
  const [sharedAppSecret, setSharedAppSecret] = useState("");
  const [sharedVerifyToken, setSharedVerifyToken] = useState("");

  const loadAll = useCallback(
    async (signal?: AbortSignal) => {
      setLoading(true);
      setErrorMsg(null);
      try {
        const [botData, runsData, lcData] = await Promise.all([
          api.getMyFeishuBot(tenantId, signal),
          api.listMyRuns(tenantId, signal),
          api.getFeishuBotLongConnection(tenantId, signal).catch(() => null),
        ]);
        if (!signal?.aborted) {
          setOverview(botData);
          setMyRuns(runsData);
          setLongConn(lcData);
          if (botData.shared_connections.length > 0 && !selectedSharedConnId) {
            setSelectedSharedConnId(botData.shared_connections[0].id);
            setBindMode("tenant_shared");
          }
        }
      } catch (err) {
        if (!signal?.aborted) {
          setErrorMsg(err instanceof ApiClientError ? err.message : "读取个人飞书机器人状态失败");
        }
      } finally {
        if (!signal?.aborted) {
          setLoading(false);
        }
      }
    },
    [api, tenantId, selectedSharedConnId],
  );

  useEffect(() => {
    const controller = new AbortController();
    void loadAll(controller.signal);
    return () => controller.abort();
  }, [loadAll]);

  async function handleStepUp(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      const res = await api.verifyStepUp(tenantId, stepUpPassword, "personal_feishu_bind");
      setStepUpPassword("");
      setStepUpExpiresAt(res.expires_at);
      setNotice("已完成近期身份再验证，现在可以发起个人飞书机器人绑定或换绑。");
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "密码验证失败");
    } finally {
      setBusy(false);
    }
  }

  async function handleCreateAttempt(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      const created = await api.createFeishuBindAttempt(
        tenantId,
        bindMode === "tenant_shared"
          ? { mode: "tenant_shared", connection_id: selectedSharedConnId }
          : {
              mode: "dedicated",
              app_name: appName,
              feishu_tenant_key: feishuTenantKey,
              app_id: appId,
              app_secret: appSecret,
              verification_token: verificationToken,
            },
      );
      setAppSecret("");
      setVerificationToken("");
      setActiveAttempt(created);
      setNotice("已生成限时一次性绑定口令，请在目标机器人的飞书私聊中发送该口令（群聊无效）。");
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "创建绑定尝试失败");
    } finally {
      setBusy(false);
    }
  }

  async function handleConfirmAttempt(attemptId: string) {
    setBusy(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      await api.confirmFeishuBindAttempt(tenantId, attemptId);
      setActiveAttempt(null);
      setNotice("双端核验通过，个人飞书机器人已生效（若为换绑，旧绑定与旧卡片已即时作废）。");
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "尚未收到可信私聊验证或确认失败");
    } finally {
      setBusy(false);
    }
  }

  async function handleTogglePreference(key: keyof BotPreferences) {
    const binding = overview?.active_binding;
    if (!binding) return;
    setBusy(true);
    setErrorMsg(null);
    try {
      const currentVal =
        key === "test_reports" || key === "approvals"
          ? (binding.preferences[key] ?? true)
          : Boolean(binding.preferences[key]);
      const updatedPrefs: BotPreferences = {
        blocked: binding.preferences.blocked,
        failed: binding.preferences.failed,
        completed: binding.preferences.completed,
        milestones: binding.preferences.milestones,
        test_reports: binding.preferences.test_reports ?? true,
        approvals: binding.preferences.approvals ?? true,
        [key]: !currentVal,
      };
      await api.updateFeishuBotPreferences(tenantId, binding.etag, updatedPrefs);
      setNotice("已更新个人机器人通知偏好（在途卡片绑定版本保持有效）。");
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "更新通知偏好失败");
    } finally {
      setBusy(false);
    }
  }

  async function handleSendTest() {
    setBusy(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      const res = await api.sendFeishuBotTest(tenantId);
      setNotice(`测试消息结果（${res.state}）：${res.detail}`);
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "发送测试消息失败");
    } finally {
      setBusy(false);
    }
  }

  async function handleUnbind() {
    const binding = overview?.active_binding;
    if (!binding) return;
    setBusy(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      await api.unbindFeishuBot(tenantId, binding.etag);
      setNotice("已解除个人飞书机器人绑定，旧卡片与待发通知已立即失效（不影响项目飞书需求/用例同步）。");
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "解绑失败");
    } finally {
      setBusy(false);
    }
  }

  async function handleDebugProbe() {
    setProbing(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      const res = await api.debugProbeFeishuBot(tenantId);
      setProbeResult(res);
      setLongConn(res.long_connection);
      setNotice(res.detail);
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "飞书全链路诊断失败");
    } finally {
      setProbing(false);
    }
  }

  async function handleBootstrapEnv() {
    setBusy(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      const conn = await api.bootstrapFeishuEnvConnection(tenantId);
      setSelectedSharedConnId(conn.id);
      setBindMode("tenant_shared");
      setNotice(`已自动载入服务端飞书机器人「${conn.app_name}」（无需重复填写 App Secret）。`);
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "载入环境飞书应用失败");
    } finally {
      setBusy(false);
    }
  }

  async function handleRegisterShared(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setErrorMsg(null);
    try {
      await api.registerSharedFeishuConnection(tenantId, {
        app_name: sharedAppName,
        feishu_tenant_key: sharedTenantKey,
        app_id: sharedAppId,
        app_secret: sharedAppSecret,
        verification_token: sharedVerifyToken,
      });
      setSharedAppSecret("");
      setSharedVerifyToken("");
      setShowSharedForm(false);
      setNotice("已登记企业统一机器人连接（凭据仅加密写入云端，不回显）。");
      await loadAll();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "登记企业统一机器人失败");
    } finally {
      setBusy(false);
    }
  }

  const binding = overview?.active_binding ?? null;
  const latestAttempt = overview?.latest_attempt ?? null;

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-xl font-semibold text-slate-900">个人飞书机器人</h2>
          <p className="text-sm text-slate-500 mt-0.5">
            私聊通知与交互卡片严格按本人当前权限实时裁剪；自然语言绝不直接执行任意命令、SQL 或生产变更。
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            disabled={probing}
            onClick={() => void handleDebugProbe()}
            className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3 py-1.5 text-sm font-medium text-white hover:bg-blue-700 disabled:opacity-50"
          >
            <Activity className="w-4 h-4" />
            {probing ? "诊断中..." : "真实飞书全链路诊断"}
          </button>
          <button
            type="button"
            disabled={busy}
            onClick={() => void handleBootstrapEnv()}
            className="inline-flex items-center gap-1.5 rounded-lg border border-indigo-200 bg-indigo-50 px-3 py-1.5 text-sm font-medium text-indigo-700 hover:bg-indigo-100 disabled:opacity-50"
          >
            <Sparkles className="w-4 h-4" />
            载入环境飞书应用
          </button>
          {isTenantAdmin && (
            <button
              type="button"
              onClick={() => setShowSharedForm((v) => !v)}
              className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-sm text-slate-700 hover:bg-slate-50"
            >
              <Plus className="w-4 h-4" />
              登记企业统一机器人
            </button>
          )}
          <button
            type="button"
            onClick={() => void loadAll()}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-sm text-slate-700 hover:bg-slate-50"
          >
            <RefreshCw className="w-4 h-4" />
            刷新
          </button>
        </div>
      </div>

      {/* 飞书官方 WebSocket 长连接实时通道状态 */}
      <div className="rounded-xl border border-slate-200 bg-white p-4 space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex flex-wrap items-center gap-2.5 text-xs">
            <span
              className={`inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 font-medium ${badgeClass(
                longConn?.connected ? "emerald" : "amber",
              )}`}
            >
              {longConn?.connected ? (
                <Wifi className="w-3.5 h-3.5" />
              ) : (
                <WifiOff className="w-3.5 h-3.5" />
              )}
              {longConn?.connected ? "飞书官方长连接在线（无需公网 Webhook）" : "飞书官方长连接待连接"}
            </span>
            {longConn?.bot_name && (
              <span className="font-semibold text-slate-800">机器人：{longConn.bot_name}</span>
            )}
            {longConn?.endpoint_host && (
              <span className="font-mono text-slate-500">wss://{longConn.endpoint_host}</span>
            )}
            <span className="text-slate-500">
              实时收包：{longConn?.events_received ?? 0} 条
              {longConn?.last_connected_at
                ? ` · 建连于 ${formatDateTime(longConn.last_connected_at)}`
                : ""}
            </span>
          </div>
          {longConn?.last_error && (
            <span className="text-xs text-rose-600">最近异常：{longConn.last_error}</span>
          )}
        </div>

        {probeResult && (
          <div className="rounded-lg border border-slate-200 bg-slate-50 p-3 text-xs grid grid-cols-1 sm:grid-cols-4 gap-2.5">
            <div>
              <div className="text-slate-500">飞书应用鉴权</div>
              <div className={probeResult.auth_ok ? "font-semibold text-emerald-700" : "font-semibold text-rose-700"}>
                {probeResult.auth_ok ? `通过（${probeResult.bot_name ?? "已就绪"}）` : "失败"}
              </div>
            </div>
            <div>
              <div className="text-slate-500">飞书组织 Tenant Key</div>
              <div className="font-mono text-slate-800">{probeResult.feishu_tenant_key ?? "—"}</div>
            </div>
            <div>
              <div className="text-slate-500">官方长连接入口</div>
              <div className={probeResult.ws_endpoint_ok ? "font-semibold text-emerald-700" : "font-semibold text-rose-700"}>
                {probeResult.ws_endpoint_ok ? "可用" : "不可用"}
              </div>
            </div>
            <div>
              <div className="text-slate-500">当前个人绑定</div>
              <div className="font-semibold text-slate-800">
                {probeResult.active_binding_present ? "已绑定生效" : "待完成私聊口令绑定"}
              </div>
            </div>
          </div>
        )}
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

      {showSharedForm && isTenantAdmin && (
        <form
          onSubmit={handleRegisterShared}
          className="rounded-xl border border-blue-200 bg-white p-5 space-y-4"
        >
          <div className="flex items-center justify-between">
            <h3 className="text-sm font-semibold text-slate-900">
              登记租户级「企业统一机器人」（密钥仅写不读）
            </h3>
            <button
              type="button"
              onClick={() => setShowSharedForm(false)}
              className="text-xs text-slate-500 hover:text-slate-800"
            >
              关闭
            </button>
          </div>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <input
              required
              value={sharedAppName}
              onChange={(e) => setSharedAppName(e.target.value)}
              placeholder="应用显示名称"
              className="rounded-lg border border-slate-300 px-3 py-2 text-sm"
            />
            <input
              required
              value={sharedTenantKey}
              onChange={(e) => setSharedTenantKey(e.target.value)}
              placeholder="飞书组织 Tenant Key"
              className="rounded-lg border border-slate-300 px-3 py-2 text-sm"
            />
            <input
              required
              value={sharedAppId}
              onChange={(e) => setSharedAppId(e.target.value)}
              placeholder="飞书 App ID (cli_...)"
              className="rounded-lg border border-slate-300 px-3 py-2 text-sm"
            />
            <input
              required
              type="password"
              value={sharedAppSecret}
              onChange={(e) => setSharedAppSecret(e.target.value)}
              placeholder="飞书 App Secret（仅加密保存，不回显）"
              className="rounded-lg border border-slate-300 px-3 py-2 text-sm"
            />
            <input
              required
              type="password"
              value={sharedVerifyToken}
              onChange={(e) => setSharedVerifyToken(e.target.value)}
              placeholder="事件回调 Verification Token"
              className="rounded-lg border border-slate-300 px-3 py-2 text-sm sm:col-span-2"
            />
          </div>
          <div className="flex justify-end">
            <button
              type="submit"
              disabled={busy}
              className="rounded-lg bg-blue-600 px-4 py-1.5 text-sm font-medium text-white hover:bg-blue-700 disabled:opacity-50"
            >
              保存统一连接
            </button>
          </div>
        </form>
      )}

      {loading ? (
        <div className="rounded-xl border border-slate-200 bg-white p-8 text-center text-sm text-slate-500">
          正在加载个人飞书机器人配置...
        </div>
      ) : (
        <div className="grid grid-cols-1 lg:grid-cols-12 gap-6">
          <div className="lg:col-span-7 space-y-6">
            {/* 当前生效绑定状态 */}
            <section className="rounded-xl border border-slate-200 bg-white p-5 space-y-4">
              <div className="flex items-center justify-between">
                <h3 className="text-sm font-semibold text-slate-900 flex items-center gap-2">
                  <Bot className="w-4 h-4 text-blue-600" />
                  当前绑定状态
                </h3>
                <span
                  className={`inline-flex rounded-full border px-2.5 py-0.5 text-xs font-medium ${badgeClass(
                    binding ? "emerald" : "neutral",
                  )}`}
                >
                  {binding ? `已绑定 · 版本 v${binding.binding_version}` : "未绑定"}
                </span>
              </div>

              {binding ? (
                <div className="space-y-4">
                  <div className="grid grid-cols-2 gap-3 text-xs bg-slate-50 rounded-lg p-3 border border-slate-100">
                    <div>
                      <span className="text-slate-500">机器人应用：</span>
                      <span className="font-medium text-slate-900">{binding.app_name}</span>
                    </div>
                    <div>
                      <span className="text-slate-500">接入模式：</span>
                      <span className="font-medium text-slate-900">
                        {binding.mode === "tenant_shared" ? "企业统一机器人" : "个人自建应用"}
                      </span>
                    </div>
                    <div>
                      <span className="text-slate-500">已核验主体：</span>
                      <span className="font-mono text-slate-800">{binding.feishu_open_id_masked}</span>
                    </div>
                    <div>
                      <span className="text-slate-500">生效时间：</span>
                      <span className="text-slate-800">{formatDateTime(binding.activated_at)}</span>
                    </div>
                  </div>

                  <div className="space-y-2">
                    <div className="text-xs font-medium text-slate-700">私聊通知偏好</div>
                    <div className="grid grid-cols-1 sm:grid-cols-2 gap-2 text-xs">
                      {(
                        [
                          ["test_reports", "真机 / PC 实测报告总结自动推送"],
                          ["approvals", "高危 MCP 工具单人 / 四眼审批交互卡片"],
                          ["blocked", "任务阻塞需人工介入（即时）"],
                          ["failed", "执行失败通知"],
                          ["completed", "Web 回归任务完成通知"],
                          ["milestones", "长时阶段里程碑"],
                        ] as const
                      ).map(([key, label]) => (
                        <label
                          key={key}
                          className="flex items-center gap-2 rounded-lg border border-slate-200 px-3 py-2 cursor-pointer hover:bg-slate-50"
                        >
                          <input
                            type="checkbox"
                            disabled={busy}
                            checked={
                              key === "test_reports" || key === "approvals"
                                ? (binding.preferences[key] ?? true)
                                : Boolean(binding.preferences[key])
                            }
                            onChange={() => void handleTogglePreference(key)}
                          />
                          <span>{label}</span>
                        </label>
                      ))}
                    </div>
                  </div>

                  <div className="flex flex-wrap gap-2 pt-1">
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void handleSendTest()}
                      className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
                    >
                      <Send className="w-3.5 h-3.5" />
                      发送测试消息
                    </button>
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void handleUnbind()}
                      className="inline-flex items-center gap-1.5 rounded-lg border border-rose-200 bg-rose-50 px-3.5 py-1.5 text-xs font-medium text-rose-700 hover:bg-rose-100 disabled:opacity-50"
                    >
                      <Unlink className="w-3.5 h-3.5" />
                      解除绑定
                    </button>
                  </div>
                </div>
              ) : (
                <p className="text-xs text-slate-500">
                  您当前租户尚未绑定个人飞书机器人。完成下方身份再验证与私聊口令证明后即可启用个人任务进度查询与阻塞提醒卡片。
                </p>
              )}
            </section>

            {/* 绑定向导 */}
            <section className="rounded-xl border border-slate-200 bg-white p-5 space-y-5">
              <h3 className="text-sm font-semibold text-slate-900">
                {binding ? "换绑个人飞书机器人（验证失败保留旧绑定）" : "绑定个人飞书机器人向导"}
              </h3>

              {/* 步骤 1: Step-Up 再验证 */}
              <form
                onSubmit={handleStepUp}
                className="rounded-lg border border-slate-200 bg-slate-50 p-4 space-y-2.5"
              >
                <div className="flex items-center justify-between text-xs">
                  <span className="font-semibold text-slate-800 inline-flex items-center gap-1.5">
                    <KeyRound className="w-3.5 h-3.5 text-slate-500" />
                    步骤 1：近期身份再验证（10 分钟内有效）
                  </span>
                  {stepUpExpiresAt && (
                    <span className="text-emerald-700 font-medium">已验证</span>
                  )}
                </div>
                <div className="flex gap-2">
                  <input
                    id="stepup-password"
                    type="password"
                    required
                    value={stepUpPassword}
                    onChange={(e) => setStepUpPassword(e.target.value)}
                    placeholder="输入当前账号登录密码以验证本人操作"
                    className="flex-1 rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-xs"
                  />
                  <button
                    type="submit"
                    disabled={busy}
                    className="rounded-lg bg-slate-900 px-3.5 py-1.5 text-xs font-medium text-white hover:bg-slate-800 disabled:opacity-50"
                  >
                    验证身份
                  </button>
                </div>
              </form>

              {/* 步骤 2: 选择方式与提交只写凭据 */}
              <form onSubmit={handleCreateAttempt} className="space-y-3">
                <div className="text-xs font-semibold text-slate-800">
                  步骤 2：选择机器人接入方式并生成一次性私聊挑战
                </div>
                <div className="flex gap-2 text-xs">
                  <button
                    type="button"
                    onClick={() => setBindMode("dedicated")}
                    className={`rounded-lg border px-3 py-1.5 font-medium ${
                      bindMode === "dedicated"
                        ? "border-blue-600 bg-blue-50 text-blue-700"
                        : "border-slate-200 bg-white text-slate-600"
                    }`}
                  >
                    接入自己的飞书应用机器人
                  </button>
                  <button
                    type="button"
                    disabled={(overview?.shared_connections.length ?? 0) === 0}
                    onClick={() => setBindMode("tenant_shared")}
                    className={`rounded-lg border px-3 py-1.5 font-medium disabled:opacity-40 ${
                      bindMode === "tenant_shared"
                        ? "border-blue-600 bg-blue-50 text-blue-700"
                        : "border-slate-200 bg-white text-slate-600"
                    }`}
                  >
                    使用企业统一机器人（{overview?.shared_connections.length ?? 0}）
                  </button>
                </div>

                {bindMode === "tenant_shared" ? (
                  <select
                    value={selectedSharedConnId}
                    onChange={(e) => setSelectedSharedConnId(e.target.value)}
                    className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-xs"
                  >
                    {overview?.shared_connections.map((c) => (
                      <option key={c.id} value={c.id}>
                        {c.app_name} ({c.app_id})
                      </option>
                    ))}
                  </select>
                ) : (
                  <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5 text-xs">
                    <input
                      required
                      value={appName}
                      onChange={(e) => setAppName(e.target.value)}
                      placeholder="机器人显示名称"
                      className="rounded-lg border border-slate-300 px-3 py-2"
                    />
                    <input
                      required
                      value={feishuTenantKey}
                      onChange={(e) => setFeishuTenantKey(e.target.value)}
                      placeholder="飞书组织 Tenant Key"
                      className="rounded-lg border border-slate-300 px-3 py-2"
                    />
                    <input
                      required
                      value={appId}
                      onChange={(e) => setAppId(e.target.value)}
                      placeholder="飞书 App ID (cli_...)"
                      className="rounded-lg border border-slate-300 px-3 py-2"
                    />
                    <input
                      required
                      type="password"
                      value={appSecret}
                      onChange={(e) => setAppSecret(e.target.value)}
                      placeholder="App Secret（仅云端加密保存，不回显）"
                      className="rounded-lg border border-slate-300 px-3 py-2"
                    />
                    <input
                      required
                      type="password"
                      value={verificationToken}
                      onChange={(e) => setVerificationToken(e.target.value)}
                      placeholder="事件订阅 Verification Token"
                      className="rounded-lg border border-slate-300 px-3 py-2 sm:col-span-2"
                    />
                  </div>
                )}

                <button
                  type="submit"
                  disabled={busy}
                  className="rounded-lg bg-blue-600 px-4 py-2 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
                >
                  生成一次性绑定口令
                </button>
              </form>

              {/* 步骤 3: 私聊挑战与确认绑定 */}
              {(activeAttempt || (latestAttempt && latestAttempt.state !== "confirmed")) && (
                <div className="rounded-lg border border-amber-200 bg-amber-50/70 p-4 space-y-2.5 text-xs">
                  <div className="font-semibold text-amber-900">
                    步骤 3：在飞书机器人私聊发送挑战口令并确认绑定
                  </div>
                  {activeAttempt && (
                    <div className="space-y-1">
                      <div>
                        一次性口令（10 分钟内单次有效，后端仅存哈希）：{" "}
                        <code className="rounded bg-white px-2 py-0.5 font-mono text-slate-900 border border-amber-200">
                          {activeAttempt.challenge}
                        </code>
                      </div>
                      <div className="text-amber-800">
                        事件回调路径：<code className="font-mono">{activeAttempt.webhook_path}</code>
                      </div>
                    </div>
                  )}
                  {latestAttempt && (
                    <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
                      <span className="text-amber-900">
                        当前状态：
                        <strong>
                          {latestAttempt.state === "verified"
                            ? `已核验私聊主体 (${latestAttempt.feishu_open_id_masked ?? ""})`
                            : "等待私聊发送口令"}
                        </strong>
                      </span>
                      <div className="flex gap-2">
                        <button
                          type="button"
                          onClick={() => void loadAll()}
                          className="rounded-md border border-amber-300 bg-white px-2.5 py-1 text-amber-900 hover:bg-amber-50"
                        >
                          检查验证进度
                        </button>
                        <button
                          type="button"
                          disabled={busy || latestAttempt.state !== "verified"}
                          onClick={() => void handleConfirmAttempt(latestAttempt.id)}
                          className="inline-flex items-center gap-1 rounded-md bg-emerald-600 px-3 py-1 font-medium text-white hover:bg-emerald-700 disabled:opacity-40"
                        >
                          <CheckCircle2 className="w-3.5 h-3.5" />
                          确认绑定
                        </button>
                      </div>
                    </div>
                  )}
                </div>
              )}
            </section>
          </div>

          <div className="lg:col-span-5 space-y-6">
            {/* 本人可见任务投影 */}
            <section className="rounded-xl border border-slate-200 bg-white overflow-hidden">
              <div className="px-4 py-3 border-b border-slate-100 text-sm font-semibold text-slate-900">
                我的可见运行（与机器人 `我的任务` 同源）
              </div>
              {myRuns.length === 0 ? (
                <div className="p-4 text-xs text-slate-500">暂无有权查看的运行任务。</div>
              ) : (
                <div className="divide-y divide-slate-100">
                  {myRuns.slice(0, 6).map((r) => {
                    const st = formatRunStatus(r.status);
                    return (
                      <div key={r.test_run_id} className="px-4 py-3 text-xs space-y-1">
                        <div className="flex items-center justify-between gap-2">
                          <span className="font-medium text-slate-900 truncate">{r.name}</span>
                          <span
                            className={`inline-flex shrink-0 whitespace-nowrap rounded-full border px-2 py-0.5 font-medium ${badgeClass(st.tone)}`}
                          >
                            {st.label}
                          </span>
                        </div>
                        <div className="text-slate-500 font-mono">
                          {r.test_run_id} · {r.visibility_scope === "private" ? "仅本人" : "项目共享"}
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </section>

            {/* 最近投递出箱记录 */}
            <section className="rounded-xl border border-slate-200 bg-white overflow-hidden">
              <div className="px-4 py-3 border-b border-slate-100 text-sm font-semibold text-slate-900">
                最近通知出箱状态
              </div>
              {!overview || overview.recent_deliveries.length === 0 ? (
                <div className="p-4 text-xs text-slate-500">暂无投递记录。</div>
              ) : (
                <div className="divide-y divide-slate-100">
                  {overview.recent_deliveries.map((d) => (
                    <div
                      key={d.id}
                      className="px-4 py-2.5 flex items-center justify-between gap-2 text-xs"
                    >
                      <div>
                        <span className="font-medium text-slate-800">{d.notice_kind}</span>
                        {d.last_error_code && (
                          <span className="ml-2 text-rose-600 font-mono">{d.last_error_code}</span>
                        )}
                      </div>
                      <span
                        className={`inline-flex rounded-full border px-2 py-0.5 font-medium ${badgeClass(
                          d.state === "sent"
                            ? "emerald"
                            : d.state === "failed"
                              ? "rose"
                              : "amber",
                        )}`}
                      >
                        {d.state}
                      </span>
                    </div>
                  ))}
                </div>
              )}
            </section>

            <div className="rounded-xl border border-slate-200 bg-slate-50 p-4 text-xs text-slate-600 space-y-1.5">
              <div className="font-semibold text-slate-800 inline-flex items-center gap-1.5">
                <ShieldAlert className="w-3.5 h-3.5 text-amber-600" />
                安全边界说明
              </div>
              <p>1. 简单群 Webhook 仅能单向发消息，不用于个人机器人绑定。</p>
              <p>2. 解绑、换绑或项目成员权限收回后，旧卡片将立即被拒绝执行。</p>
              <p>3. 生产变更、敏感输入与凭据操作仅可在工作台完成，无法通过聊天触发。</p>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
