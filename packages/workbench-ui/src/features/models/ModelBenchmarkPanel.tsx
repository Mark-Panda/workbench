import { useEffect, useState } from "react";
import { Activity, CheckCircle2, XCircle, X, Loader2 } from "lucide-react";
import { formatDateTime, formatError } from "../../lib/labels";
import type { LlmModelItem, ModelBenchmarkResult } from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";

const CASE_LABELS: Record<string, string> = {
  extract: "信息提取",
  order: "数字排序",
  logic: "逻辑判断",
};

const REASON_LABELS: Record<string, string> = {
  ANSWER_MISMATCH: "答案不匹配",
  EMPTY_OUTPUT: "未返回文本",
  OUTPUT_TOO_LONG: "输出超出长度限制",
  UPSTREAM_TIMEOUT: "模型响应超时",
  UPSTREAM_ERROR: "模型调用失败",
};

interface ModelBenchmarkPanelProps {
  model: LlmModelItem;
  onClose: () => void;
}

export function ModelBenchmarkPanel({ model, onClose }: ModelBenchmarkPanelProps) {
  const adapter = usePlatformAdapter();
  const [result, setResult] = useState<ModelBenchmarkResult | null>(null);
  const [loading, setLoading] = useState(true);
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    setLoading(true);
    setError(null);
    void adapter.models
      .latestBenchmark(model.id)
      .then((data) => {
        if (active) setResult(data);
      })
      .catch((err) => {
        if (active) setError(formatError(err, "读取历史基准评测结果失败"));
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [adapter, model.id]);

  async function handleRun() {
    setRunning(true);
    setError(null);
    try {
      const next = await adapter.models.runBenchmark(model.id);
      setResult(next);
    } catch (err) {
      setError(formatError(err, "运行模型基准评测失败"));
    } finally {
      setRunning(false);
    }
  }

  return (
    <section
      className="rounded-xl border border-blue-200 bg-blue-50/30 p-4 space-y-3 text-xs"
      aria-label="模型基准评测"
    >
      <div className="flex items-center justify-between gap-2">
        <div className="flex items-center gap-2 font-semibold text-slate-900 text-sm">
          <Activity className="w-4 h-4 text-blue-600" />
          <span>{model.name} · ADK-Rust 文本基准评测</span>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            disabled={running}
            onClick={() => void handleRun()}
            className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
          >
            {running ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Activity className="w-3.5 h-3.5" />}
            {running ? "正在评测 3 条样例..." : "立即运行基准评测"}
          </button>
          <button
            type="button"
            onClick={onClose}
            className="rounded-lg p-1 text-slate-500 hover:bg-white"
            title="关闭评测面板"
          >
            <X className="w-4 h-4" />
          </button>
        </div>
      </div>

      <p className="text-slate-600">
        通过官方 <code className="font-mono">adk-rust</code> + <code className="font-mono">ResponseScorer</code> 并行发送 3 条固定合成样例（信息提取 / 数字排序 / 逻辑判断），评估模型精确遵循指令能力、延迟与 Token 消耗。
      </p>

      {error && (
        <div className="rounded-lg border border-rose-200 bg-rose-50 px-3 py-2 text-rose-700">
          {error}
        </div>
      )}

      {loading ? (
        <div className="text-slate-400 py-2">正在加载最近一次评测记录...</div>
      ) : result ? (
        <div className="rounded-lg border border-slate-200 bg-white p-3 space-y-2">
          <div className="flex flex-wrap items-center justify-between gap-2 text-slate-700">
            <span className="font-semibold">
              通过 {result.passed_cases} / {result.total_cases} 题 · 平均延迟 {result.avg_latency_ms} ms
            </span>
            <span className="text-[11px] text-slate-400">
              套件 {result.suite_version} · {formatDateTime(result.created_at)}
            </span>
          </div>
          <div className="grid grid-cols-1 md:grid-cols-3 gap-2">
            {result.cases.map((c) => (
              <div
                key={c.case_id}
                className={`rounded-lg border p-2.5 space-y-1 ${
                  c.passed
                    ? "border-emerald-200 bg-emerald-50/50"
                    : "border-rose-200 bg-rose-50/50"
                }`}
              >
                <div className="flex items-center justify-between">
                  <span className="font-medium text-slate-900">
                    {CASE_LABELS[c.case_id] ?? c.case_id}
                  </span>
                  {c.passed ? (
                    <CheckCircle2 className="w-3.5 h-3.5 text-emerald-600" />
                  ) : (
                    <XCircle className="w-3.5 h-3.5 text-rose-600" />
                  )}
                </div>
                <div className="text-[11px] text-slate-600">
                  {c.passed ? "精确匹配通过" : REASON_LABELS[c.reason_code ?? ""] ?? c.reason_code ?? "未通过"}
                </div>
                <div className="text-[11px] font-mono text-slate-500">
                  {c.latency_ms} ms · {c.total_tokens !== null ? `${c.total_tokens} tokens` : "无 token 统计"}
                </div>
              </div>
            ))}
          </div>
        </div>
      ) : (
        <div className="text-slate-400 py-1">暂无评测记录，点击「立即运行基准评测」开始评估。</div>
      )}
    </section>
  );
}
