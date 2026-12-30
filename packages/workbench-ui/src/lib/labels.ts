import type { CodingCliKind } from "./types";

export const codingCliNames: Record<CodingCliKind, string> = {
  claude_code: "Claude Code",
  codex: "Codex",
  gemini_cli: "Gemini CLI",
  open_code: "OpenCode",
};

export const agentCategoryLabels: Record<string, string> = {
  prd: "需求拆分",
  data_prep: "测试数据构造",
  test: "自动化测试",
  device: "设备管理",
  dev: "代码研发",
  ops: "运维诊断",
  general: "通用助手",
};

export const providerLabels: Record<string, string> = {
  openai_compatible: "OpenAI 兼容",
  deepseek: "DeepSeek",
  anthropic: "Anthropic (Claude)",
  gemini: "Google Gemini",
  ollama: "本地 Ollama",
  openrouter: "OpenRouter",
  typesafe_jev: "TypeSafe Jev (决策)",
};

export const modelCapabilityLabels: Record<string, string> = {
  chat: "对话",
  vision: "视觉",
  realtime: "实时多模态",
  code: "代码",
  embedding: "向量",
  decision: "决策",
};

export function formatExecutionMode(mode: string): {
  label: string;
  shortLabel: string;
  tone: "blue" | "emerald" | "neutral";
} {
  if (mode === "realtime_stream") {
    return {
      label: "Skydive 混合实时流 + 控件树",
      shortLabel: "Skydive 实时流",
      tone: "blue",
    };
  }
  if (mode === "web_playwright") {
    return {
      label: "Playwright Web 回归",
      shortLabel: "Playwright",
      tone: "emerald",
    };
  }
  return {
    label: "屏幕截图 + 原生控件树",
    shortLabel: "屏幕截图",
    tone: "neutral",
  };
}

export const platformLabels: Record<string, string> = {
  web: "Web 浏览器",
  android: "Android 真机",
  harmony: "HarmonyOS 真机",
  ios: "iOS 真机",
  desktop_macos: "macOS 宿主机",
  desktop_windows: "Windows 宿主机",
  desktop_linux: "Linux 宿主机",
};

export function formatRunStatus(status: string): {
  label: string;
  tone: "neutral" | "blue" | "emerald" | "amber" | "rose";
} {
  switch (status) {
    case "running":
      return { label: "执行中", tone: "blue" };
    case "passed":
      return { label: "通过", tone: "emerald" };
    case "failed":
      return { label: "未通过", tone: "rose" };
    case "cancelled":
      return { label: "已取消", tone: "amber" };
    case "circuit_broken":
      return { label: "防循环熔断", tone: "rose" };
    default:
      return { label: status || "未知", tone: "neutral" };
  }
}

export function formatFeishuConnState(state: string): {
  label: string;
  tone: "neutral" | "blue" | "emerald" | "amber" | "rose";
} {
  switch (state) {
    case "connected":
      return { label: "长连接在线", tone: "emerald" };
    case "connecting":
      return { label: "连接中...", tone: "blue" };
    case "error":
      return { label: "连接异常", tone: "rose" };
    default:
      return { label: "未连接", tone: "neutral" };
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

export function formatError(err: unknown, fallback: string): string {
  if (typeof err === "string" && err.trim()) {
    return err;
  }
  if (err instanceof Error && err.message.trim()) {
    return err.message;
  }
  return fallback;
}
