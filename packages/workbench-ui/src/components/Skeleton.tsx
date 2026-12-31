export function CardSkeletonList({ count = 3 }: { count?: number }) {
  return (
    <div className="space-y-3" aria-busy="true" aria-label="加载中">
      {Array.from({ length: count }).map((_, idx) => (
        <div
          key={idx}
          className="rounded-xl border border-slate-200/80 bg-white p-4 space-y-2.5 animate-pulse"
        >
          <div className="flex items-center justify-between gap-3">
            <div className="h-4 w-1/3 rounded bg-slate-200/80" />
            <div className="h-4 w-16 rounded-full bg-slate-100" />
          </div>
          <div className="h-3 w-2/3 rounded bg-slate-100" />
          <div className="flex items-center gap-2 pt-1">
            <div className="h-5 w-20 rounded bg-slate-100" />
            <div className="h-5 w-24 rounded bg-slate-100" />
          </div>
        </div>
      ))}
    </div>
  );
}
