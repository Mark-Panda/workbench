import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  Smartphone,
  Laptop,
  Globe,
  RefreshCw,
  Stethoscope,
  Moon,
  FolderLock,
  ShieldAlert,
  MonitorPlay,
  Send,
  X,
  Terminal,
  CheckCircle2,
  AlertTriangle,
  Crosshair,
  Wrench,
  PackageCheck,
  Loader2,
  PlugZap,
  XCircle,
} from "lucide-react";
import { useToast } from "../../components/ToastContext";
import {
  badgeClass,
  codingCliNames,
  formatError,
  platformLabels,
} from "../../lib/labels";
import type {
  AuthorizedCodeWorkspace,
  CodingCliCandidate,
  DependencyHealthItem,
  HostProvisionReport,
  LocalDeviceObservation,
  LocalDeviceSummary,
  LocalRuntimeStatus,
  StoragePathsInfo,
} from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";

function PlatformIcon({ platform }: { platform: string }) {
  if (platform === "android" || platform === "harmony" || platform === "ios") {
    return <Smartphone className="w-4 h-4 text-emerald-600" />;
  }
  if (platform.startsWith("desktop_")) {
    return <Laptop className="w-4 h-4 text-blue-600" />;
  }
  return <Globe className="w-4 h-4 text-slate-600" />;
}

export function DevicesFeature() {
  const adapter = usePlatformAdapter();
  const { pushToast } = useToast();
  const [status, setStatus] = useState<LocalRuntimeStatus | null>(null);
  const [storageInfo, setStorageInfo] = useState<StoragePathsInfo | null>(null);
  const [devices, setDevices] = useState<LocalDeviceSummary[]>([]);
  const [doctor, setDoctor] = useState<DependencyHealthItem[]>([]);
  const [provisionReport, setProvisionReport] = useState<HostProvisionReport | null>(null);
  const [provisioning, setProvisioning] = useState(false);
  const [installingPkgId, setInstallingPkgId] = useState<string | null>(null);
  const [workspaces, setWorkspaces] = useState<AuthorizedCodeWorkspace[]>([]);
  const [codingClis, setCodingClis] = useState<CodingCliCandidate[]>([]);
  const [isolationMode, setIsolationMode] = useState<"git_worktree" | "snapshot" | "read_only">(
    "git_worktree",
  );

  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);

  // 本地设备实时画面与控制抽屉
  const [activeDevice, setActiveDevice] = useState<LocalDeviceSummary | null>(null);
  const [obs, setObs] = useState<LocalDeviceObservation | null>(null);
  const [capturing, setCapturing] = useState(false);
  const [inputText, setInputText] = useState("");
  const [navUrl, setNavUrl] = useState("https://example.com");
  const [deviceApps, setDeviceApps] = useState<string[]>([]);
  const [selectedBundle, setSelectedBundle] = useState("");
  const [controlMsg, setControlMsg] = useState<string | null>(null);
  const [lastTapPct, setLastTapPct] = useState<{ x: number; y: number } | null>(null);

  useEffect(() => {
    if (!activeDevice) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setActiveDevice(null);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [activeDevice]);

  const loadAll = useCallback(async (opts?: { preserveProvisionReport?: boolean }) => {
    const preserveProvision = opts?.preserveProvisionReport ?? false;
    if (!preserveProvision) {
      setLoading(true);
    }
    try {
      const [st, devs, ws, clis, paths, readiness] = await Promise.all([
        adapter.devices.getRuntimeStatus(),
        adapter.devices.listLocalDevices(),
        adapter.devices.listAuthorizedWorkspaces(),
        adapter.devices.discoverCodingClis().catch(() => [] as CodingCliCandidate[]),
        adapter.storage.getPaths().catch(() => null),
        preserveProvision
          ? Promise.resolve(null)
          : adapter.devices.inspectHostReadiness().catch(() => null),
      ]);
      setStatus(st);
      setDevices(devs);
      setWorkspaces(ws);
      setCodingClis(clis);
      setStorageInfo(paths);
      if (!preserveProvision && readiness) {
        setProvisionReport(readiness);
      }
    } catch (err) {
      setFeedback({ kind: "err", text: formatError(err, "扫描本机设备失败") });
    } finally {
      if (!preserveProvision) {
        setLoading(false);
      }
    }
  }, [adapter]);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  async function handleRunDoctor() {
    setBusy(true);
    setFeedback(null);
    try {
      const items = await adapter.devices.runEnvironmentDoctor();
      setDoctor(items);
      const okCnt = items.filter((i) => i.status === "ok").length;
      const msg = `本机工具链检测完成：${okCnt}/${items.length} 项就绪。`;
      setFeedback({ kind: "ok", text: msg });
      pushToast("success", msg);
    } catch (err) {
      const msg = formatError(err, "环境诊断失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusy(false);
    }
  }

  async function handleAutoProvisionAndDebug(
    installMissing: boolean,
    requestedTargets: string[] = [],
    pkgId?: string,
  ) {
    setProvisioning(true);
    if (pkgId) setInstallingPkgId(pkgId);
    setFeedback(null);
    try {
      const report = await adapter.devices.autoProvisionAndDebug({
        installMissing,
        requestedPlatforms: requestedTargets,
      });
      setProvisionReport(report);
      setFeedback({
        kind: report.all_connected_ready ? "ok" : "err",
        text: report.summary,
      });
      pushToast(report.all_connected_ready ? "success" : "info", report.summary);
      // 仅刷新设备/工作区列表，严禁覆盖刚返回的 installed_actions 与 device_reports 诊断详情
      await loadAll({ preserveProvisionReport: true });
    } catch (err) {
      const msg = formatError(err, "自动安装依赖或设备调试失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setProvisioning(false);
      setInstallingPkgId(null);
    }
  }

  async function handleToggleSleep() {
    if (!status) return;
    setBusy(true);
    try {
      const active = await adapter.devices.setPreventHostSleep(!status.prevent_sleep);
      setStatus({ ...status, prevent_sleep: active });
      setFeedback({
        kind: "ok",
        text: active ? "已开启宿主机防休眠锁。" : "已释放宿主机防休眠锁。",
      });
    } catch (err) {
      setFeedback({ kind: "err", text: formatError(err, "切换防休眠失败") });
    } finally {
      setBusy(false);
    }
  }

  async function handleToggleSchedule(dev: LocalDeviceSummary) {
    setBusy(true);
    setFeedback(null);
    try {
      await adapter.devices.updateDevicePolicy({
        edgeRef: dev.edge_ref,
        allowSchedule: !dev.allow_schedule,
        visibilityScope: "owner_only",
        privacyPolicy: dev.privacy_policy,
      });
      setFeedback({
        kind: "ok",
        text: `已更新「${dev.display_name}」自动化执行许可状态。`,
      });
      await loadAll();
    } catch (err) {
      setFeedback({ kind: "err", text: formatError(err, "更新设备策略失败") });
    } finally {
      setBusy(false);
    }
  }

  async function handleOwnerRevoke(dev: LocalDeviceSummary) {
    setBusy(true);
    setFeedback(null);
    try {
      const res = await adapter.devices.ownerForceRevoke(dev.edge_ref, "机主紧急收回控制权并洗消");
      setFeedback({
        kind: "ok",
        text: `已收回「${dev.display_name}」控制权并完成洗消（hygiene=${res.hygiene_applied ? "完成" : "待处理"}）。`,
      });
      await loadAll();
    } catch (err) {
      setFeedback({ kind: "err", text: formatError(err, "收回控制权失败") });
    } finally {
      setBusy(false);
    }
  }

  async function handlePickWorkspace() {
    setBusy(true);
    setFeedback(null);
    try {
      const added = await adapter.devices.pickAndAuthorizeCodeDirectory(isolationMode);
      if (added) {
        const msg = `已授权本地代码目录：${added.workspace_path}`;
        setFeedback({ kind: "ok", text: msg });
        pushToast("success", msg);
        await loadAll();
      }
    } catch (err) {
      const msg = formatError(err, "授权本地代码目录失败");
      setFeedback({ kind: "err", text: msg });
      pushToast("error", msg);
    } finally {
      setBusy(false);
    }
  }

  async function captureFor(dev: LocalDeviceSummary) {
    setCapturing(true);
    setControlMsg(null);
    try {
      const result = await adapter.devices.captureDevice({
        edgeRef: dev.edge_ref,
        platform: dev.platform,
        includeUiTree: true,
        maxWidth: 960,
      });
      setObs(result);
    } catch (err) {
      setControlMsg(formatError(err, "采集设备画面失败"));
    } finally {
      setCapturing(false);
    }
  }

  function openDeviceConsole(dev: LocalDeviceSummary) {
    setActiveDevice(dev);
    setObs(null);
    setControlMsg(null);
    setDeviceApps([]);
    setSelectedBundle("");
    void captureFor(dev);
    if (dev.platform === "harmony" || dev.platform === "android") {
      void adapter.devices
        .listDeviceApps(dev.edge_ref, dev.platform)
        .then((apps) => {
          setDeviceApps(apps);
          if (apps.length > 0) setSelectedBundle(apps[0]);
        })
        .catch(() => {});
    }
  }

  async function handleLaunchApp(e: FormEvent) {
    e.preventDefault();
    if (!activeDevice || !selectedBundle.trim()) return;
    const res = await adapter.devices.controlDevice({
      edgeRef: activeDevice.edge_ref,
      platform: activeDevice.platform,
      command: { action: "launch_app", bundle_name: selectedBundle.trim() },
    });
    setControlMsg(res.summary);
    setTimeout(() => void captureFor(activeDevice), 1500);
  }

  async function handleQuickSwipe(dir: "up" | "down") {
    if (!activeDevice) return;
    const res = await adapter.devices.controlDevice({
      edgeRef: activeDevice.edge_ref,
      platform: activeDevice.platform,
      command: {
        action: "manual_pointer",
        kind: "swipe",
        from_x: 0.5,
        from_y: dir === "up" ? 0.72 : 0.28,
        to_x: 0.5,
        to_y: dir === "up" ? 0.28 : 0.72,
        duration_ms: 350,
      },
    });
    setControlMsg(res.summary);
    await captureFor(activeDevice);
  }

  async function handleViewportClick(e: React.MouseEvent<HTMLImageElement>) {
    if (!activeDevice) return;
    const rect = e.currentTarget.getBoundingClientRect();
    const x = Math.max(0, Math.min(1, (e.clientX - rect.left) / rect.width));
    const y = Math.max(0, Math.min(1, (e.clientY - rect.top) / rect.height));
    setLastTapPct({ x: x * 100, y: y * 100 });
    const res = await adapter.devices.controlDevice({
      edgeRef: activeDevice.edge_ref,
      platform: activeDevice.platform,
      command: { action: "manual_pointer", kind: "tap", from_x: x, from_y: y },
    });
    setControlMsg(`${res.summary} (${Math.round(x * 100)}%, ${Math.round(y * 100)}%)`);
    await captureFor(activeDevice);
  }

  async function handleSendText(e: FormEvent) {
    e.preventDefault();
    if (!activeDevice || !inputText.trim()) return;
    const res = await adapter.devices.controlDevice({
      edgeRef: activeDevice.edge_ref,
      platform: activeDevice.platform,
      command: { action: "manual_input_text", text: inputText, submit: true },
    });
    setInputText("");
    setControlMsg(res.summary);
    await captureFor(activeDevice);
  }

  async function handleNavigateUrl(e: FormEvent) {
    e.preventDefault();
    if (!activeDevice || !navUrl.trim()) return;
    const res = await adapter.devices.controlDevice({
      edgeRef: activeDevice.edge_ref,
      platform: activeDevice.platform,
      command: { action: "navigate_url", url: navUrl.trim(), reuse_single_tab: true },
    });
    setControlMsg(res.summary);
    await captureFor(activeDevice);
  }

  async function handleSendKey(key: string) {
    if (!activeDevice) return;
    const res = await adapter.devices.controlDevice({
      edgeRef: activeDevice.edge_ref,
      platform: activeDevice.platform,
      command: { action: "manual_key", key },
    });
    setControlMsg(res.summary);
    await captureFor(activeDevice);
  }

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-xl font-semibold text-slate-900">设备发现管理</h2>
          <p className="text-sm text-slate-500 mt-0.5">
            纯本地自动发现 Android (ADB)、HarmonyOS (HDC)、iOS、宿主机桌面与本地浏览器设备，支持实时截屏操控与环境诊断。
          </p>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            disabled={busy}
            onClick={() => void handleToggleSleep()}
            className={`inline-flex items-center gap-1.5 rounded-lg border px-3 py-2 text-sm ${
              status?.prevent_sleep
                ? "border-amber-300 bg-amber-50 text-amber-800"
                : "border-slate-200 bg-white text-slate-700 hover:bg-slate-50"
            }`}
          >
            <Moon className="w-4 h-4" />
            {status?.prevent_sleep ? "防休眠已开启" : "开启防休眠"}
          </button>
          <button
            type="button"
            disabled={busy}
            onClick={() => void handleRunDoctor()}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-2 text-sm text-slate-700 hover:bg-slate-50"
          >
            <Stethoscope className="w-4 h-4" />
            环境诊断
          </button>
          <button
            type="button"
            onClick={() => void loadAll()}
            className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-2 text-sm font-medium text-white hover:bg-blue-700"
          >
            <RefreshCw className="w-4 h-4" />
            重新扫描设备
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

      {/* 本机运行状态卡片 */}
      {status && (
        <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
          <div className="rounded-xl border border-slate-200 bg-white p-4">
            <div className="text-xs text-slate-500">客户端运行模式</div>
            <div className="mt-1 text-sm font-semibold text-slate-900">
              纯本地独立客户端（零云端依赖）
            </div>
            <div className="mt-0.5 text-xs text-slate-500">
              主机：{status.hostname} ({status.os_type})
            </div>
          </div>
          <div className="rounded-xl border border-slate-200 bg-white p-4">
            <div className="text-xs text-slate-500">已发现本机设备</div>
            <div className="mt-1 text-2xl font-bold text-blue-600">{devices.length}</div>
          </div>
          <div className="rounded-xl border border-slate-200 bg-white p-4">
            <div className="text-xs text-slate-500">本机已检测 Coding CLI</div>
            <div className="mt-1 flex flex-wrap gap-1.5">
              {codingClis.length === 0 ? (
                <span className="text-xs text-slate-400">未检测到已安装 CLI</span>
              ) : (
                codingClis.map((c) => (
                  <span
                    key={c.kind}
                    className={`inline-flex items-center gap-1 rounded-md border px-2 py-0.5 text-xs ${badgeClass("blue")}`}
                  >
                    <Terminal className="w-3 h-3" />
                    {codingCliNames[c.kind] ?? c.kind}
                  </span>
                ))
              )}
            </div>
          </div>
        </div>
      )}

      {/* 宿主机自动化依赖自动检测 · 按设备自动安装 · 自动调试通讯面板 */}
      <div className="rounded-xl border border-blue-200 bg-white p-5 space-y-4 shadow-2xs">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div>
            <div className="flex items-center gap-2 flex-wrap">
              <Wrench className="w-4 h-4 text-blue-600" />
              <h3 className="text-sm font-semibold text-slate-900">
                宿主机自动化依赖自检 · 按设备自动安装 · 自动调试设备通讯
              </h3>
              {provisionReport && (
                <span
                  className={`rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(
                    provisionReport.all_connected_ready ? "emerald" : "amber",
                  )}`}
                >
                  {provisionReport.all_connected_ready
                    ? "依赖与设备通讯全部就绪"
                    : "发现待安装依赖或待调试设备"}
                </span>
              )}
            </div>
            <p className="text-xs text-slate-500 mt-1">
              自动根据当前连接的设备类型（HarmonyOS / Android / iOS / Web / 桌面）检测宿主机所需包（hdc、adb、Chromium、ffmpeg、scrcpy 等），支持一键安装至{" "}
              <code className="font-mono">~/ai-workbench/tools/</code> 并自动重启离线守护进程、验证截屏/控件树/应用列表通讯正常。
            </p>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              disabled={provisioning}
              onClick={() => void handleAutoProvisionAndDebug(false)}
              className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-50"
            >
              {provisioning ? (
                <Loader2 className="w-3.5 h-3.5 animate-spin" />
              ) : (
                <PlugZap className="w-3.5 h-3.5 text-blue-600" />
              )}
              自动调试连接设备通讯
            </button>
            <button
              type="button"
              disabled={provisioning}
              onClick={() => void handleAutoProvisionAndDebug(true)}
              className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
            >
              {provisioning ? (
                <Loader2 className="w-3.5 h-3.5 animate-spin" />
              ) : (
                <PackageCheck className="w-3.5 h-3.5" />
              )}
              {provisioning ? "正在自动安装与调试..." : "一键安装缺失包并自动调试"}
            </button>
          </div>
        </div>

        {provisionReport && (
          <div className="space-y-4">
            <div className="text-xs text-slate-600 flex flex-wrap items-center gap-2">
              <span>当前连接/覆盖平台：</span>
              {provisionReport.connected_platforms.map((p) => (
                <span
                  key={p}
                  className={`rounded border px-2 py-0.5 text-[11px] ${badgeClass("blue")}`}
                >
                  {platformLabels[p] ?? p}
                </span>
              ))}
              <span className="text-slate-500 ml-auto">{provisionReport.summary}</span>
            </div>

            {provisionReport.installed_actions.length > 0 && (
              <div className="rounded-lg border border-emerald-200 bg-emerald-50/70 p-3 space-y-1 text-xs text-emerald-900">
                <div className="font-semibold">本次自动安装与修复记录</div>
                {provisionReport.installed_actions.map((act, idx) => (
                  <div key={idx} className="font-mono text-[11px]">
                    • {act}
                  </div>
                ))}
              </div>
            )}

            <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-2.5">
              {provisionReport.packages.map((pkg) => (
                <div
                  key={pkg.id}
                  className={`rounded-lg border p-3 text-xs space-y-1 ${
                    pkg.status === "ready"
                      ? "border-slate-200 bg-slate-50/40"
                      : pkg.required_for_connected
                        ? "border-rose-200 bg-rose-50/40"
                        : "border-amber-200 bg-amber-50/30"
                  }`}
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-semibold text-slate-900 truncate">{pkg.name}</span>
                    <span
                      className={`shrink-0 rounded-full border px-1.5 py-0.2 text-[10px] ${badgeClass(
                        pkg.status === "ready"
                          ? "emerald"
                          : pkg.status === "needs_authorization"
                            ? "amber"
                            : "rose",
                      )}`}
                    >
                      {pkg.status === "ready"
                        ? "已就绪"
                        : pkg.status === "needs_authorization"
                          ? "待授权"
                          : pkg.auto_installable
                            ? "缺失・可自动安装"
                            : "缺失"}
                    </span>
                  </div>
                  <div className="text-[11px] text-slate-500 flex items-center gap-2">
                    <span>适用：{platformLabels[pkg.target_platform] ?? pkg.target_platform}</span>
                    {pkg.required_for_connected && (
                      <span className="text-blue-600 font-medium">· 当前设备必需</span>
                    )}
                  </div>
                  {pkg.installed_path && (
                    <div className="font-mono text-[10px] text-slate-500 truncate">
                      {pkg.installed_path}
                    </div>
                  )}
                  <div className="text-[11px] text-slate-600">{pkg.detail}</div>
                  {pkg.status !== "ready" && pkg.auto_installable && (
                    <div className="pt-1">
                      <button
                        type="button"
                        disabled={provisioning}
                        onClick={() => void handleAutoProvisionAndDebug(true, [pkg.id], pkg.id)}
                        className="inline-flex items-center gap-1 rounded-md border border-blue-200 bg-blue-50 px-2 py-1 text-[11px] font-medium text-blue-700 hover:bg-blue-100 disabled:opacity-50"
                      >
                        {installingPkgId === pkg.id ? (
                          <Loader2 className="w-3 h-3 animate-spin" />
                        ) : (
                          <PackageCheck className="w-3 h-3" />
                        )}
                        {installingPkgId === pkg.id ? "正在安装..." : `立即安装 ${pkg.id}`}
                      </button>
                    </div>
                  )}
                </div>
              ))}
            </div>

            {provisionReport.device_reports.length > 0 && (
              <div className="space-y-2">
                <div className="text-xs font-semibold text-slate-800">
                  已连接设备实时通讯自动调试结果（{provisionReport.device_reports.length} 台）
                </div>
                <div className="grid grid-cols-1 lg:grid-cols-2 gap-3">
                  {provisionReport.device_reports.map((dr) => (
                    <div
                      key={dr.edge_ref}
                      className={`rounded-lg border p-3.5 text-xs space-y-2 ${
                        dr.comm_ok
                          ? "border-emerald-200 bg-emerald-50/30"
                          : "border-amber-200 bg-amber-50/40"
                      }`}
                    >
                      <div className="flex items-center justify-between gap-2">
                        <div className="font-semibold text-slate-900">
                          {dr.display_name}{" "}
                          <span className="font-mono text-[11px] font-normal text-slate-500">
                            ({dr.edge_ref})
                          </span>
                        </div>
                        <span
                          className={`rounded-full border px-2 py-0.5 text-[10px] font-medium ${badgeClass(
                            dr.comm_ok ? "emerald" : "rose",
                          )}`}
                        >
                          {dr.comm_ok ? "通讯正常" : "需要处理"}
                        </span>
                      </div>
                      <div className="text-[11px] text-slate-600">动作：{dr.action_taken}</div>
                      {dr.next_hint && (
                        <div className="rounded border border-amber-200 bg-white px-2.5 py-1.5 text-[11px] text-amber-800">
                          建议：{dr.next_hint}
                        </div>
                      )}
                      <div className="space-y-1">
                        {dr.checks.map((chk, idx) => (
                          <div key={idx} className="flex items-start gap-1.5 text-[11px]">
                            {chk.ok ? (
                              <CheckCircle2 className="w-3.5 h-3.5 text-emerald-600 shrink-0 mt-0.5" />
                            ) : (
                              <XCircle className="w-3.5 h-3.5 text-rose-600 shrink-0 mt-0.5" />
                            )}
                            <div>
                              <span className="font-medium text-slate-800">{chk.check_name}：</span>
                              <span className="text-slate-600">{chk.detail}</span>
                            </div>
                          </div>
                        ))}
                      </div>
                    </div>
                  ))}
                </div>
              </div>
            )}
          </div>
        )}
      </div>

      {/* 设备列表 */}
      <div className="rounded-xl border border-slate-200 bg-white overflow-hidden">
        <div className="px-5 py-3.5 border-b border-slate-100 flex items-center justify-between">
          <h3 className="text-sm font-semibold text-slate-900">本机发现的设备列表</h3>
          <span className="text-xs text-slate-500">共 {devices.length} 台</span>
        </div>
        {loading ? (
          <div className="p-8 text-center text-sm text-slate-400">正在扫描 USB 与本机设备...</div>
        ) : devices.length === 0 ? (
          <div className="p-8 text-center text-sm text-slate-400">
            未检测到本机设备，请连接 USB 手机并开启调试授权，或点击「重新扫描设备」。
          </div>
        ) : (
          <div className="divide-y divide-slate-100">
            {devices.map((dev) => (
              <div
                key={dev.edge_ref}
                className="p-4 flex flex-wrap items-center justify-between gap-4 hover:bg-slate-50/70"
              >
                <div className="flex items-start gap-3 min-w-0">
                  <div className="w-9 h-9 rounded-lg border border-slate-200 bg-slate-50 flex items-center justify-center shrink-0">
                    <PlatformIcon platform={dev.platform} />
                  </div>
                  <div className="min-w-0">
                    <div className="flex items-center gap-2 flex-wrap">
                      <span className="text-sm font-semibold text-slate-900">
                        {dev.display_name}
                      </span>
                      <span
                        className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] ${badgeClass(
                          dev.readiness === "ready"
                            ? "emerald"
                            : dev.readiness === "needs_authorization"
                              ? "amber"
                              : "rose",
                        )}`}
                      >
                        {dev.readiness === "ready" && (
                          <span className="w-1.5 h-1.5 rounded-full bg-emerald-500 animate-pulse" />
                        )}
                        {dev.readiness === "ready"
                          ? "就绪可用"
                          : dev.readiness === "needs_authorization"
                            ? "待授权"
                            : "不可用"}
                      </span>
                      <span className="text-xs text-slate-500">
                        {platformLabels[dev.platform] ?? dev.platform}
                      </span>
                    </div>
                    <div className="mt-1 text-xs text-slate-500 font-mono">
                      标识：{dev.edge_ref} · {dev.masked_identity}
                    </div>
                    {dev.readiness_reason && (
                      <div className="mt-0.5 text-xs text-slate-500">{dev.readiness_reason}</div>
                    )}
                  </div>
                </div>

                <div className="flex flex-wrap items-center gap-2">
                  <button
                    type="button"
                    onClick={() => openDeviceConsole(dev)}
                    className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700"
                  >
                    <MonitorPlay className="w-3.5 h-3.5" />
                    画面与操控
                  </button>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => void handleToggleSchedule(dev)}
                    className="rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
                  >
                    {dev.allow_schedule ? "允许自动化中" : "已禁止自动化"}
                  </button>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => void handleOwnerRevoke(dev)}
                    className="inline-flex items-center gap-1 rounded-lg border border-rose-200 bg-rose-50 px-2.5 py-1.5 text-xs text-rose-700 hover:bg-rose-100"
                  >
                    <ShieldAlert className="w-3.5 h-3.5" />
                    紧急洗消
                  </button>
                </div>
              </div>
            ))}
          </div>
        )}
      </div>

      {/* 环境诊断结果 */}
      {doctor.length > 0 && (
        <div className="rounded-xl border border-slate-200 bg-white p-5 space-y-3">
          <h3 className="text-sm font-semibold text-slate-900">本机工具链环境诊断</h3>
          <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-3">
            {doctor.map((item) => (
              <div
                key={item.id}
                className="rounded-lg border border-slate-200 p-3 text-xs space-y-1"
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="font-semibold text-slate-900">{item.name}</span>
                  {item.status === "ok" ? (
                    <CheckCircle2 className="w-4 h-4 text-emerald-600" />
                  ) : (
                    <AlertTriangle className="w-4 h-4 text-amber-500" />
                  )}
                </div>
                {item.version && (
                  <div className="font-mono text-[11px] text-slate-500 truncate">
                    {item.version}
                  </div>
                )}
                <div className="text-slate-600">{item.detail}</div>
              </div>
            ))}
          </div>
        </div>
      )}

      {/* 本机授权代码工作区 */}
      <div className="rounded-xl border border-slate-200 bg-white p-5 space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h3 className="text-sm font-semibold text-slate-900 flex items-center gap-1.5">
              <FolderLock className="w-4 h-4 text-blue-600" />
              本地授权代码工作区
            </h3>
            <p className="text-xs text-slate-500 mt-0.5">
              严格受控存储边界：仅允许选择并授权{" "}
              <code className="font-mono text-slate-700">
                {storageInfo?.workspace_dir ?? "~/ai-workbench/workspace"}
              </code>{" "}
              目录下的子目录（目录外路径及外部软链接会被自动拒绝）。
            </p>
          </div>
          <div className="flex items-center gap-2">
            <select
              value={isolationMode}
              onChange={(e) =>
                setIsolationMode(e.target.value as "git_worktree" | "snapshot" | "read_only")
              }
              className="rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs bg-white"
            >
              <option value="git_worktree">Git Worktree 隔离</option>
              <option value="snapshot">快照隔离</option>
              <option value="read_only">只读模式</option>
            </select>
            <button
              type="button"
              disabled={busy}
              onClick={() => void handlePickWorkspace()}
              className="rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50"
            >
              选择目录授权
            </button>
          </div>
        </div>
        {workspaces.length === 0 ? (
          <div className="text-xs text-slate-400">暂未授权本地代码目录</div>
        ) : (
          <div className="space-y-1.5">
            {workspaces.map((ws) => (
              <div
                key={ws.workspace_path}
                className="flex items-center justify-between rounded-lg border border-slate-100 bg-slate-50 px-3 py-2 text-xs"
              >
                <span className="font-mono text-slate-800 truncate">{ws.workspace_path}</span>
                <span className="text-slate-500 shrink-0 ml-2">
                  {ws.isolation_mode} {ws.git_branch ? `· ${ws.git_branch}` : ""}
                </span>
              </div>
            ))}
          </div>
        )}
      </div>

      {/* 本地实时画面与交互操控弹窗 */}
      {activeDevice && (
        <div
          role="dialog"
          aria-modal="true"
          className="fixed inset-0 z-50 bg-slate-900/50 flex items-center justify-center p-4"
          onClick={() => setActiveDevice(null)}
        >
          <div
            className="w-full max-w-4xl max-h-[90vh] rounded-2xl bg-white border border-slate-200 shadow-2xl flex flex-col overflow-hidden"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="px-5 py-3.5 border-b border-slate-200 flex items-center justify-between">
              <div>
                <h3 className="text-sm font-semibold text-slate-900">
                  设备实时操控：{activeDevice.display_name}
                </h3>
                <div className="text-xs text-slate-500 font-mono">{activeDevice.edge_ref}</div>
              </div>
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  disabled={capturing}
                  onClick={() => void captureFor(activeDevice)}
                  className="inline-flex items-center gap-1 rounded-lg border border-slate-200 px-3 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
                >
                  <RefreshCw className={`w-3.5 h-3.5 ${capturing ? "animate-spin" : ""}`} />
                  刷新画面
                </button>
                <button
                  type="button"
                  onClick={() => setActiveDevice(null)}
                  className="rounded-lg p-1.5 text-slate-500 hover:bg-slate-100"
                >
                  <X className="w-4 h-4" />
                </button>
              </div>
            </div>

            <div className="flex-1 min-h-0 grid grid-cols-1 md:grid-cols-3 overflow-y-auto">
              <div className="md:col-span-2 bg-slate-950 p-4 flex flex-col items-center justify-center min-h-[380px]">
                {obs?.ok && obs.image_b64 ? (
                  <div className="relative inline-block">
                    <img
                      src={`data:${obs.mime_type};base64,${obs.image_b64}`}
                      alt={activeDevice.display_name}
                      onClick={(e) => void handleViewportClick(e)}
                      title="点击画面任意位置可直接下发点击操作"
                      className="max-h-[60vh] max-w-full cursor-crosshair rounded-lg border border-slate-700 object-contain"
                    />
                    {lastTapPct && (
                      <span
                        style={{ left: `${lastTapPct.x}%`, top: `${lastTapPct.y}%` }}
                        className="pointer-events-none absolute -translate-x-1/2 -translate-y-1/2 text-blue-400 drop-shadow"
                      >
                        <Crosshair className="w-5 h-5" />
                      </span>
                    )}
                  </div>
                ) : (
                  <div className="text-xs text-slate-400">
                    {capturing
                      ? "正在采集设备实时画面..."
                      : obs?.error || "点击「刷新画面」采集实时屏幕"}
                  </div>
                )}
                <div className="mt-2 text-[11px] text-slate-400">
                  点击画面直接触发坐标点击（当前识别 {obs?.ui_tree.length ?? 0} 个控件节点）
                </div>
              </div>

              <div className="p-4 border-l border-slate-200 space-y-4 bg-white">
                {controlMsg && (
                  <div className="rounded-lg border border-blue-200 bg-blue-50 px-3 py-2 text-xs text-blue-800">
                    {controlMsg}
                  </div>
                )}

                {(activeDevice.platform === "harmony" || activeDevice.platform === "android") && (
                  <form onSubmit={(e) => void handleLaunchApp(e)} className="space-y-1.5">
                    <label className="text-xs font-medium text-slate-700">
                      启动已安装应用（{deviceApps.length} 个）
                    </label>
                    {deviceApps.length > 0 && (
                      <select
                        value={selectedBundle}
                        onChange={(e) => setSelectedBundle(e.target.value)}
                        className="w-full rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs font-mono"
                      >
                        {deviceApps.slice(0, 60).map((pkg) => (
                          <option key={pkg} value={pkg}>
                            {pkg}
                          </option>
                        ))}
                      </select>
                    )}
                    <div className="flex gap-1.5">
                      <input
                        value={selectedBundle}
                        onChange={(e) => setSelectedBundle(e.target.value)}
                        placeholder="输入包名，如 com.yangcong345.math"
                        className="flex-1 rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs font-mono"
                      />
                      <button
                        type="submit"
                        disabled={!selectedBundle.trim()}
                        className="rounded-lg bg-emerald-600 px-2.5 py-1.5 text-xs font-medium text-white hover:bg-emerald-700 disabled:opacity-40"
                      >
                        启动
                      </button>
                    </div>
                  </form>
                )}

                <form onSubmit={(e) => void handleSendText(e)} className="space-y-1.5">
                  <label className="text-xs font-medium text-slate-700">输入文本并提交</label>
                  <div className="flex gap-1.5">
                    <input
                      value={inputText}
                      onChange={(e) => setInputText(e.target.value)}
                      placeholder="输入要键入的文字..."
                      className="flex-1 rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs"
                    />
                    <button
                      type="submit"
                      className="rounded-lg bg-blue-600 px-2.5 py-1.5 text-xs text-white hover:bg-blue-700"
                    >
                      <Send className="w-3.5 h-3.5" />
                    </button>
                  </div>
                </form>

                <form onSubmit={(e) => void handleNavigateUrl(e)} className="space-y-1.5">
                  <label className="text-xs font-medium text-slate-700">浏览器单标签页跳转</label>
                  <div className="flex gap-1.5">
                    <input
                      value={navUrl}
                      onChange={(e) => setNavUrl(e.target.value)}
                      placeholder="https://..."
                      className="flex-1 rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs font-mono"
                    />
                    <button
                      type="submit"
                      className="rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
                    >
                      跳转
                    </button>
                  </div>
                </form>

                <div className="space-y-1.5">
                  <div className="text-xs font-medium text-slate-700">快捷物理/滑动操作</div>
                  <div className="flex flex-wrap gap-1.5">
                    {[
                      ["home", "主页"],
                      ["back", "返回"],
                      ["enter", "回车"],
                      ["escape", "ESC"],
                    ].map(([key, label]) => (
                      <button
                        key={key}
                        type="button"
                        onClick={() => void handleSendKey(key)}
                        className="rounded-lg border border-slate-200 px-2.5 py-1 text-xs text-slate-700 hover:bg-slate-50"
                      >
                        {label}
                      </button>
                    ))}
                    <button
                      type="button"
                      onClick={() => void handleQuickSwipe("up")}
                      className="rounded-lg border border-slate-200 px-2.5 py-1 text-xs text-slate-700 hover:bg-slate-50"
                    >
                      上滑翻页
                    </button>
                    <button
                      type="button"
                      onClick={() => void handleQuickSwipe("down")}
                      className="rounded-lg border border-slate-200 px-2.5 py-1 text-xs text-slate-700 hover:bg-slate-50"
                    >
                      下滑刷新
                    </button>
                  </div>
                </div>
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
