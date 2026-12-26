import { useCallback, useEffect, useState } from "react";
import {
  Inbox,
  RefreshCw,
  AlertTriangle,
  FileText,
  Smartphone,
  CheckCircle2,
  ArrowRight,
  XCircle,
} from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import { badgeClass, formatDateTime } from "../../lib/labels";
import type { InboxInterventionItem, UnifiedInbox } from "../../lib/types";

interface InboxFeatureProps {
  api: WorkbenchApiClient;
  tenantId: string;
  projectId: string | null;
  onNavigate: (section: string) => void;
  onCountChange?: (count: number) => void;
}

export function InboxFeature({
  api,
  tenantId,
  projectId,
  onNavigate,
  onCountChange,
}: InboxFeatureProps) {
  const [inbox, setInbox] = useState<UnifiedInbox>({
    total_count: 0,
    interventions: [],
    draft_prds: [],
    pending_devices: [],
  });
  const [loading, setLoading] = useState(true);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);

  const loadInbox = useCallback(
    async (signal?: AbortSignal) => {
      setLoading(true);
      try {
        const data = await api.getUnifiedInbox(tenantId, projectId, signal);
        if (!signal?.aborted) {
          setInbox(data);
          onCountChange?.(data.total_count);
        }
      } catch (err) {
        if (!signal?.aborted) {
          setFeedback({
            kind: "err",
            text: err instanceof ApiClientError ? err.message : "加载统一待办失败",
          });
        }
      } finally {
        if (!signal?.aborted) {
          setLoading(false);
        }
      }
    },
    [api, tenantId, projectId, onCountChange],
  );

  useEffect(() => {
    const controller = new AbortController();
    void loadInbox(controller.signal);
    return () => controller.abort();
  }, [loadInbox]);

  async function handleResolve(item: InboxInterventionItem, choiceId: string, choiceLabel: string) {
    setBusyId(item.id);
    setFeedback(null);
    try {
      await api.resolveRunIntervention(item.project_id, item.test_run_id, item.id, item.etag, choiceId);
      setFeedback({
        kind: "ok",
        text: `已对运行「${item.run_name}」提交决策「${choiceLabel}」，服务端状态机与飞书通知卡片已同步更新。`,
      });
      await loadInbox();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "提交人工介入决策失败（可能已被处理）",
      });
    } finally {
      setBusyId(null);
    }
  }

  async function handleDismissDevice(discoveryId: string, name: string) {
    setBusyId(discoveryId);
    setFeedback(null);
    try {
      await api.dismissDeviceDiscovery(tenantId, discoveryId);
      setFeedback({ kind: "ok", text: `已忽略边缘设备发现「${name}」。` });
      await loadInbox();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "忽略发现失败",
      });
    } finally {
      setBusyId(null);
    }
  }

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div>
          <h2 className="text-xl font-semibold text-slate-900 flex items-center gap-2">
            <Inbox className="w-5 h-5 text-blue-600" />
            我的待办中心
          </h2>
          <p className="text-sm text-slate-500 mt-1">
            汇总您有权处理的运行卡点确认、待审需求基线草案与边缘新发现设备，所有决策与个人飞书机器人实时共享同一份服务端状态。
          </p>
        </div>
        <button
          type="button"
          onClick={() => void loadInbox()}
          disabled={loading}
          className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-2 text-xs font-medium text-slate-700 hover:bg-slate-50"
        >
          <RefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
          刷新待办
        </button>
      </div>

      {feedback && (
        <div
          role="status"
          className={`rounded-lg border px-4 py-3 text-xs ${
            feedback.kind === "ok"
              ? "border-emerald-200 bg-emerald-50 text-emerald-800"
              : "border-rose-200 bg-rose-50 text-rose-800"
          }`}
        >
          {feedback.text}
        </div>
      )}

      {loading ? (
        <div className="rounded-xl border border-slate-200 bg-white p-10 text-center text-xs text-slate-500">
          正在拉取您的待办清单...
        </div>
      ) : inbox.total_count === 0 ? (
        <div className="rounded-xl border border-slate-200 bg-white p-12 text-center space-y-2">
          <CheckCircle2 className="w-8 h-8 text-emerald-600 mx-auto" />
          <div className="text-sm font-semibold text-slate-800">暂无待您处理的事项</div>
          <p className="text-xs text-slate-500">
            当测试运行遇到卡点等待决策、需求草案待审阅或本机边缘节点发现新设备时，将自动聚合在此处。
          </p>
        </div>
      ) : (
        <div className="space-y-6">
          {/* 1. 运行卡点人工介入 */}
          {inbox.interventions.length > 0 && (
            <section className="space-y-3">
              <h3 className="text-sm font-semibold text-slate-800 flex items-center gap-1.5">
                <AlertTriangle className="w-4 h-4 text-amber-600" />
                等待确认的测试运行（{inbox.interventions.length}）
              </h3>
              <div className="space-y-3">
                {inbox.interventions.map((item) => {
                  const choices = Array.isArray(item.allowed_choices) ? item.allowed_choices : [];
                  return (
                    <div
                      key={item.id}
                      className="rounded-xl border border-amber-200 bg-white p-5 space-y-3"
                    >
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="flex items-center gap-2">
                          <span className="font-semibold text-sm text-slate-900">
                            {item.run_name}
                          </span>
                          <span
                            className={`inline-flex items-center rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass("amber")}`}
                          >
                            {item.reason_code}
                          </span>
                        </div>
                        <span className="text-xs text-slate-400">
                          {formatDateTime(item.created_at)}
                        </span>
                      </div>
                      <p className="text-xs text-slate-700">{item.prompt_summary}</p>
                      <div className="flex flex-wrap items-center gap-2 pt-1">
                        {choices.map((ch) => (
                          <button
                            key={ch.id}
                            type="button"
                            disabled={busyId === item.id}
                            onClick={() => void handleResolve(item, ch.id, ch.label)}
                            className="rounded-lg bg-blue-600 px-3.5 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
                          >
                            {ch.label}
                          </button>
                        ))}
                        <button
                          type="button"
                          onClick={() => onNavigate("test-runs")}
                          className="ml-auto inline-flex items-center gap-1 text-xs text-slate-600 hover:text-blue-700"
                        >
                          查看运行详情 <ArrowRight className="w-3.5 h-3.5" />
                        </button>
                      </div>
                    </div>
                  );
                })}
              </div>
            </section>
          )}

          {/* 2. 待审需求草案 */}
          {inbox.draft_prds.length > 0 && (
            <section className="space-y-3">
              <h3 className="text-sm font-semibold text-slate-800 flex items-center gap-1.5">
                <FileText className="w-4 h-4 text-blue-600" />
                待审阅需求与用例草案（{inbox.draft_prds.length}）
              </h3>
              <div className="rounded-xl border border-slate-200 bg-white divide-y divide-slate-100">
                {inbox.draft_prds.map((prd) => (
                  <div
                    key={prd.prd_document_id}
                    className="p-4 flex flex-wrap items-center justify-between gap-3"
                  >
                    <div>
                      <div className="text-sm font-medium text-slate-900">{prd.title}</div>
                      <div className="text-xs text-slate-500">
                        更新于 {formatDateTime(prd.updated_at)}
                      </div>
                    </div>
                    <button
                      type="button"
                      onClick={() => onNavigate("requirements")}
                      className="inline-flex items-center gap-1 rounded-lg border border-blue-200 bg-blue-50 px-3 py-1.5 text-xs font-medium text-blue-700 hover:bg-blue-100"
                    >
                      前往审阅确认 <ArrowRight className="w-3.5 h-3.5" />
                    </button>
                  </div>
                ))}
              </div>
            </section>
          )}

          {/* 3. 待确认边缘新设备 */}
          {inbox.pending_devices.length > 0 && (
            <section className="space-y-3">
              <h3 className="text-sm font-semibold text-slate-800 flex items-center gap-1.5">
                <Smartphone className="w-4 h-4 text-emerald-600" />
                边缘节点待确认设备（{inbox.pending_devices.length}）
              </h3>
              <div className="rounded-xl border border-slate-200 bg-white divide-y divide-slate-100">
                {inbox.pending_devices.map((dev) => (
                  <div
                    key={dev.discovery_id}
                    className="p-4 flex flex-wrap items-center justify-between gap-3"
                  >
                    <div>
                      <div className="text-sm font-medium text-slate-900">{dev.display_name}</div>
                      <div className="text-xs text-slate-500">
                        平台：{dev.platform} · 状态：{dev.readiness} · 发现于{" "}
                        {formatDateTime(dev.seen_at)}
                      </div>
                    </div>
                    <div className="flex items-center gap-2">
                      <button
                        type="button"
                        onClick={() => onNavigate("devices")}
                        className="inline-flex items-center gap-1 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700"
                      >
                        前往设备管理纳管 <ArrowRight className="w-3.5 h-3.5" />
                      </button>
                      <button
                        type="button"
                        disabled={busyId === dev.discovery_id}
                        onClick={() => void handleDismissDevice(dev.discovery_id, dev.display_name)}
                        className="inline-flex items-center gap-1 rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs text-slate-600 hover:bg-slate-50"
                      >
                        <XCircle className="w-3.5 h-3.5" />
                        忽略
                      </button>
                    </div>
                  </div>
                ))}
              </div>
            </section>
          )}
        </div>
      )}
    </div>
  );
}
