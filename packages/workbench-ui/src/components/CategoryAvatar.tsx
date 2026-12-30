import {
  FileText,
  Database,
  FlaskConical,
  Smartphone,
  Code2,
  Wrench,
  Sparkles,
} from "lucide-react";

const CATEGORY_STYLES: Record<
  string,
  { bg: string; text: string; ring: string; Icon: typeof Sparkles }
> = {
  prd: {
    bg: "bg-violet-50",
    text: "text-violet-600",
    ring: "border-violet-200",
    Icon: FileText,
  },
  data_prep: {
    bg: "bg-cyan-50",
    text: "text-cyan-700",
    ring: "border-cyan-200",
    Icon: Database,
  },
  test: {
    bg: "bg-emerald-50",
    text: "text-emerald-600",
    ring: "border-emerald-200",
    Icon: FlaskConical,
  },
  device: {
    bg: "bg-amber-50",
    text: "text-amber-600",
    ring: "border-amber-200",
    Icon: Smartphone,
  },
  dev: {
    bg: "bg-sky-50",
    text: "text-sky-600",
    ring: "border-sky-200",
    Icon: Code2,
  },
  ops: {
    bg: "bg-rose-50",
    text: "text-rose-600",
    ring: "border-rose-200",
    Icon: Wrench,
  },
  general: {
    bg: "bg-blue-50",
    text: "text-blue-600",
    ring: "border-blue-200",
    Icon: Sparkles,
  },
};

export function CategoryAvatar({
  category,
  size = "md",
}: {
  category: string;
  size?: "sm" | "md";
}) {
  const style = CATEGORY_STYLES[category] ?? CATEGORY_STYLES.general;
  const Icon = style.Icon;
  const dims = size === "sm" ? "w-6 h-6 rounded-md" : "w-8 h-8 rounded-lg";
  const iconDims = size === "sm" ? "w-3.5 h-3.5" : "w-4 h-4";
  return (
    <span
      className={`inline-flex shrink-0 items-center justify-center border ${dims} ${style.bg} ${style.text} ${style.ring}`}
    >
      <Icon className={iconDims} />
    </span>
  );
}
