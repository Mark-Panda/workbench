import { useEffect, useRef, useState, type FormEvent } from "react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import type { AgentCheckpointPreview, AgentRunTraceDetail, AgentTraceEvaluation } from "../../lib/types";

type Props = {
  api: WorkbenchApiClient;
  projectId: string;
  detail: AgentRunTraceDetail;
  canEvaluate: boolean;
};

const percentage = (value: number) => `${Math.round(value * 100)}%`;

export function AgentRunReviewTools({ api, projectId, detail, canEvaluate }: Props) {
  const [preview, setPreview] = useState<AgentCheckpointPreview | null>(null);
  const [recent, setRecent] = useState<AgentTraceEvaluation[]>([]);
  const [expected, setExpected] = useState("");
  const [toolNames, setToolNames] = useState("");
  const [checkTools, setCheckTools] = useState(false);
  const [threshold, setThreshold] = useState("80");
  const [problem, setProblem] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const request = useRef<AbortController | null>(null);
  const results = [...recent, ...(detail.evaluations ?? []).filter((item) =>
    !recent.some((local) => local.id === item.id),
  )].slice(0, 10);

  useEffect(() => () => request.current?.abort(), []);

  async function run<T>(load: (signal: AbortSignal) => Promise<T>, apply: (data: T) => void) {
    if (request.current) return;
    const controller = new AbortController();
    request.current = controller;
    setBusy(true);
    setProblem(null);
    try {
      const result = await load(controller.signal);
      if (!controller.signal.aborted) apply(result);
    } catch (error) {
      if (!controller.signal.aborted) {
        setProblem(error instanceof ApiClientError ? error.message : "操作失败，请重试。");
      }
    } finally {
      request.current = null;
      if (!controller.signal.aborted) setBusy(false);
    }
  }

  function evaluate(event: FormEvent) {
    event.preventDefault();
    if (!expected.trim() || !threshold.trim()) return;
    void run(
      (signal) => api.evaluateAgentTrace(projectId, detail.run.id, {
        expected_response: expected.trim(),
        ...(checkTools ? { expected_tools: toolNames.split("\n").map((name) => name.trim()).filter(Boolean) } : {}),
        threshold: Number(threshold) / 100,
      }, signal),
      (result) => setRecent((items) => [result, ...items]),
    );
  }

  const checkpoints = detail.checkpoints ?? [];
  if (!checkpoints.length && !canEvaluate) return null;

  return (
    <details className="space-y-3 rounded-xl border border-slate-200 bg-white p-4 text-sm">
      <summary className="cursor-pointer font-semibold text-slate-900">检查点与运行复盘</summary>
      {problem && <p role="alert" className="text-red-700">{problem}</p>}
      {checkpoints.length > 0 && (
        <section className="space-y-2" aria-label="历史检查点">
          <p className="text-slate-600">预览只恢复检查点摘要，不重新调用模型、MCP 或设备。</p>
          <ul className="flex flex-wrap gap-2">
            {checkpoints.map((checkpoint) => (
              <li key={checkpoint.step_index}>
                <button
                  type="button"
                  disabled={busy}
                  className="rounded-md border px-2 py-1 disabled:opacity-50"
                  onClick={() => {
                    setPreview(null);
                    void run(
                      (signal) => api.previewAgentCheckpoint(projectId, detail.run.id, checkpoint.step_index, signal),
                      setPreview,
                    );
                  }}
                >
                  预览第 {checkpoint.step_index} 步
                </button>
              </li>
            ))}
          </ul>
          {preview && <p role="status">第 {preview.from_step} 步 · 检查点记录的事件数 {preview.recorded_events_count} · 状态摘要 {preview.state_digest}</p>}
        </section>
      )}
      {canEvaluate && (
        <form className="space-y-2" onSubmit={evaluate}>
          <p className="text-slate-600">对已保存的回答和成功执行的 MCP 工具序列离线评分，结果仅自己可见，不作为发布门禁。</p>
          <label className="block">
            期望回答
            <textarea required maxLength={8192} className="mt-1 block w-full rounded-md border p-2" value={expected} onChange={(event) => setExpected(event.target.value)} />
          </label>
          <label className="block">
            回答通过阈值（%）
            <input required type="number" min={0} max={100} className="ml-2 w-20 rounded-md border p-1" value={threshold} onChange={(event) => setThreshold(event.target.value)} />
          </label>
          <label className="flex items-center gap-2">
            <input type="checkbox" checked={checkTools} onChange={(event) => setCheckTools(event.target.checked)} />
            核对 MCP 工具顺序
          </label>
          {checkTools && (
            <label className="block">
              每行一个工具方法名；留空表示预期无成功调用
              <textarea className="mt-1 block w-full rounded-md border p-2" value={toolNames} onChange={(event) => setToolNames(event.target.value)} />
            </label>
          )}
          <button type="submit" disabled={busy} className="rounded-md border px-3 py-1 disabled:opacity-50">记录评测结果</button>
        </form>
      )}
      {results.length > 0 && (
        <ul className="space-y-1" aria-label="最近评测结果" aria-live="polite">
          {results.map(({ id, score }) => (
            <li key={id}>
              {score.passed ? "通过" : "未通过"} · 回答相似度 {percentage(score.response_score)}（阈值 {percentage(score.threshold)}）
              {score.tool_trajectory_score !== null && ` · 工具顺序匹配 ${percentage(score.tool_trajectory_score)}`}
            </li>
          ))}
        </ul>
      )}
    </details>
  );
}
