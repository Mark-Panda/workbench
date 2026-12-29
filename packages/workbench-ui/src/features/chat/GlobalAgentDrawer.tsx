import { useEffect, useState } from "react";
import { Sparkles, X, Maximize2, Minimize2, ExternalLink } from "lucide-react";
import type { AgentItem, FeishuBotItem, NavSection } from "../../lib/types";
import { AgentChatPanel } from "./AgentChatPanel";

interface GlobalAgentDrawerProps {
  open: boolean;
  onClose: () => void;
  agents: AgentItem[];
  feishuBots: FeishuBotItem[];
  selectedAgentId: string | null;
  onSelectAgent: (agentId: string) => void;
  onNavigate: (section: NavSection) => void;
}

export function GlobalAgentDrawer({
  open,
  onClose,
  agents,
  feishuBots,
  selectedAgentId,
  onSelectAgent,
  onNavigate,
}: GlobalAgentDrawerProps) {
  const [wide, setWide] = useState(false);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        // 如果抽屉内打开了灯箱或二次确认弹窗，仅关闭顶层弹窗，不连带关闭抽屉
        if (document.querySelectorAll('[role="dialog"]').length > 1) {
          return;
        }
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, onClose]);

  if (!open) {
    return null;
  }

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label="全局 Agent 对话框"
      className="fixed inset-0 z-50 flex justify-end bg-slate-900/30 backdrop-blur-[1px]"
      onClick={onClose}
    >
      <div
        className={`animate-drawer-in w-full h-full bg-slate-50 shadow-2xl border-l border-slate-200 flex flex-col transition-[max-width] duration-200 ${
          wide ? "max-w-4xl" : "max-w-2xl"
        }`}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="px-4 py-3 bg-white border-b border-slate-200 flex items-center justify-between gap-2">
          <div className="flex items-center gap-2.5 min-w-0">
            <div className="w-8 h-8 rounded-xl bg-blue-600 text-white flex items-center justify-center shrink-0">
              <Sparkles className="w-4 h-4" />
            </div>
            <div className="min-w-0">
              <h2 className="text-sm font-semibold text-slate-900">全局 Agent 对话框</h2>
              <p className="text-[11px] text-slate-500 truncate">
                直接切换不同功能 Agent，历史按 Agent 隔离并与绑定的飞书机器人实时同步
              </p>
            </div>
          </div>

          <div className="flex items-center gap-1 shrink-0">
            <button
              type="button"
              onClick={() => {
                onNavigate("chat");
                onClose();
              }}
              title="在主视图全屏打开"
              className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2 py-1 text-[11px] text-slate-600 hover:bg-slate-50 hover:text-slate-900"
            >
              <ExternalLink className="w-3 h-3" />
              全屏页
            </button>
            <button
              type="button"
              onClick={() => setWide((v) => !v)}
              title={wide ? "切换标准宽度" : "切换宽屏模式"}
              className="rounded-lg p-1.5 text-slate-500 hover:bg-slate-100 hover:text-slate-800"
            >
              {wide ? <Minimize2 className="w-4 h-4" /> : <Maximize2 className="w-4 h-4" />}
            </button>
            <button
              type="button"
              onClick={onClose}
              aria-label="关闭全局对话框"
              className="rounded-lg p-1.5 text-slate-500 hover:bg-slate-100 hover:text-slate-800"
            >
              <X className="w-4 h-4" />
            </button>
          </div>
        </div>

        <div className="flex-1 min-h-0 p-3">
          <AgentChatPanel
            agents={agents}
            feishuBots={feishuBots}
            selectedAgentId={selectedAgentId}
            onSelectAgent={onSelectAgent}
            onNavigate={(sec) => {
              onNavigate(sec);
              onClose();
            }}
            compact
          />
        </div>
      </div>
    </div>
  );
}
