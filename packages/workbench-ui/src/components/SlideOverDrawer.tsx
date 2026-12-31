import { useEffect, useRef, type ReactNode } from "react";
import { X } from "lucide-react";

interface SlideOverDrawerProps {
  open: boolean;
  title: ReactNode;
  subtitle?: ReactNode;
  widthClass?: string;
  onClose: () => void;
  footer?: ReactNode;
  children: ReactNode;
}

/**
 * 统一右侧滑出抽屉（固定顶栏 + 可滚动主体 + 粘性底栏），支持 Esc 关闭与焦点恢复。
 */
export function SlideOverDrawer({
  open,
  title,
  subtitle,
  widthClass = "max-w-2xl",
  onClose,
  footer,
  children,
}: SlideOverDrawerProps) {
  const prevFocusRef = useRef<HTMLElement | null>(null);

  useEffect(() => {
    if (open) {
      if (!prevFocusRef.current && document.activeElement instanceof HTMLElement) {
        prevFocusRef.current = document.activeElement;
      }
      const onKeyDown = (e: KeyboardEvent) => {
        if (e.key === "Escape") {
          e.stopPropagation();
          onClose();
        }
      };
      window.addEventListener("keydown", onKeyDown);
      return () => window.removeEventListener("keydown", onKeyDown);
    }
    const prev = prevFocusRef.current;
    prevFocusRef.current = null;
    if (prev && document.contains(prev)) {
      prev.focus();
    }
    return undefined;
  }, [open, onClose]);

  if (!open) return null;

  return (
    <div
      className="fixed inset-0 z-50 flex justify-end bg-slate-900/40 backdrop-blur-[1px]"
      role="dialog"
      aria-modal="true"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        className={`w-full ${widthClass} bg-white h-full shadow-2xl border-l border-slate-200 flex flex-col overflow-hidden`}
      >
        <div className="shrink-0 px-5 py-4 border-b border-slate-200/90 bg-slate-50/70 flex items-start justify-between gap-3">
          <div className="min-w-0 space-y-0.5">
            <h3 className="text-base font-semibold text-slate-900 flex items-center gap-2">
              {title}
            </h3>
            {subtitle && <div className="text-xs text-slate-500">{subtitle}</div>}
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭抽屉"
            className="rounded-lg p-1.5 text-slate-400 hover:bg-slate-200/70 hover:text-slate-700 transition shrink-0"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <div className="flex-1 min-h-0 overflow-y-auto px-5 py-4">{children}</div>

        {footer && (
          <div className="shrink-0 px-5 py-3.5 border-t border-slate-200/90 bg-slate-50/80 flex items-center justify-end gap-2">
            {footer}
          </div>
        )}
      </div>
    </div>
  );
}
