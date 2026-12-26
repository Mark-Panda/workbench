import { useCallback, useEffect, useRef, useState, type FormEvent, type MouseEvent } from "react";
import {
  MonitorPlay,
  Lock,
  Unlock,
  X,
  Send,
  RotateCw,
  Home,
  ArrowLeft,
  Layers,
  ShieldAlert,
  Wifi,
  Clock,
  Activity,
  Radio,
} from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import { badgeClass, formatDateTime } from "../../lib/labels";
import type {
  DeviceLeaseSummary,
  TestPoolDevice,
  ViewportServerEvent,
  ViewportTicket,
} from "../../lib/types";

interface DeviceViewportDrawerProps {
  api: WorkbenchApiClient;
  projectId: string;
  device: TestPoolDevice;
  initialMode: "view_only" | "control";
  initialTicket?: ViewportTicket | null;
  onClose: () => void;
  onLeaseChanged: () => void;
}

interface ActionLogItem {
  id: string;
  at: string;
  ok: boolean;
  text: string;
}

function parseServerEvent(raw: string): ViewportServerEvent | null {
  try {
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed !== "object" || parsed === null || !("type" in parsed)) {
      return null;
    }
    return parsed as ViewportServerEvent;
  } catch {
    return null;
  }
}

export function DeviceViewportDrawer({
  api,
  projectId,
  device,
  initialMode,
  initialTicket = null,
  onClose,
  onLeaseChanged,
}: DeviceViewportDrawerProps) {
  const [ticket, setTicket] = useState<ViewportTicket | null>(initialTicket);
  const [lease, setLease] = useState<DeviceLeaseSummary | null>(device.active_lease);
  const [wsState, setWsState] = useState<"connecting" | "connected" | "closed">("connecting");
  const [closedReason, setClosedReason] = useState<string | null>(null);
  const [transportLabel, setTransportLabel] = useState<string>("建立连接中");
  const [edgeOnline, setEdgeOnline] = useState<boolean>(device.tunnel_online);
  const [canControl, setCanControl] = useState<boolean>(false);
  const [privacyBlurred, setPrivacyBlurred] = useState<boolean>(false);
  const [viewers, setViewers] = useState<Array<{ id: string; name: string }>>([]);
  const [frameSrc, setFrameSrc] = useState<string | null>(null);
  const [frameCaption, setFrameCaption] = useState<string | null>(null);
  const [isLandscape, setIsLandscape] = useState<boolean>(false);
  const [telemetry, setTelemetry] = useState<{
    cpuPct: number;
    memMb: number;
    tempC?: number | null;
    batteryPct?: number | null;
  } | null>(null);
  const [webrtcStatus, setWebrtcStatus] = useState<string | null>(null);
  const [webrtcActive, setWebrtcActive] = useState<boolean>(false);
  const [webrtcVideoReady, setWebrtcVideoReady] = useState<boolean>(false);
  const [webrtcStats, setWebrtcStats] = useState<{
    fps: number;
    width: number;
    height: number;
    codec: string;
    rttMs: number | null;
    framesDecoded: number;
  } | null>(null);
  const [inputText, setInputText] = useState("");
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);
  const [actionLogs, setActionLogs] = useState<ActionLogItem[]>([]);

  const wsRef = useRef<WebSocket | null>(null);
  const pcRef = useRef<RTCPeerConnection | null>(null);
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const lastEscRef = useRef<number>(0);
  const onLeaseChangedRef = useRef(onLeaseChanged);
  onLeaseChangedRef.current = onLeaseChanged;

  const closePeerConnection = useCallback(() => {
    const pc = pcRef.current;
    pcRef.current = null;
    if (pc) {
      try {
        pc.close();
      } catch {
        // ignore close error
      }
    }
    if (videoRef.current) {
      videoRef.current.srcObject = null;
    }
    setWebrtcActive(false);
    setWebrtcVideoReady(false);
    setWebrtcStats(null);
  }, []);

  const appendLog = useCallback((ok: boolean, text: string) => {
    setActionLogs((prev) => [
      {
        id: `${Date.now()}-${Math.random().toString(16).slice(2)}`,
        at: new Date().toLocaleTimeString("zh-CN", { hour12: false }),
        ok,
        text,
      },
      ...prev.slice(0, 19),
    ]);
  }, []);

  // 首次打开时按需申请投屏或控制票据（不随父组件重渲染重复覆写已升级的控制票据）
  useEffect(() => {
    if (initialTicket) {
      setTicket(initialTicket);
      return;
    }
    const controller = new AbortController();
    void (async () => {
      try {
        if (initialMode === "control") {
          const res = await api.acquireDeviceLease(projectId, device.id, 30);
          if (!controller.signal.aborted) {
            setLease(res.lease);
            setTicket(res.viewport);
            onLeaseChangedRef.current();
          }
        } else {
          const vp = await api.issueViewportTicket(projectId, device.id, "view_only");
          if (!controller.signal.aborted) {
            setTicket(vp);
          }
        }
      } catch (err) {
        if (!controller.signal.aborted) {
          setWsState("closed");
          setFeedback({
            kind: "err",
            text: err instanceof ApiClientError ? err.message : "获取实时投屏票据失败",
          });
        }
      }
    })();
    return () => controller.abort();
  }, [api, projectId, device.id, initialMode, initialTicket]);

  // 建立到 tunnel-gateway 的 WebSocket 投屏与信令通道；卸载或换票据时彻底清理并隔离旧连接事件
  useEffect(() => {
    if (!ticket) {
      return;
    }
    setWsState("connecting");
    setClosedReason(null);
    setCanControl(false);

    const wsUrl = `${ticket.tunnel_ws_url}?ticket=${encodeURIComponent(ticket.ticket)}`;
    const ws = new WebSocket(wsUrl);
    wsRef.current = ws;

    ws.onopen = () => {
      if (wsRef.current !== ws) {
        return;
      }
      setWsState("connected");
      ws.send(JSON.stringify({ type: "request_snapshot" }));
    };

    ws.onmessage = (event) => {
      if (wsRef.current !== ws || typeof event.data !== "string") {
        return;
      }
      const ev = parseServerEvent(event.data);
      if (!ev) {
        return;
      }
      switch (ev.type) {
        case "stream_meta":
          setEdgeOnline(ev.edge_online);
          setPrivacyBlurred(ev.privacy_blurred);
          setTransportLabel(
            ev.transport === "webrtc_p2p"
              ? "WebRTC P2P 直连"
              : ev.edge_online
                ? "云端受控中继画布"
                : "边缘节点离线待机",
          );
          break;
        case "control_state":
          setCanControl(ev.can_control);
          setViewers(ev.viewers);
          break;
        case "frame_update":
          setEdgeOnline(true);
          setPrivacyBlurred(ev.privacy_blurred);
          setFrameSrc(`data:${ev.mime_type};base64,${ev.frame_b64}`);
          setFrameCaption(ev.caption ?? null);
          break;
        case "command_ack":
          if (typeof ev.privacy_blurred === "boolean") {
            setPrivacyBlurred(ev.privacy_blurred);
          }
          appendLog(ev.ok, ev.summary);
          break;
        case "telemetry_tick":
          setTelemetry({
            cpuPct: ev.cpu_pct,
            memMb: ev.mem_mb,
            tempC: ev.temp_c,
            batteryPct: ev.battery_pct,
          });
          break;
        case "webrtc_signal": {
          const sig = ev.signal;
          const pc = pcRef.current;
          if (pc && sig.type === "answer" && typeof sig.sdp === "string") {
            setWebrtcStatus(`已收到边缘信令应答（节点 ${ev.from_edge_id}），正在建立 UDP P2P 通道...`);
            appendLog(true, `WebRTC 信令协商应答已抵达（来源：${ev.from_edge_id}）`);
            void pc
              .setRemoteDescription({ type: "answer", sdp: sig.sdp })
              .catch((err: unknown) => {
                appendLog(
                  false,
                  `应用 WebRTC Answer 失败：${err instanceof Error ? err.message : String(err)}`,
                );
              });
          } else if (pc && typeof sig.candidate === "string" && sig.candidate.length > 0) {
            void pc
              .addIceCandidate({
                candidate: sig.candidate,
                sdpMid: typeof sig.sdpMid === "string" ? sig.sdpMid : undefined,
                sdpMLineIndex:
                  typeof sig.sdpMLineIndex === "number" ? sig.sdpMLineIndex : undefined,
              })
              .catch(() => {
                // ignore late ICE candidate
              });
          } else {
            setWebrtcStatus(`已收到边缘信令应答（节点 ${ev.from_edge_id}）`);
            appendLog(true, `WebRTC 信令协商应答已抵达（来源：${ev.from_edge_id}）`);
          }
          break;
        }
        case "control_rejected":
          setFeedback({ kind: "err", text: `指令已拒绝：${ev.message}` });
          appendLog(false, `[拒绝] ${ev.message}`);
          break;
        case "session_closed":
          setWsState("closed");
          setCanControl(false);
          setClosedReason(ev.reason);
          appendLog(false, `会话已关闭：${ev.reason}`);
          break;
      }
    };

    ws.onerror = () => {
      if (wsRef.current === ws) {
        setFeedback({ kind: "err", text: "实时投屏连接发生网络异常" });
      }
    };

    ws.onclose = () => {
      if (wsRef.current === ws) {
        setWsState("closed");
        setCanControl(false);
      }
    };

    return () => {
      closePeerConnection();
      if (wsRef.current === ws) {
        wsRef.current = null;
      }
      if (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING) {
        ws.close();
      }
    };
  }, [ticket, appendLog, closePeerConnection]);

  // 实时轮询 WebRTC P2P H.264 统计信息（真实解码帧率、分辨率、编码格式与局域网 UDP RTT）
  useEffect(() => {
    if (!webrtcActive) {
      return;
    }
    const timer = window.setInterval(() => {
      const pc = pcRef.current;
      if (!pc) {
        return;
      }
      void pc.getStats().then((report) => {
        let fps = 0;
        let width = 0;
        let height = 0;
        let framesDecoded = 0;
        let codecId = "";
        let codecName = "H264";
        let rttMs: number | null = null;
        const codecs = new Map<string, string>();

        report.forEach((stat) => {
          const s = stat as Record<string, unknown>;
          if (s.type === "codec" && typeof s.id === "string" && typeof s.mimeType === "string") {
            codecs.set(s.id, s.mimeType);
          }
          if (s.type === "inbound-rtp" && s.kind === "video") {
            if (typeof s.framesPerSecond === "number") fps = Math.round(s.framesPerSecond);
            if (typeof s.frameWidth === "number") width = s.frameWidth;
            if (typeof s.frameHeight === "number") height = s.frameHeight;
            if (typeof s.framesDecoded === "number") framesDecoded = s.framesDecoded;
            if (typeof s.codecId === "string") codecId = s.codecId;
          }
          if (
            s.type === "candidate-pair" &&
            s.state === "succeeded" &&
            typeof s.currentRoundTripTime === "number"
          ) {
            rttMs = Math.round(s.currentRoundTripTime * 10000) / 10;
          }
        });
        if (codecId && codecs.has(codecId)) {
          codecName = codecs.get(codecId) ?? "H264";
        }
        setWebrtcStats({ fps, width, height, codec: codecName, rttMs, framesDecoded });
      });
    }, 1000);
    return () => window.clearInterval(timer);
  }, [webrtcActive]);

  const sendCommand = useCallback(
    (payload: Record<string, unknown>) => {
      const ws = wsRef.current;
      if (!ws || ws.readyState !== WebSocket.OPEN) {
        setFeedback({ kind: "err", text: "投屏通道尚未连接，无法发送指令。" });
        return;
      }
      ws.send(JSON.stringify(payload));
    },
    [],
  );

  // 双击 Esc 触发紧急打断自动化接管（02 专册）
  useEffect(() => {
    function onKeyDown(e: KeyboardEvent) {
      if (e.key === "Escape" && canControl) {
        const now = Date.now();
        if (now - lastEscRef.current < 450) {
          sendCommand({ type: "interrupt_ai", reason: "user_double_esc" });
          lastEscRef.current = 0;
        } else {
          lastEscRef.current = now;
        }
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [canControl, sendCommand]);

  function handleCanvasClick(e: MouseEvent<HTMLDivElement>) {
    if (!canControl || wsState !== "connected" || privacyBlurred) {
      return;
    }
    const rect = e.currentTarget.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) {
      return;
    }
    const x = Math.max(0, Math.min(1, (e.clientX - rect.left) / rect.width));
    const y = Math.max(0, Math.min(1, (e.clientY - rect.top) / rect.height));
    sendCommand({
      type: "manual_pointer",
      kind: "tap",
      from: { x, y },
    });
  }

  function handleSendText(e: FormEvent) {
    e.preventDefault();
    if (!canControl || !inputText.trim()) {
      return;
    }
    sendCommand({
      type: "manual_input_text",
      text: inputText,
      submit: true,
    });
    setInputText("");
  }

  async function handleAcquireControl() {
    setBusy(true);
    setFeedback(null);
    try {
      const res = await api.acquireDeviceLease(projectId, device.id, 30);
      setLease(res.lease);
      setTicket(res.viewport);
      setFeedback({
        kind: "ok",
        text: `已获取独占控制租约（第 ${res.lease.lease_epoch} 代），有效至 ${formatDateTime(res.lease.expires_at)}。`,
      });
      onLeaseChanged();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "申请独占控制租约失败",
      });
    } finally {
      setBusy(false);
    }
  }

  async function handleRenewLease() {
    if (!lease) {
      return;
    }
    setBusy(true);
    setFeedback(null);
    try {
      const updated = await api.renewDeviceLease(projectId, device.id, lease.etag, 30);
      setLease(updated);
      setFeedback({
        kind: "ok",
        text: `已续期独占租约至 ${formatDateTime(updated.expires_at)}。`,
      });
      onLeaseChanged();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "续期租约失败",
      });
    } finally {
      setBusy(false);
    }
  }

  async function handleReleaseLease(forceClear = false) {
    setBusy(true);
    setFeedback(null);
    try {
      const updated = await api.releaseDeviceLease(projectId, device.id, forceClear);
      setLease(updated);
      setFeedback({
        kind: "ok",
        text:
          updated.state === "released"
            ? "设备控制租约已释放并确认清理完成。"
            : "已发起租约归还，正在等待边缘节点完成隐私清理并回执确认。",
      });
      onLeaseChanged();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "归还设备租约失败",
      });
    } finally {
      setBusy(false);
    }
  }

  async function handleNegotiateWebRtc() {
    if (typeof RTCPeerConnection === "undefined") {
      setWebrtcStatus("当前运行环境不支持 RTCPeerConnection");
      return;
    }
    closePeerConnection();
    setWebrtcStatus("正在建立局域网 WebRTC P2P H.264 视频通道...");
    try {
      const pc = new RTCPeerConnection({ iceServers: [] });
      pcRef.current = pc;
      pc.addTransceiver("video", { direction: "recvonly" });

      pc.onicecandidate = (ev) => {
        if (ev.candidate) {
          sendCommand({
            type: "webrtc_signal",
            signal: {
              candidate: ev.candidate.candidate,
              sdpMid: ev.candidate.sdpMid,
              sdpMLineIndex: ev.candidate.sdpMLineIndex,
            },
          });
        }
      };

      pc.ontrack = (ev) => {
        const stream = ev.streams[0] ?? new MediaStream([ev.track]);
        setWebrtcActive(true);
        setTransportLabel("WebRTC P2P H.264 直连");
        setWebrtcStatus("WebRTC P2P H.264 视频轨已连通（局域网 UDP 直连）");
        appendLog(true, "已收到边缘端 WebRTC P2P H.264 实时视频流");
        const attach = () => {
          if (videoRef.current) {
            videoRef.current.srcObject = stream;
            void videoRef.current.play().catch(() => {
              // muted autoplay retry handled by browser
            });
          }
        };
        attach();
        requestAnimationFrame(attach);
      };

      pc.onconnectionstatechange = () => {
        if (pcRef.current !== pc) return;
        if (pc.connectionState === "connected") {
          setWebrtcStatus("WebRTC P2P H.264 已连通（UDP 直连）");
        } else if (pc.connectionState === "failed" || pc.connectionState === "closed") {
          setWebrtcActive(false);
          setWebrtcVideoReady(false);
        }
      };

      const offer = await pc.createOffer();
      await pc.setLocalDescription(offer);
      sendCommand({
        type: "webrtc_signal",
        signal: { type: "offer", sdp: offer.sdp ?? "" },
      });
    } catch (err) {
      setWebrtcStatus(
        `WebRTC P2P 协商失败：${err instanceof Error ? err.message : String(err)}`,
      );
    }
  }

  const isHostPc = device.platform.startsWith("desktop_") || device.platform === "web";
  const controlsUnlocked = canControl && wsState === "connected" && !privacyBlurred;
  const effectiveLandscape =
    webrtcStats && webrtcStats.width > 0 && webrtcStats.height > 0
      ? webrtcStats.width > webrtcStats.height
      : isHostPc || isLandscape;

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label={`实时投屏与控制：${device.name}`}
      className="fixed inset-0 z-50 bg-slate-900/50 flex items-center justify-end"
    >
      <div className="w-full max-w-4xl h-full bg-white shadow-2xl flex flex-col overflow-hidden">
        {/* 顶部状态栏：投屏、借用、控制权三态分别明确展示 */}
        <div className="px-5 py-4 border-b border-slate-200 flex flex-wrap items-center justify-between gap-3">
          <div className="space-y-1">
            <div className="flex flex-wrap items-center gap-2">
              <MonitorPlay className="w-5 h-5 text-blue-600" />
              <h3 className="text-base font-semibold text-slate-900">{device.name}</h3>
              <span
                className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(
                  wsState === "connected" ? "emerald" : "amber",
                )}`}
              >
                <Wifi className="w-3 h-3" />
                {wsState === "connected"
                  ? transportLabel
                  : wsState === "connecting"
                    ? "正在连接隧道..."
                    : "连接已关闭"}
              </span>
              <span
                className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(
                  canControl ? "blue" : "neutral",
                )}`}
              >
                {canControl ? <Unlock className="w-3 h-3" /> : <Lock className="w-3 h-3" />}
                {canControl ? "已确认控制权（可交互）" : "只读投屏观摩（未持控制权）"}
              </span>
            </div>
            <div className="text-xs text-slate-500">
              所属节点：{device.agent_hostname}（第 {device.binding_generation} 代绑定） · 在线观摩：
              {viewers.length} 人
              {telemetry && (
                <>
                  {" "}
                  · CPU {telemetry.cpuPct.toFixed(1)}% · 内存 {telemetry.memMb} MB
                  {telemetry.tempC != null ? ` · 温度 ${telemetry.tempC.toFixed(1)}°C` : ""}
                  {telemetry.batteryPct != null ? ` · 电量 ${telemetry.batteryPct}%` : ""}
                </>
              )}
            </div>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭投屏控制抽屉"
            className="rounded-lg border border-slate-200 p-1.5 text-slate-500 hover:bg-slate-100"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* 租约控制条 */}
        <div className="px-5 py-3 bg-slate-50 border-b border-slate-200 flex flex-wrap items-center justify-between gap-3 text-xs">
          <div className="flex flex-wrap items-center gap-2">
            <Clock className="w-3.5 h-3.5 text-slate-500" />
            {lease ? (
              <span>
                当前租约：
                <span className="font-semibold text-slate-900">{lease.holder_display_name}</span>（
                {lease.state === "active"
                  ? `独占有效至 ${formatDateTime(lease.expires_at)}`
                  : lease.state === "releasing"
                    ? "正在释放，等待边缘清理确认"
                    : lease.state === "quarantined"
                      ? "隔离待清理（未确认不可借用）"
                      : "已释放清理"}
                ）
              </span>
            ) : (
              <span className="text-slate-600">当前无独占控制租约（可仅观摩，或申请独占借用）</span>
            )}
          </div>
          <div className="flex flex-wrap items-center gap-2">
            {!canControl && device.can_takeover && (!lease || lease.state === "released") && (
              <button
                type="button"
                disabled={busy}
                onClick={() => void handleAcquireControl()}
                className="rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
              >
                申请 30 分钟独占控制
              </button>
            )}
            {lease && lease.state === "active" && lease.is_held_by_me && (
              <>
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => void handleRenewLease()}
                  className="rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
                >
                  续期 30 分钟
                </button>
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => void handleReleaseLease(false)}
                  className="rounded-lg bg-rose-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-rose-700 disabled:opacity-50"
                >
                  归还并触发边缘清理
                </button>
              </>
            )}
            {lease && (lease.state === "releasing" || lease.state === "quarantined") && (
              <button
                type="button"
                disabled={busy}
                onClick={() => void handleReleaseLease(true)}
                className="rounded-lg border border-amber-300 bg-amber-50 px-3 py-1.5 text-xs font-medium text-amber-900 hover:bg-amber-100"
              >
                强制清除待清理隔离
              </button>
            )}
          </div>
        </div>

        {feedback && (
          <div
            role="status"
            className={`mx-5 mt-3 rounded-lg border px-4 py-2.5 text-xs ${
              feedback.kind === "ok"
                ? "border-emerald-200 bg-emerald-50 text-emerald-800"
                : "border-rose-200 bg-rose-50 text-rose-800"
            }`}
          >
            {feedback.text}
          </div>
        )}

        {closedReason && (
          <div className="mx-5 mt-3 rounded-lg border border-amber-200 bg-amber-50 px-4 py-2.5 text-xs text-amber-900">
            通道已关闭（原因：{closedReason}）。若需继续操作，请重新确认权限或重新申请控制租约。
          </div>
        )}

        {/* 主内容双栏：左实时投屏画布 + 右交互控制台与回执轨迹 */}
        <div className="flex-1 min-h-0 grid grid-cols-1 lg:grid-cols-12 gap-5 p-5 overflow-y-auto">
          {/* 左：投屏画布 */}
          <div className="lg:col-span-6 flex flex-col items-center gap-3">
            <div
              data-testid="viewport-canvas"
              onClick={handleCanvasClick}
              className={`relative w-full rounded-2xl border-2 overflow-hidden bg-slate-950 flex items-center justify-center select-none ${
                effectiveLandscape ? "max-w-[520px] aspect-[16/10]" : "max-w-[360px] aspect-[390/640]"
              } ${
                controlsUnlocked
                  ? "border-blue-500 cursor-crosshair shadow-md"
                  : "border-slate-300 cursor-default"
              }`}
            >
              <video
                ref={videoRef}
                autoPlay
                muted
                playsInline
                onLoadedMetadata={(e) => {
                  const v = e.currentTarget;
                  if (v.videoWidth > 0 && v.videoHeight > 0) {
                    setIsLandscape(v.videoWidth > v.videoHeight);
                  }
                }}
                onLoadedData={(e) => {
                  const v = e.currentTarget;
                  if (v.videoWidth > 0 && v.videoHeight > 0) {
                    setIsLandscape(v.videoWidth > v.videoHeight);
                    setWebrtcVideoReady(true);
                  }
                }}
                onPlaying={(e) => {
                  const v = e.currentTarget;
                  if (v.videoWidth > 0 && v.videoHeight > 0) {
                    setIsLandscape(v.videoWidth > v.videoHeight);
                    setWebrtcVideoReady(true);
                  }
                }}
                onResize={(e) => {
                  const v = e.currentTarget;
                  if (v.videoWidth > 0 && v.videoHeight > 0) {
                    setIsLandscape(v.videoWidth > v.videoHeight);
                  }
                }}
                data-testid="viewport-webrtc-video"
                className={`w-full h-full object-contain transition ${
                  webrtcActive
                    ? webrtcVideoReady
                      ? "block"
                      : "absolute inset-0 opacity-0 pointer-events-none"
                    : "hidden"
                } ${privacyBlurred ? "blur-xl scale-105 opacity-70" : ""}`}
              />
              {!(webrtcActive && webrtcVideoReady) &&
                (frameSrc ? (
                  <img
                    src={frameSrc}
                    alt={`设备实时画面 ${device.name}`}
                    onLoad={(e) => {
                      const img = e.currentTarget;
                      if (img.naturalWidth > 0 && img.naturalHeight > 0) {
                        setIsLandscape(img.naturalWidth > img.naturalHeight);
                      }
                    }}
                    className={`w-full h-full object-contain transition ${
                      privacyBlurred ? "blur-xl scale-105 opacity-70" : ""
                    }`}
                  />
                ) : (
                  <div className="text-center px-6 space-y-2 text-slate-400">
                    <MonitorPlay className="w-8 h-8 mx-auto opacity-60" />
                    <div className="text-xs">
                      {edgeOnline
                        ? "等待边缘节点推送首帧实时画面..."
                        : "对应边缘节点当前未建立隧道连接"}
                    </div>
                  </div>
                ))}

              {privacyBlurred && (
                <div className="absolute inset-0 bg-slate-900/70 backdrop-blur-md flex flex-col items-center justify-center p-6 text-center space-y-3">
                  <ShieldAlert className="w-8 h-8 text-amber-400" />
                  <div className="text-sm font-semibold text-white">已触发隐私围栏模糊保护</div>
                  <p className="text-xs text-slate-300">
                    设备已切出白名单被测应用，边缘端已自动模糊画面并锁定远程输入。
                  </p>
                  {canControl && wsState === "connected" && (
                    <button
                      type="button"
                      onClick={(e) => {
                        e.stopPropagation();
                        sendCommand({ type: "manual_key", key: "return_to_allowed_app" });
                      }}
                      className="rounded-lg bg-amber-500 px-3.5 py-1.5 text-xs font-semibold text-slate-950 hover:bg-amber-400"
                    >
                      返回白名单应用
                    </button>
                  )}
                </div>
              )}
            </div>
            {frameCaption && (
              <div className="text-xs text-slate-600 text-center max-w-[360px]">
                最近帧状态：{frameCaption}
              </div>
            )}
          </div>

          {/* 右：交互操控与日志 */}
          <div className="lg:col-span-6 flex flex-col gap-4">
            <div className="rounded-xl border border-slate-200 p-4 space-y-3">
              <div className="flex items-center justify-between">
                <h4 className="text-xs font-semibold text-slate-800">远程输入与硬件按键</h4>
                <button
                  type="button"
                  disabled={wsState !== "connected"}
                  onClick={() => void handleNegotiateWebRtc()}
                  className="inline-flex items-center gap-1 rounded-md border border-slate-200 px-2 py-1 text-[11px] text-slate-700 hover:bg-slate-50 disabled:opacity-50"
                >
                  <Radio className="w-3 h-3 text-blue-600" />
                  协商 WebRTC P2P
                </button>
              </div>
              {webrtcStatus && (
                <div className="text-[11px] text-blue-700 space-y-1">
                  <div>{webrtcStatus}</div>
                  {webrtcStats && (
                    <div
                      data-testid="webrtc-live-stats"
                      className="font-mono text-[11px] rounded bg-blue-50 border border-blue-200 px-2 py-1 text-blue-900"
                    >
                      {webrtcStats.codec} · {webrtcStats.width}x{webrtcStats.height} ·{" "}
                      {webrtcStats.fps} fps · 已解码 {webrtcStats.framesDecoded} 帧
                      {webrtcStats.rttMs !== null ? ` · LAN RTT ${webrtcStats.rttMs} ms` : ""}
                    </div>
                  )}
                </div>
              )}

              {!canControl && (
                <div className="rounded-lg bg-slate-50 border border-slate-200 p-3 text-xs text-slate-600">
                  当前为只读投屏观摩模式，不具备远程输入权限。确认获得独占控制租约后才会开放触控、文本与硬件按键输入。
                </div>
              )}

              <form onSubmit={handleSendText} className="flex gap-2">
                <input
                  id="viewport-text-input"
                  disabled={!controlsUnlocked}
                  value={inputText}
                  onChange={(e) => setInputText(e.target.value)}
                  placeholder={controlsUnlocked ? "向受控设备发送文本输入..." : "未持有控制权"}
                  className="flex-1 rounded-lg border border-slate-300 px-3 py-1.5 text-xs disabled:bg-slate-100"
                />
                <button
                  type="submit"
                  disabled={!controlsUnlocked || !inputText.trim()}
                  className="inline-flex items-center gap-1 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-40"
                >
                  <Send className="w-3.5 h-3.5" />
                  发送输入
                </button>
              </form>

              <div className="grid grid-cols-2 sm:grid-cols-4 gap-2">
                {isHostPc ? (
                  <>
                    <button
                      type="button"
                      disabled={!controlsUnlocked}
                      onClick={() => sendCommand({ type: "manual_key", key: "escape" })}
                      className="inline-flex items-center justify-center gap-1 rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50 disabled:opacity-40"
                    >
                      Esc
                    </button>
                    <button
                      type="button"
                      disabled={!controlsUnlocked}
                      onClick={() => sendCommand({ type: "manual_key", key: "tab" })}
                      className="inline-flex items-center justify-center gap-1 rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50 disabled:opacity-40"
                    >
                      Tab
                    </button>
                    <button
                      type="button"
                      disabled={!controlsUnlocked}
                      onClick={() => sendCommand({ type: "manual_key", key: "enter" })}
                      className="inline-flex items-center justify-center gap-1 rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50 disabled:opacity-40"
                    >
                      Enter
                    </button>
                    <button
                      type="button"
                      disabled={!controlsUnlocked}
                      onClick={() =>
                        sendCommand({
                          type: "sync_clipboard",
                          text: inputText.trim() || "AI Workbench 宿主机剪贴板验证",
                        })
                      }
                      className="inline-flex items-center justify-center gap-1 rounded-lg border border-blue-200 bg-blue-50 px-2.5 py-1.5 text-xs text-blue-700 hover:bg-blue-100 disabled:opacity-40"
                    >
                      同步剪贴板
                    </button>
                  </>
                ) : (
                  <>
                    <button
                      type="button"
                      disabled={!controlsUnlocked}
                      onClick={() => sendCommand({ type: "manual_key", key: "back" })}
                      className="inline-flex items-center justify-center gap-1 rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50 disabled:opacity-40"
                    >
                      <ArrowLeft className="w-3.5 h-3.5" />
                      返回
                    </button>
                    <button
                      type="button"
                      disabled={!controlsUnlocked}
                      onClick={() => sendCommand({ type: "manual_key", key: "home" })}
                      className="inline-flex items-center justify-center gap-1 rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50 disabled:opacity-40"
                    >
                      <Home className="w-3.5 h-3.5" />
                      主页
                    </button>
                    <button
                      type="button"
                      disabled={!controlsUnlocked}
                      onClick={() => sendCommand({ type: "manual_key", key: "app_switch" })}
                      className="inline-flex items-center justify-center gap-1 rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50 disabled:opacity-40"
                    >
                      <Layers className="w-3.5 h-3.5" />
                      多任务
                    </button>
                    <button
                      type="button"
                      disabled={!controlsUnlocked}
                      onClick={() => sendCommand({ type: "manual_key", key: "rotate" })}
                      className="inline-flex items-center justify-center gap-1 rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50 disabled:opacity-40"
                    >
                      <RotateCw className="w-3.5 h-3.5" />
                      旋转
                    </button>
                  </>
                )}
              </div>
              {controlsUnlocked && (
                <div className="text-[11px] text-slate-400">
                  提示：直接点击左侧实时画面即可下发精准归一化点击；连按两次 Esc 可紧急打断自动化步骤。
                </div>
              )}
            </div>

            {/* 实时指令回执轨迹 */}
            <div className="flex-1 rounded-xl border border-slate-200 p-4 flex flex-col gap-2 min-h-48">
              <div className="text-xs font-semibold text-slate-800 flex items-center gap-1.5">
                <Activity className="w-3.5 h-3.5 text-blue-600" />
                实时操控回执与通道日志
              </div>
              {actionLogs.length === 0 ? (
                <div className="text-xs text-slate-400 py-4 text-center">
                  尚无控制指令回执记录
                </div>
              ) : (
                <div className="space-y-1.5 overflow-y-auto max-h-64 text-xs">
                  {actionLogs.map((log) => (
                    <div
                      key={log.id}
                      className={`rounded-md border px-2.5 py-1.5 flex items-start justify-between gap-2 ${
                        log.ok
                          ? "border-slate-200 bg-slate-50 text-slate-700"
                          : "border-rose-200 bg-rose-50 text-rose-800"
                      }`}
                    >
                      <span>{log.text}</span>
                      <span className="text-[10px] text-slate-400 shrink-0">{log.at}</span>
                    </div>
                  ))}
                </div>
              )}
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
