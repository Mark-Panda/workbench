import { useState, type FormEvent } from "react";
import { ShieldCheck, MailCheck, KeyRound, LogIn, Cloud, ArrowLeftRight } from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import type { LoginResult } from "../../lib/types";
import type { CloudEndpointProfile } from "../../platform/PlatformAdapter";

interface AuthPageProps {
  api: WorkbenchApiClient;
  onAuthenticated: (result: LoginResult) => void;
  activeCloudProfile?: CloudEndpointProfile | null;
  onOpenCloudConfig?: () => void;
}

type AuthTab = "login" | "register" | "verify";

export function AuthPage({
  api,
  onAuthenticated,
  activeCloudProfile,
  onOpenCloudConfig,
}: AuthPageProps) {
  const [tab, setTab] = useState<AuthTab>("login");
  const [email, setEmail] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [password, setPassword] = useState("");
  const [challengeId, setChallengeId] = useState("");
  const [proof, setProof] = useState("");
  const [loading, setLoading] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  async function handleLogin(e: FormEvent) {
    e.preventDefault();
    setErrorMsg(null);
    setNotice(null);
    setLoading(true);
    try {
      const result = await api.login(email, password);
      onAuthenticated(result);
    } catch (err) {
      if (err instanceof ApiClientError) {
        if (err.code === "EMAIL_NOT_VERIFIED") {
          setErrorMsg("请先完成邮箱验证，再登录工作台。");
          setTab("verify");
        } else {
          setErrorMsg(err.message);
        }
      } else {
        setErrorMsg(
          activeCloudProfile
            ? `无法连接当前云端服务（${activeCloudProfile.api_base_url}），请检查服务状态或切换云端地址。`
            : "无法连接服务端，请确认后端服务已启动。",
        );
      }
    } finally {
      setLoading(false);
    }
  }

  async function handleRegister(e: FormEvent) {
    e.preventDefault();
    setErrorMsg(null);
    setNotice(null);
    setLoading(true);
    try {
      await api.register(email, displayName, password);
      setNotice("注册请求已受理，请查收邮箱验证凭证并在下方完成验证。验证后需接受企业邀请才可访问项目。");
      setTab("verify");
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "注册失败");
    } finally {
      setLoading(false);
    }
  }

  async function handleVerify(e: FormEvent) {
    e.preventDefault();
    setErrorMsg(null);
    setNotice(null);
    setLoading(true);
    try {
      await api.verifyEmail(challengeId, proof);
      setNotice("邮箱验证已完成，请使用邮箱与密码登录。");
      setTab("login");
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "验证失败");
    } finally {
      setLoading(false);
    }
  }

  return (
    <div className="min-h-screen bg-slate-50 flex flex-col justify-center items-center px-4 py-12 text-slate-900">
      <div className="w-full max-w-md bg-white border border-slate-200 rounded-xl shadow-sm p-8">
        <div className="flex items-center gap-2.5 mb-2">
          <div className="w-8 h-8 rounded-lg bg-blue-600 text-white flex items-center justify-center">
            <ShieldCheck className="w-4 h-4" />
          </div>
          <div>
            <h1 className="text-lg font-semibold tracking-tight text-slate-900">AI Workbench</h1>
            <p className="text-xs text-slate-500">首期研发质量与自动化验证工作台</p>
          </div>
        </div>

        {activeCloudProfile && onOpenCloudConfig && (
          <div className="mt-4 flex items-center justify-between gap-2 rounded-lg border border-slate-200 bg-slate-50 px-3 py-2">
            <div className="min-w-0 flex items-center gap-2">
              <Cloud className="w-4 h-4 text-blue-600 shrink-0" />
              <div className="min-w-0">
                <div className="text-xs font-medium text-slate-800 truncate">
                  {activeCloudProfile.name}
                </div>
                <div className="text-[11px] font-mono text-slate-500 truncate">
                  {activeCloudProfile.api_base_url}
                </div>
              </div>
            </div>
            <button
              type="button"
              onClick={onOpenCloudConfig}
              className="inline-flex items-center gap-1 rounded-md border border-slate-200 bg-white px-2.5 py-1 text-xs font-medium text-blue-600 hover:bg-blue-50 shrink-0 transition"
            >
              <ArrowLeftRight className="w-3 h-3" />
              切换云端
            </button>
          </div>
        )}

        <div className="flex gap-1 bg-slate-100 p-1 rounded-lg my-5 text-sm" role="tablist">
          <button
            type="button"
            role="tab"
            aria-selected={tab === "login"}
            onClick={() => {
              setTab("login");
              setErrorMsg(null);
            }}
            className={`flex-1 py-1.5 rounded-md font-medium transition ${
              tab === "login"
                ? "bg-white text-slate-900 shadow-xs"
                : "text-slate-600 hover:text-slate-900"
            }`}
          >
            登录
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "register"}
            onClick={() => {
              setTab("register");
              setErrorMsg(null);
            }}
            className={`flex-1 py-1.5 rounded-md font-medium transition ${
              tab === "register"
                ? "bg-white text-slate-900 shadow-xs"
                : "text-slate-600 hover:text-slate-900"
            }`}
          >
            注册账号
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "verify"}
            onClick={() => {
              setTab("verify");
              setErrorMsg(null);
            }}
            className={`flex-1 py-1.5 rounded-md font-medium transition ${
              tab === "verify"
                ? "bg-white text-slate-900 shadow-xs"
                : "text-slate-600 hover:text-slate-900"
            }`}
          >
            邮箱验证
          </button>
        </div>

        {notice && (
          <div className="mb-4 rounded-lg border border-emerald-200 bg-emerald-50 px-3.5 py-2.5 text-sm text-emerald-800">
            {notice}
          </div>
        )}
        {errorMsg && (
          <div
            role="alert"
            className="mb-4 rounded-lg border border-rose-200 bg-rose-50 px-3.5 py-2.5 text-sm text-rose-700"
          >
            {errorMsg}
          </div>
        )}

        {tab === "login" && (
          <form onSubmit={handleLogin} className="space-y-4">
            <div>
              <label htmlFor="login-email" className="block text-sm font-medium text-slate-700 mb-1">
                工作邮箱
              </label>
              <input
                id="login-email"
                type="email"
                required
                value={email}
                onChange={(e) => setEmail(e.target.value)}
                placeholder="name@company.com"
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm focus:outline-none focus:ring-2 focus:ring-blue-500/30 focus:border-blue-600"
              />
            </div>
            <div>
              <label htmlFor="login-password" className="block text-sm font-medium text-slate-700 mb-1">
                密码
              </label>
              <input
                id="login-password"
                type="password"
                required
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                placeholder="输入登录密码"
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm focus:outline-none focus:ring-2 focus:ring-blue-500/30 focus:border-blue-600"
              />
            </div>
            <button
              type="submit"
              disabled={loading}
              className="w-full flex items-center justify-center gap-2 rounded-lg bg-blue-600 hover:bg-blue-700 disabled:opacity-50 text-white text-sm font-medium py-2.5 transition"
            >
              <LogIn className="w-4 h-4" />
              {loading ? "正在登录..." : "登录工作台"}
            </button>
            <p className="text-xs text-slate-500 pt-1">
              登录仅证明本人身份，项目数据权限由服务端按租户与项目成员关系实时校验。
            </p>
          </form>
        )}

        {tab === "register" && (
          <form onSubmit={handleRegister} className="space-y-4">
            <div>
              <label htmlFor="reg-email" className="block text-sm font-medium text-slate-700 mb-1">
                工作邮箱
              </label>
              <input
                id="reg-email"
                type="email"
                required
                value={email}
                onChange={(e) => setEmail(e.target.value)}
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm focus:outline-none focus:ring-2 focus:ring-blue-500/30 focus:border-blue-600"
              />
            </div>
            <div>
              <label htmlFor="reg-name" className="block text-sm font-medium text-slate-700 mb-1">
                显示名称
              </label>
              <input
                id="reg-name"
                type="text"
                required
                value={displayName}
                onChange={(e) => setDisplayName(e.target.value)}
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm focus:outline-none focus:ring-2 focus:ring-blue-500/30 focus:border-blue-600"
              />
            </div>
            <div>
              <label htmlFor="reg-password" className="block text-sm font-medium text-slate-700 mb-1">
                登录密码（至少 8 位）
              </label>
              <input
                id="reg-password"
                type="password"
                required
                minLength={8}
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm focus:outline-none focus:ring-2 focus:ring-blue-500/30 focus:border-blue-600"
              />
            </div>
            <button
              type="submit"
              disabled={loading}
              className="w-full flex items-center justify-center gap-2 rounded-lg bg-blue-600 hover:bg-blue-700 disabled:opacity-50 text-white text-sm font-medium py-2.5 transition"
            >
              <MailCheck className="w-4 h-4" />
              {loading ? "提交中..." : "注册并发送邮箱验证"}
            </button>
          </form>
        )}

        {tab === "verify" && (
          <form onSubmit={handleVerify} className="space-y-4">
            <div>
              <label htmlFor="ver-cid" className="block text-sm font-medium text-slate-700 mb-1">
                验证编号
              </label>
              <input
                id="ver-cid"
                type="text"
                required
                value={challengeId}
                onChange={(e) => setChallengeId(e.target.value)}
                placeholder="chl_..."
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm focus:outline-none focus:ring-2 focus:ring-blue-500/30 focus:border-blue-600"
              />
            </div>
            <div>
              <label htmlFor="ver-proof" className="block text-sm font-medium text-slate-700 mb-1">
                一次性验证码
              </label>
              <input
                id="ver-proof"
                type="text"
                required
                value={proof}
                onChange={(e) => setProof(e.target.value)}
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm focus:outline-none focus:ring-2 focus:ring-blue-500/30 focus:border-blue-600"
              />
            </div>
            <button
              type="submit"
              disabled={loading}
              className="w-full flex items-center justify-center gap-2 rounded-lg bg-blue-600 hover:bg-blue-700 disabled:opacity-50 text-white text-sm font-medium py-2.5 transition"
            >
              <KeyRound className="w-4 h-4" />
              {loading ? "验证中..." : "完成邮箱验证"}
            </button>
          </form>
        )}
      </div>
    </div>
  );
}
