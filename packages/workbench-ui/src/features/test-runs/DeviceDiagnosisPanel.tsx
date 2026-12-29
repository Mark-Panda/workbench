import { useState } from "react";
import { Stethoscope, Loader2, Sparkles } from "lucide-react";
import { formatDateTime, formatError } from "../../lib/labels";
import type { DeviceFailureDiagnosis } from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";

interface DeviceDiagnosisPanelProps {
  runId: string;
}

export function DeviceDiagnosisPanel({ runId }: DeviceDiagnosisPanelProps) {
  const adapter = usePlatformAdapter();
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<DeviceFailureDiagnosis | null>(null);
  const [error, setError] = useState<string | null>(null);

  async function handleDiagnose() {
    setBusy(true);
    setError(null);
    try {
      const data = await adapter.testRuns.diagnoseFailure(runId);
      setResult(data);
    } catch (err) {
      setError(formatError(err, "三路失败会诊执行失败"));
    } finally {
      setBusy(false);
    }
  }

  return (
    <section
      className="rounded-xl border border-amber-200 bg-amber-50/40 p-4 space-y-3 text-xs"
      aria-label="失败三路会诊"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2 font-semibold text-slate-900 text-sm">
          <Stethoscope className="w-4 h-4 text-amber-600" />
          <span>失败三路并行会诊（ADK-Rust 专家分析）</span>
        </div>
        <button
          type="button"
          disabled={busy}
          onClick={() => void handleDiagnose()}
          className="inline-flex items-center gap-1.5 rounded-lg bg-amber-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-amber-700 disabled:opacity-50"
        >
          {busy ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Sparkles className="w-3.5 h-3.5" />}
          {busy ? "三路专家并发会诊中..." : result ? "重新发起三路会诊" : "发起三路失败会诊"}
        </button>
      </div>
      <p className="text-slate-600">
        并发从「控件定位与视觉变化」「操作时序与状态流转」「环境连通性与断言口径」三个视角分析脱敏执行轨迹，不会重新操作设备，也不改写原测试结论。
      </p>

      {error && (
        <div role="alert" className="rounded-lg border border-rose-200 bg-rose-50 px-3 py-2 text-rose-700">
          {error}
        </div>
      )}

      {result && (
        <div className="space-y-2.5">
          <div className="text-[11px] text-slate-500">
            会诊时间：{formatDateTime(result.generated_at)}
            {result.model_name ? ` · 模型：${result.model_name}` : " · 离线规则诊断"}
          </div>
          <div className="grid grid-cols-1 md:grid-cols-3 gap-2.5">
            {result.branches.map((branch) => (
              <div
                key={branch.specialist}
                className="rounded-lg border border-slate-200 bg-white p-3 space-y-1.5"
              >
                <div className="font-semibold text-slate-900">{branch.focus}</div>
                <div className="text-slate-700 whitespace-pre-wrap leading-relaxed">
                  {branch.findings}
                </div>
              </div>
            ))}
          </div>
        </div>
      )}
    </section>
  );
}
