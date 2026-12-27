import { useEffect, useRef, useState } from "react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import type { LlmModelSummary, ModelBenchmarkResult } from "../../lib/types";

const caseLabels: Record<string, string> = { extract: "信息提取", order: "数字排序", logic: "逻辑判断" };
const reasonLabels: Record<string, string> = {
  ANSWER_MISMATCH: "答案不匹配",
  EMPTY_OUTPUT: "未返回文本",
  OUTPUT_TOO_LONG: "输出超出长度限制",
  UPSTREAM_TIMEOUT: "模型响应超时",
  UPSTREAM_ERROR: "模型调用失败",
};

interface Props {
  api: WorkbenchApiClient;
  tenantId: string;
  projectId: string;
  model: LlmModelSummary;
  onClose: () => void;
}

export function ModelBenchmarkPanel({ api, tenantId, projectId, model, onClose }: Props) {
  const [result, setResult] = useState<ModelBenchmarkResult | null>(null);
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const active = useRef<AbortController | null>(null);

  useEffect(() => {
    const request = new AbortController();
    active.current = request;
    void api.modelBenchmark(tenantId, projectId, model.id, "GET", request.signal)
      .then((data) => { if (!request.signal.aborted) setResult(data); })
      .catch((cause) => { if (!request.signal.aborted) setError(cause instanceof ApiClientError ? cause.message : "无法读取基准评测结果"); })
      .finally(() => {
        if (!request.signal.aborted) { active.current = null; setBusy(false); }
      });
    return () => { active.current?.abort(); active.current = null; };
  }, [api, tenantId, projectId, model.id]);

  async function runBenchmark() {
    if (active.current) return;
    const request = new AbortController();
    active.current = request;
    setBusy(true);
    setError(null);
    try {
      const data = await api.modelBenchmark(tenantId, projectId, model.id, "POST", request.signal);
      if (!request.signal.aborted) setResult(data);
    } catch (cause) {
      if (!request.signal.aborted) setError(cause instanceof ApiClientError ? cause.message : "无法运行基准评测");
    } finally {
      if (!request.signal.aborted) { active.current = null; setBusy(false); }
    }
  }

  return (
    <section className="space-y-2 rounded-xl border border-slate-200 bg-white p-4 text-sm" aria-label="模型文本基准评测">
      <div className="flex items-center justify-between gap-2">
        <h3 className="font-semibold">{model.display_name} · 文本基准评测</h3>
        <button type="button" className="rounded border px-2 py-1" onClick={onClose}>关闭</button>
      </div>
      <p className="text-slate-600">向模型发送 3 条固定合成样例，只保留评分、耗时和可用的 Token 计数。结果仅本人可见，不参与发布门禁。</p>
      <button className="rounded border px-3 py-1 disabled:opacity-50" type="button" disabled={busy} onClick={() => void runBenchmark()}>
        {busy ? "处理中…" : "运行基准评测"}
      </button>
      {error && <p role="alert" className="text-red-700">{error}</p>}
      {result && (
        <div role="status" className="space-y-1">
          <p>通过 {result.passed_cases}/{result.cases.length} · {result.suite_version} · 模型配置 v{result.config_version}
            {result.config_version !== model.config_version && "（旧配置）"}</p>
          <ul className="list-disc pl-5">
            {result.cases.map((entry) => (
              <li key={entry.case_id}>
                {caseLabels[entry.case_id] ?? entry.case_id}：{entry.passed ? "通过" : reasonLabels[entry.reason_code ?? ""] ?? "未通过"}
                {" · "}{entry.latency_ms} ms{" · "}{entry.total_tokens === null ? "上游未返回 Token" : `${entry.total_tokens} Token`}
              </li>
            ))}
          </ul>
        </div>
      )}
    </section>
  );
}
