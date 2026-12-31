import { useMemo, useState } from "react";
import { Clock, Loader2, RotateCcw, Trash2 } from "lucide-react";
import { badgeClass, formatDateTime, platformLabels } from "../../lib/labels";
import type { RequirementImportJob } from "../../lib/types";

interface ImportJobsTabProps {
  importJobs: RequirementImportJob[];
  activeImportCount: number;
  clockMs: number;
  busy: boolean;
  importStageLabels: Record<string, string>;
  importStateMeta: Record<string, { label: string; tone: "neutral" | "blue" | "emerald" | "amber" | "rose" }>;
  formatElapsedSec: (createdAt: string, nowMs: number) => string;
  jobSourceMeta: (sourceType: string) => {
    label: string;
    tone: "neutral" | "blue" | "emerald" | "amber" | "rose";
  };
  isImportActive: (job: RequirementImportJob) => boolean;
  onOpenRequirement: (reqId: string) => void;
  onEditAndRetry: (job: RequirementImportJob) => void;
  onRequestDeleteJob: (job: RequirementImportJob) => void;
  onRequestClearFailed: () => void;
}

type JobFilter = "all" | "active" | "succeeded" | "failed";

export function ImportJobsTab({
  importJobs,
  activeImportCount,
  clockMs,
  busy,
  importStageLabels,
  importStateMeta,
  formatElapsedSec,
  jobSourceMeta,
  isImportActive,
  onOpenRequirement,
  onEditAndRetry,
  onRequestDeleteJob,
  onRequestClearFailed,
}: ImportJobsTabProps) {
  const [filter, setFilter] = useState<JobFilter>("all");

  const counts = useMemo(() => {
    let active = 0;
    let succeeded = 0;
    let failed = 0;
    for (const j of importJobs) {
      if (isImportActive(j)) active += 1;
      else if (j.state === "succeeded") succeeded += 1;
      else if (j.state === "failed") failed += 1;
    }
    return { all: importJobs.length, active, succeeded, failed };
  }, [importJobs, isImportActive]);

  const visibleJobs = useMemo(() => {
    return importJobs.filter((j) => {
      if (filter === "active") return isImportActive(j);
      if (filter === "succeeded") return j.state === "succeeded";
      if (filter === "failed") return j.state === "failed";
      return true;
    });
  }, [importJobs, filter, isImportActive]);

  return (
    <div className="rounded-xl border border-slate-200 bg-white overflow-hidden">
      <div className="px-4 py-3 border-b border-slate-100 flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-1.5">
          {(
            [
              ["all", `全部 (${counts.all})`],
              ["active", `进行中 (${counts.active})`],
              ["succeeded", `已完成 (${counts.succeeded})`],
              ["failed", `失败 (${counts.failed})`],
            ] as const
          ).map(([key, label]) => (
            <button
              key={key}
              type="button"
              onClick={() => setFilter(key)}
              className={`rounded-lg border px-2.5 py-1 text-xs font-medium transition ${
                filter === key
                  ? "border-blue-600 bg-blue-600 text-white"
                  : "border-slate-200 bg-white text-slate-600 hover:bg-slate-50"
              }`}
            >
              {label}
            </button>
          ))}
        </div>

        <div className="flex items-center gap-3">
          <span className="text-xs text-slate-400">
            {activeImportCount > 0
              ? `有 ${activeImportCount} 项进行中（实时同步）`
              : `共 ${importJobs.length} 条记录`}
          </span>
          {counts.failed > 0 && (
            <button
              type="button"
              disabled={busy}
              onClick={onRequestClearFailed}
              className="inline-flex items-center gap-1 rounded-lg border border-rose-200 bg-rose-50 px-2.5 py-1 text-xs font-medium text-rose-700 hover:bg-rose-100 disabled:opacity-50"
            >
              <Trash2 className="w-3 h-3" />
              清理全部失败 ({counts.failed})
            </button>
          )}
        </div>
      </div>

      {visibleJobs.length === 0 ? (
        <div className="p-10 text-center text-xs text-slate-400 space-y-2">
          <Clock className="w-7 h-7 text-slate-300 mx-auto" />
          <div>
            {importJobs.length === 0
              ? "暂无后台拆分或导入任务。可在需求详情页点击「执行重新拆分」，或点击「拆分 / 导入需求」提交飞书异步导入任务。"
              : "当前筛选条件下没有任务记录。"}
          </div>
        </div>
      ) : (
        <div className="divide-y divide-slate-100">
          {visibleJobs.map((job) => {
            const sm = importStateMeta[job.state] ?? {
              label: job.state,
              tone: "neutral" as const,
            };
            const kindMeta = jobSourceMeta(job.source_type);
            const active = isImportActive(job);
            return (
              <div
                key={job.id}
                className="p-4 flex flex-wrap items-center justify-between gap-3 hover:bg-slate-50/50 transition"
              >
                <div className="space-y-1.5 min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <span
                      className={`inline-flex items-center gap-1 rounded border px-1.5 py-0.5 text-[11px] font-medium ${badgeClass(sm.tone)}`}
                    >
                      {active && <Loader2 className="w-3 h-3 animate-spin" />}
                      {sm.label}
                    </span>
                    <span
                      className={`rounded border px-1.5 py-0.5 text-[10px] font-medium ${badgeClass(kindMeta.tone)}`}
                    >
                      {kindMeta.label}
                    </span>
                    <span className="text-xs font-medium text-slate-800">
                      {importStageLabels[job.stage] ?? job.stage}
                    </span>
                    <span className="text-[11px] font-mono text-slate-400">{job.revision}</span>
                    <span className="text-[11px] font-mono font-semibold text-blue-700">
                      {job.progress_percent}%
                    </span>
                    {job.progress_total > 0 && (
                      <span className="text-[11px] font-mono text-slate-500">
                        ({job.progress_current}/{job.progress_total})
                      </span>
                    )}
                    {job.platforms.map((p) => (
                      <span
                        key={p}
                        className="rounded bg-slate-100 px-1.5 py-0.5 text-[10px] text-slate-600"
                      >
                        {platformLabels[p] ?? p}
                      </span>
                    ))}
                  </div>
                  <div className="text-xs font-medium text-slate-700 truncate">
                    {job.source_ref}
                  </div>
                  <div className="w-full max-w-xl h-1.5 rounded-full bg-slate-100 overflow-hidden">
                    <div
                      className={`h-full rounded-full transition-all duration-300 ${
                        job.state === "failed"
                          ? "bg-rose-500"
                          : job.state === "succeeded"
                            ? "bg-emerald-500"
                            : "bg-blue-600"
                      }`}
                      style={{
                        width: `${Math.max(job.progress_percent, active ? 4 : 0)}%`,
                      }}
                    />
                  </div>
                  {job.progress_message && (
                    <div className="text-xs text-slate-600">{job.progress_message}</div>
                  )}
                  {job.error_message && job.error_message !== job.progress_message && (
                    <div className="text-xs text-rose-600">{job.error_message}</div>
                  )}
                </div>
                <div className="flex items-center gap-2 shrink-0">
                  <span className="text-[11px] text-slate-400">
                    {active
                      ? `已耗时 ${formatElapsedSec(job.created_at, clockMs)}`
                      : formatDateTime(job.updated_at)}
                  </span>
                  {job.requirement_id ? (
                    <button
                      type="button"
                      onClick={() => onOpenRequirement(job.requirement_id!)}
                      className="rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700"
                    >
                      {active ? "查看实时进度" : "打开需求与用例"}
                    </button>
                  ) : null}
                  {job.state === "failed" && job.source_type !== "resplit" && (
                    <button
                      type="button"
                      onClick={() => onEditAndRetry(job)}
                      className="inline-flex items-center gap-1 rounded-lg border border-blue-200 bg-blue-50 px-3 py-1.5 text-xs font-medium text-blue-700 hover:bg-blue-100"
                    >
                      <RotateCcw className="w-3.5 h-3.5" />
                      编辑并重试
                    </button>
                  )}
                  {!active && job.state === "failed" && (
                    <button
                      type="button"
                      onClick={() => onRequestDeleteJob(job)}
                      className="inline-flex items-center gap-1 rounded-lg border border-rose-200 bg-white px-2.5 py-1.5 text-xs font-medium text-rose-600 hover:bg-rose-50"
                      title="删除失败的任务记录"
                    >
                      <Trash2 className="w-3.5 h-3.5" />
                      删除
                    </button>
                  )}
                </div>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
