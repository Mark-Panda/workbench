import { useState } from "react";
import {
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Loader2,
  Package,
  RotateCcw,
  Square,
  XCircle,
  Zap,
} from "lucide-react";
import { badgeClass, formatDateTime, formatExecutionMode } from "../../lib/labels";
import type { TestBatchSummary } from "../../lib/types";

interface ActiveBatchesPanelProps {
  batches: TestBatchSummary[];
  onCancelBatch: (batchId: string) => Promise<void>;
  onRerunFailed: (batch: TestBatchSummary) => void;
  onSelectRun: (runId: string) => void;
}

function batchStatusMeta(status: string): {
  label: string;
  tone: "blue" | "emerald" | "amber" | "rose" | "neutral";
} {
  switch (status) {
    case "running":
      return { label: "执行中", tone: "blue" };
    case "passed":
      return { label: "全部通过", tone: "emerald" };
    case "partial":
      return { label: "部分通过", tone: "amber" };
    case "cancelled":
      return { label: "已中止", tone: "amber" };
    case "failed":
      return { label: "执行失败", tone: "rose" };
    default:
      return { label: status, tone: "neutral" };
  }
}

export function ActiveBatchesPanel({
  batches,
  onCancelBatch,
  onRerunFailed,
  onSelectRun,
}: ActiveBatchesPanelProps) {
  const [showHistory, setShowHistory] = useState(false);
  const [cancellingId, setCancellingId] = useState<string | null>(null);

  if (batches.length === 0) return null;

  const runningBatches = batches.filter((b) => b.status === "running");
  const finishedBatches = batches.filter((b) => b.status !== "running");
  const visibleBatches =
    runningBatches.length > 0
      ? [...runningBatches, ...(showHistory ? finishedBatches.slice(0, 6) : [])]
      : showHistory
        ? finishedBatches.slice(0, 6)
        : finishedBatches.slice(0, 2);

  async function handleCancel(id: string) {
    setCancellingId(id);
    try {
      await onCancelBatch(id);
    } finally {
      setCancellingId(null);
    }
  }

  return (
    <div className="rounded-xl border border-slate-200 bg-white overflow-hidden">
      <div className="px-4 py-2.5 border-b border-slate-100 bg-slate-50/70 flex flex-wrap items-center justify-between gap-2 text-xs">
        <div className="flex items-center gap-2 font-semibold text-slate-800">
          {runningBatches.length > 0 ? (
            <Loader2 className="w-3.5 h-3.5 text-blue-600 animate-spin" />
          ) : (
            <Zap className="w-3.5 h-3.5 text-blue-600" />
          )}
          <span>
            批量自动化任务队列
            {runningBatches.length > 0 ? `（${runningBatches.length} 个进行中）` : `（最近 ${batches.length} 批）`}
          </span>
        </div>
        {finishedBatches.length > (runningBatches.length > 0 ? 0 : 2) && (
          <button
            type="button"
            onClick={() => setShowHistory((v) => !v)}
            className="inline-flex items-center gap-1 text-slate-600 hover:text-slate-900"
          >
            {showHistory ? <ChevronDown className="w-3.5 h-3.5" /> : <ChevronRight className="w-3.5 h-3.5" />}
            {showHistory ? "收起历史批次" : `展开历史批次 (${finishedBatches.length})`}
          </button>
        )}
      </div>

      <div className="divide-y divide-slate-100">
        {visibleBatches.map((b) => {
          const st = batchStatusMeta(b.status);
          const modeMeta = formatExecutionMode(b.mode);
          const pct =
            b.total_items > 0
              ? Math.min(100, Math.round((b.completed_items / b.total_items) * 100))
              : 0;
          return (
            <div key={b.id} className="p-3.5 space-y-2 text-xs">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex flex-wrap items-center gap-1.5 min-w-0">
                  <span className={`rounded-full border px-2 py-0.5 text-[10px] font-medium ${badgeClass(st.tone)}`}>
                    {st.label}
                  </span>
                  <span className="font-semibold text-slate-900 truncate max-w-md">{b.name}</span>
                  <span className={`rounded border px-1.5 py-0.5 text-[10px] ${badgeClass(modeMeta.tone)}`}>
                    {modeMeta.shortLabel}
                  </span>
                  {b.target_app_bundle && (
                    <span className="inline-flex items-center gap-1 rounded bg-emerald-50 border border-emerald-200 px-1.5 py-0.5 text-[10px] font-mono text-emerald-700">
                      <Package className="w-3 h-3" />
                      {b.target_app_bundle}
                    </span>
                  )}
                </div>

                <div className="flex items-center gap-1.5 shrink-0">
                  <span className="text-[11px] font-mono text-slate-500">
                    {b.completed_items}/{b.total_items} ({pct}%)
                  </span>
                  {b.status === "running" && (
                    <button
                      type="button"
                      disabled={cancellingId === b.id}
                      onClick={() => void handleCancel(b.id)}
                      className="inline-flex items-center gap-1 rounded-lg border border-rose-200 bg-rose-50 px-2.5 py-1 text-[11px] font-medium text-rose-700 hover:bg-rose-100 disabled:opacity-50"
                    >
                      <Square className="w-3 h-3" />
                      中止批次
                    </button>
                  )}
                  {b.status !== "running" && b.failed_case_ids.length > 0 && (
                    <button
                      type="button"
                      onClick={() => onRerunFailed(b)}
                      className="inline-flex items-center gap-1 rounded-lg border border-amber-200 bg-amber-50 px-2.5 py-1 text-[11px] font-medium text-amber-800 hover:bg-amber-100"
                    >
                      <RotateCcw className="w-3 h-3" />
                      仅重跑失败 ({b.failed_case_ids.length})
                    </button>
                  )}
                  {b.run_ids.length > 0 && (
                    <button
                      type="button"
                      onClick={() => onSelectRun(b.run_ids[b.run_ids.length - 1])}
                      className="rounded-lg border border-slate-200 bg-white px-2.5 py-1 text-[11px] text-slate-700 hover:bg-slate-50"
                    >
                      查看最新报告
                    </button>
                  )}
                </div>
              </div>

              {/* 实时进度条（冻结分母 total_items） */}
              <div className="w-full h-1.5 rounded-full bg-slate-100 overflow-hidden">
                <div
                  className={`h-full transition-all duration-300 ${
                    b.status === "failed"
                      ? "bg-rose-500"
                      : b.status === "partial" || b.status === "cancelled"
                        ? "bg-amber-500"
                        : b.status === "passed"
                          ? "bg-emerald-500"
                          : "bg-blue-600"
                  }`}
                  style={{ width: `${pct}%` }}
                />
              </div>

              <div className="flex flex-wrap items-center justify-between gap-2 text-[11px] text-slate-500">
                <div className="flex flex-wrap items-center gap-3">
                  <span className="inline-flex items-center gap-1 text-emerald-700 font-medium">
                    <CheckCircle2 className="w-3 h-3" />
                    通过 {b.passed_items}
                  </span>
                  <span className="inline-flex items-center gap-1 text-rose-700 font-medium">
                    <XCircle className="w-3 h-3" />
                    失败 {b.failed_items}
                  </span>
                  {b.skipped_items > 0 && <span>跳过 {b.skipped_items}</span>}
                  {b.current_item_label && (
                    <span className="text-slate-700 truncate max-w-md">{b.current_item_label}</span>
                  )}
                </div>
                <span>{formatDateTime(b.started_at)}</span>
              </div>

              {b.errors.length > 0 && (
                <div className="rounded-lg bg-rose-50/70 border border-rose-100 px-2.5 py-1.5 text-[11px] text-rose-700 space-y-0.5">
                  {b.errors.slice(0, 3).map((e, idx) => (
                    <div key={idx}>
                      ⚠ {e.target}：{e.reason}
                    </div>
                  ))}
                  {b.errors.length > 3 && <div>...另有 {b.errors.length - 3} 项异常</div>}
                </div>
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
}
