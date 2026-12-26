import { useEffect, useMemo, useState, type FormEvent } from "react";
import {
  CheckCircle2,
  Cloud,
  Edit3,
  Plus,
  RefreshCw,
  ShieldCheck,
  Trash2,
  Wifi,
  WifiOff,
  X,
} from "lucide-react";
import type {
  CloudConnectionBridge,
  CloudEndpointProbeResult,
  CloudEndpointProfile,
  CloudEndpointsState,
} from "../../platform/PlatformAdapter";

interface CloudEndpointModalProps {
  open: boolean;
  bridge: CloudConnectionBridge;
  state: CloudEndpointsState | null;
  onClose: () => void;
  onStateChanged: (next: CloudEndpointsState, switchedActive: boolean) => void;
}

function previewDerivedTunnelUrl(apiUrl: string): string {
  const trimmed = apiUrl.trim();
  if (!trimmed) {
    return "将根据 API 地址自动推导（如 ws://host:18081 或 wss://host）";
  }
  try {
    const candidate = trimmed.includes("://") ? trimmed : `http://${trimmed}`;
    const parsed = new URL(candidate);
    parsed.protocol = parsed.protocol === "https:" ? "wss:" : "ws:";
    if (parsed.port === "18080" || parsed.port === "18088") {
      parsed.port = "18081";
    }
    return parsed.toString().replace(/\/+$/, "");
  } catch {
    return "请输入合法的 http:// 或 https:// 云端 API 地址";
  }
}

export function CloudEndpointModal({
  open,
  bridge,
  state,
  onClose,
  onStateChanged,
}: CloudEndpointModalProps) {
  const [editingId, setEditingId] = useState<string | null>(null);
  const [name, setName] = useState("");
  const [apiUrl, setApiUrl] = useState("");
  const [tunnelUrl, setTunnelUrl] = useState("");
  const [showAdvancedTunnel, setShowAdvancedTunnel] = useState(false);

  const [busy, setBusy] = useState(false);
  const [probingId, setProbingId] = useState<string | null>(null);
  const [probeMap, setProbeMap] = useState<Record<string, CloudEndpointProbeResult>>({});
  const [formProbe, setFormProbe] = useState<CloudEndpointProbeResult | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const profiles = useMemo(() => state?.profiles ?? [], [state]);
  const activeProfileId = state?.active_profile_id ?? "local-docker";

  useEffect(() => {
    if (!open) {
      return;
    }
    function onKeyDown(e: KeyboardEvent) {
      if (e.key === "Escape") {
        onClose();
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, onClose]);

  if (!open) {
    return null;
  }

  function resetForm() {
    setEditingId(null);
    setName("");
    setApiUrl("");
    setTunnelUrl("");
    setShowAdvancedTunnel(false);
    setFormProbe(null);
    setErrorMsg(null);
  }

  function startEdit(profile: CloudEndpointProfile) {
    setEditingId(profile.id);
    setName(profile.name);
    setApiUrl(profile.api_base_url);
    setTunnelUrl(profile.tunnel_ws_url);
    setShowAdvancedTunnel(true);
    setFormProbe(null);
    setErrorMsg(null);
    setNotice(null);
  }

  async function handleSelect(profile: CloudEndpointProfile) {
    if (profile.id === activeProfileId) {
      onClose();
      return;
    }
    setBusy(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      const next = await bridge.selectEndpoint(profile.id);
      onStateChanged(next, true);
      onClose();
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  async function handleDelete(profile: CloudEndpointProfile) {
    if (profile.is_builtin) {
      return;
    }
    setBusy(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      const wasActive = profile.id === activeProfileId;
      const next = await bridge.deleteEndpoint(profile.id);
      if (editingId === profile.id) {
        resetForm();
      }
      onStateChanged(next, wasActive);
      setNotice(`已删除云端配置「${profile.name}」并清理对应本地隔离凭据。`);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  async function handleProbeProfile(profile: CloudEndpointProfile) {
    setProbingId(profile.id);
    setErrorMsg(null);
    try {
      const result = await bridge.probeEndpoint(profile.api_base_url, profile.tunnel_ws_url);
      setProbeMap((prev) => ({ ...prev, [profile.id]: result }));
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setProbingId(null);
    }
  }

  async function handleProbeForm() {
    setProbingId("__form__");
    setErrorMsg(null);
    setFormProbe(null);
    try {
      const result = await bridge.probeEndpoint(
        apiUrl,
        showAdvancedTunnel && tunnelUrl.trim() ? tunnelUrl : undefined,
      );
      setFormProbe(result);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setProbingId(null);
    }
  }

  async function handleSave(activate: boolean, e?: FormEvent) {
    e?.preventDefault();
    setBusy(true);
    setErrorMsg(null);
    setNotice(null);
    try {
      const prevActive = profiles.find((p) => p.id === activeProfileId);
      const next = await bridge.upsertEndpoint({
        id: editingId ?? undefined,
        name,
        api_base_url: apiUrl,
        tunnel_ws_url: showAdvancedTunnel && tunnelUrl.trim() ? tunnelUrl.trim() : undefined,
        activate,
      });
      const nextActive = next.profiles.find((p) => p.id === next.active_profile_id);
      const switchedActive =
        activate ||
        prevActive?.id !== nextActive?.id ||
        prevActive?.api_base_url !== nextActive?.api_base_url ||
        prevActive?.tunnel_ws_url !== nextActive?.tunnel_ws_url;
      onStateChanged(next, switchedActive);
      resetForm();
      if (activate) {
        onClose();
      } else {
        setNotice("云端环境配置已保存。");
      }
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label="云端服务地址管理"
      className="fixed inset-0 z-50 bg-slate-900/45 backdrop-blur-[1px] flex items-center justify-center p-4"
      onClick={onClose}
    >
      <div
        className="w-full max-w-2xl max-h-[88vh] overflow-y-auto rounded-2xl border border-slate-200 bg-white shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center justify-between gap-3 border-b border-slate-100 px-6 py-4">
          <div className="flex items-center gap-2.5">
            <div className="w-9 h-9 rounded-xl bg-blue-50 text-blue-600 flex items-center justify-center">
              <Cloud className="w-5 h-5" />
            </div>
            <div>
              <h2 className="text-base font-semibold text-slate-900">云端连接地址管理</h2>
              <p className="text-xs text-slate-500">
                配置多套云端环境（本地 Docker / 测试环境 / 企业私有云），支持一键探测与切换
              </p>
            </div>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭窗口"
            className="rounded-lg p-1.5 text-slate-400 hover:bg-slate-100 hover:text-slate-700"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <div className="p-6 space-y-5">
          <div className="flex items-start gap-2 rounded-lg border border-blue-100 bg-blue-50/70 px-3.5 py-2.5 text-xs text-blue-900">
            <ShieldCheck className="w-4 h-4 text-blue-600 shrink-0 mt-0.5" />
            <span>
              各云端环境的登录会话与边缘节点令牌在系统钥匙串中按环境完全隔离；切换云端后会自动断开旧隧道、切换至目标云端并重新校验登录态。
            </span>
          </div>

          {notice && (
            <div className="rounded-lg border border-emerald-200 bg-emerald-50 px-3.5 py-2.5 text-xs text-emerald-800">
              {notice}
            </div>
          )}
          {errorMsg && (
            <div
              role="alert"
              className="rounded-lg border border-rose-200 bg-rose-50 px-3.5 py-2.5 text-xs text-rose-700"
            >
              {errorMsg}
            </div>
          )}

          {/* 已保存云端列表 */}
          <div className="space-y-2.5">
            <div className="flex items-center justify-between">
              <h3 className="text-xs font-semibold uppercase tracking-wider text-slate-500">
                已配置的云端环境（{profiles.length}）
              </h3>
              {editingId && (
                <button
                  type="button"
                  onClick={resetForm}
                  className="text-xs text-blue-600 hover:text-blue-700 font-medium"
                >
                  + 切回新增环境
                </button>
              )}
            </div>

            <div className="space-y-2">
              {profiles.map((profile) => {
                const isActive = profile.id === activeProfileId;
                const probe = probeMap[profile.id];
                return (
                  <div
                    key={profile.id}
                    className={`rounded-xl border p-3.5 transition ${
                      isActive
                        ? "border-blue-300 bg-blue-50/40 shadow-xs"
                        : "border-slate-200 bg-white hover:border-slate-300"
                    }`}
                  >
                    <div className="flex flex-wrap items-start justify-between gap-3">
                      <div className="min-w-0 flex-1 space-y-1">
                        <div className="flex items-center gap-2 flex-wrap">
                          <span className="text-sm font-semibold text-slate-900">
                            {profile.name}
                          </span>
                          {isActive && (
                            <span className="inline-flex items-center gap-1 rounded-full bg-blue-600 px-2 py-0.5 text-[11px] font-medium text-white">
                              <CheckCircle2 className="w-3 h-3" />
                              当前连接
                            </span>
                          )}
                          {profile.is_builtin && (
                            <span className="rounded-full bg-slate-100 px-2 py-0.5 text-[11px] text-slate-600">
                              默认内置
                            </span>
                          )}
                        </div>
                        <div className="text-xs text-slate-600 font-mono break-all">
                          API: {profile.api_base_url}
                        </div>
                        <div className="text-[11px] text-slate-500 font-mono break-all">
                          Tunnel: {profile.tunnel_ws_url}
                        </div>
                      </div>

                      <div className="flex items-center gap-1.5 shrink-0">
                        <button
                          type="button"
                          disabled={probingId !== null || busy}
                          onClick={() => void handleProbeProfile(profile)}
                          className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-50"
                        >
                          <RefreshCw
                            className={`w-3.5 h-3.5 ${probingId === profile.id ? "animate-spin" : ""}`}
                          />
                          探测
                        </button>
                        <button
                          type="button"
                          disabled={busy}
                          onClick={() => startEdit(profile)}
                          className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-50"
                        >
                          <Edit3 className="w-3.5 h-3.5" />
                          编辑
                        </button>
                        {!isActive && (
                          <button
                            type="button"
                            disabled={busy}
                            onClick={() => void handleSelect(profile)}
                            className="inline-flex items-center gap-1 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
                          >
                            切换连接
                          </button>
                        )}
                        {!profile.is_builtin && (
                          <button
                            type="button"
                            disabled={busy}
                            onClick={() => void handleDelete(profile)}
                            aria-label={`删除 ${profile.name}`}
                            className="rounded-lg border border-rose-200 bg-white p-1.5 text-rose-600 hover:bg-rose-50 disabled:opacity-50"
                          >
                            <Trash2 className="w-3.5 h-3.5" />
                          </button>
                        )}
                      </div>
                    </div>

                    {probe && (
                      <div
                        className={`mt-2.5 flex items-center gap-1.5 rounded-lg px-2.5 py-1.5 text-xs ${
                          probe.reachable
                            ? "bg-emerald-50 text-emerald-800 border border-emerald-200"
                            : "bg-amber-50 text-amber-800 border border-amber-200"
                        }`}
                      >
                        {probe.reachable ? (
                          <Wifi className="w-3.5 h-3.5 text-emerald-600 shrink-0" />
                        ) : (
                          <WifiOff className="w-3.5 h-3.5 text-amber-600 shrink-0" />
                        )}
                        <span>{probe.message}</span>
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          </div>

          {/* 新增 / 编辑云端表单 */}
          <form
            onSubmit={(e) => void handleSave(true, e)}
            className="rounded-xl border border-slate-200 bg-slate-50/70 p-4 space-y-3.5"
          >
            <div className="flex items-center justify-between">
              <h3 className="text-sm font-semibold text-slate-900 flex items-center gap-1.5">
                {editingId ? <Edit3 className="w-4 h-4 text-blue-600" /> : <Plus className="w-4 h-4 text-blue-600" />}
                {editingId ? "编辑云端环境" : "新增云端环境"}
              </h3>
              {editingId && (
                <button
                  type="button"
                  onClick={resetForm}
                  className="text-xs text-slate-500 hover:text-slate-700"
                >
                  取消编辑
                </button>
              )}
            </div>

            <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
              <div>
                <label htmlFor="cloud-name" className="block text-xs font-medium text-slate-700 mb-1">
                  环境名称
                </label>
                <input
                  id="cloud-name"
                  type="text"
                  required
                  maxLength={48}
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  placeholder="例如：测试环境 / 公司私有云"
                  className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm focus:outline-none focus:ring-2 focus:ring-blue-500/30 focus:border-blue-600"
                />
              </div>
              <div>
                <label htmlFor="cloud-api-url" className="block text-xs font-medium text-slate-700 mb-1">
                  云端 API 地址
                </label>
                <input
                  id="cloud-api-url"
                  type="text"
                  required
                  value={apiUrl}
                  onChange={(e) => {
                    setApiUrl(e.target.value);
                    setFormProbe(null);
                  }}
                  placeholder="http://192.168.1.50:18080 或 https://workbench.company.com"
                  className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm font-mono focus:outline-none focus:ring-2 focus:ring-blue-500/30 focus:border-blue-600"
                />
              </div>
            </div>

            <div className="space-y-2">
              <div className="flex items-center justify-between text-xs">
                <span className="text-slate-500">
                  自动推导隧道地址：<span className="font-mono text-slate-700">{previewDerivedTunnelUrl(apiUrl)}</span>
                </span>
                <button
                  type="button"
                  onClick={() => setShowAdvancedTunnel((v) => !v)}
                  className="text-blue-600 hover:text-blue-700 font-medium shrink-0 ml-2"
                >
                  {showAdvancedTunnel ? "收起自定义隧道地址" : "自定义隧道地址"}
                </button>
              </div>
              {showAdvancedTunnel && (
                <div>
                  <label
                    htmlFor="cloud-tunnel-url"
                    className="block text-xs font-medium text-slate-700 mb-1"
                  >
                    边缘隧道网关地址（可选，留空按 API 地址自动推导）
                  </label>
                  <input
                    id="cloud-tunnel-url"
                    type="text"
                    value={tunnelUrl}
                    onChange={(e) => {
                      setTunnelUrl(e.target.value);
                      setFormProbe(null);
                    }}
                    placeholder="ws://192.168.1.50:18081 或 wss://tunnel.company.com"
                    className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm font-mono focus:outline-none focus:ring-2 focus:ring-blue-500/30 focus:border-blue-600"
                  />
                </div>
              )}
            </div>

            {formProbe && (
              <div
                className={`flex items-start gap-2 rounded-lg px-3 py-2 text-xs ${
                  formProbe.reachable
                    ? "bg-emerald-50 text-emerald-800 border border-emerald-200"
                    : "bg-amber-50 text-amber-800 border border-amber-200"
                }`}
              >
                {formProbe.reachable ? (
                  <Wifi className="w-4 h-4 text-emerald-600 shrink-0 mt-0.5" />
                ) : (
                  <WifiOff className="w-4 h-4 text-amber-600 shrink-0 mt-0.5" />
                )}
                <div className="space-y-0.5">
                  <div className="font-medium">{formProbe.message}</div>
                  <div className="text-[11px] opacity-80 font-mono">
                    规范地址：{formProbe.normalized_api_url} · 隧道：{formProbe.normalized_tunnel_url}
                  </div>
                </div>
              </div>
            )}

            <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
              <button
                type="button"
                disabled={!apiUrl.trim() || probingId !== null || busy}
                onClick={() => void handleProbeForm()}
                className="inline-flex items-center gap-1.5 rounded-lg border border-slate-300 bg-white px-3 py-2 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-50"
              >
                <RefreshCw className={`w-3.5 h-3.5 ${probingId === "__form__" ? "animate-spin" : ""}`} />
                测试连通性
              </button>

              <div className="flex items-center gap-2">
                <button
                  type="button"
                  disabled={!name.trim() || !apiUrl.trim() || busy}
                  onClick={() => void handleSave(false)}
                  className="rounded-lg border border-slate-300 bg-white px-3.5 py-2 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-50"
                >
                  仅保存
                </button>
                <button
                  type="submit"
                  disabled={!name.trim() || !apiUrl.trim() || busy}
                  className="rounded-lg bg-blue-600 px-4 py-2 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
                >
                  {busy ? "应用中..." : editingId ? "保存并切换连接" : "添加并立即切换"}
                </button>
              </div>
            </div>
          </form>
        </div>
      </div>
    </div>
  );
}
