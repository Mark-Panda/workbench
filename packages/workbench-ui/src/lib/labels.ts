import type { CodingCliKind, RunStatus } from "./types";

export const codingCliNames: Record<CodingCliKind, string> = {
  claude_code: "Claude Code",
  codex: "Codex",
  gemini_cli: "Gemini CLI",
  open_code: "OpenCode",
};

export function formatRunStatus(status: RunStatus): {
  label: string;
  tone: "neutral" | "blue" | "emerald" | "amber" | "rose";
} {
  switch (status) {
    case "queued":
      return { label: "排队中", tone: "neutral" };
    case "running":
      return { label: "执行中", tone: "blue" };
    case "pausing":
      return { label: "正在暂停", tone: "amber" };
    case "paused_manual":
      return { label: "已暂停", tone: "amber" };
    case "paused_waiting_device":
      return { label: "等待设备", tone: "amber" };
    case "paused_waiting_model":
      return { label: "等待模型", tone: "amber" };
    case "waiting_user":
      return { label: "等待确认", tone: "amber" };
    case "waiting_reconcile":
      return { label: "结果待核对", tone: "amber" };
    case "stopping":
      return { label: "正在停止", tone: "amber" };
    case "completed":
      return { label: "已完成", tone: "emerald" };
    case "failed":
      return { label: "执行失败", tone: "rose" };
    case "cancelled":
      return { label: "已取消", tone: "neutral" };
    case "timed_out":
      return { label: "已超时", tone: "rose" };
  }
}

export function formatReasonCode(reason?: string): string | null {
  if (!reason) {
    return null;
  }
  switch (reason) {
    case "cancel_requested":
      return "已按人工请求取消";
    case "deadline_exceeded":
      return "已达端到端总截止时间";
    case "queue_timeout":
      return "排队等待超时";
    case "device_wait_timeout":
      return "等待执行资源超时";
    case "budget_exhausted":
      return "已达任务预算上限";
    case "authorization_revoked":
      return "运行授权已撤销";
    case "execution_failed":
      return "执行过程发生明确失败";
    default:
      return reason;
  }
}

export function formatSyncState(state: string): {
  label: string;
  tone: "neutral" | "emerald" | "amber" | "rose";
} {
  switch (state) {
    case "succeeded":
      return { label: "已同步", tone: "emerald" };
    case "unknown":
      return { label: "结果待核对", tone: "amber" };
    case "retryable":
      return { label: "待重试", tone: "amber" };
    case "conflict":
      return { label: "存在冲突", tone: "rose" };
    case "failed":
      return { label: "同步失败", tone: "rose" };
    default:
      return { label: "处理中", tone: "neutral" };
  }
}

export function formatGateStatus(status: string): {
  label: string;
  tone: "neutral" | "emerald" | "amber" | "rose";
} {
  switch (status) {
    case "passed":
      return { label: "门禁通过", tone: "emerald" };
    case "blocked":
      return { label: "已阻断", tone: "rose" };
    case "waived":
      return { label: "已豁免", tone: "amber" };
    default:
      return { label: "待评估", tone: "neutral" };
  }
}

export function formatDateTime(iso: string | null | undefined): string {
  if (!iso) {
    return "—";
  }
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) {
    return iso;
  }
  return date.toLocaleString("zh-CN", {
    hour12: false,
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

export function badgeClass(tone: "neutral" | "blue" | "emerald" | "amber" | "rose"): string {
  switch (tone) {
    case "blue":
      return "bg-blue-50 text-blue-700 border-blue-200";
    case "emerald":
      return "bg-emerald-50 text-emerald-700 border-emerald-200";
    case "amber":
      return "bg-amber-50 text-amber-800 border-amber-200";
    case "rose":
      return "bg-rose-50 text-rose-700 border-rose-200";
    case "neutral":
    default:
      return "bg-slate-100 text-slate-700 border-slate-200";
  }
}
