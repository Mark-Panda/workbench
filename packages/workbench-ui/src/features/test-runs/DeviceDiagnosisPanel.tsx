import { useEffect, useRef, useState } from "react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import type { DeviceFailureDiagnosis } from "../../lib/types";

type Props = { api: WorkbenchApiClient; projectId: string; runId: string };

export function DeviceDiagnosisPanel({ api, projectId, runId }: Props) {
  const active = useRef<AbortController | null>(null);
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<DeviceFailureDiagnosis | null>(null);
  const [problem, setProblem] = useState<string | null>(null);

  useEffect(() => () => active.current?.abort(), []);

  async function diagnose() {
    if (active.current) return;
    const request = new AbortController();
    active.current = request;
    setBusy(true);
    setProblem(null);
    setResult(null);
    try {
      const diagnosis = await api.diagnoseDeviceFailure(projectId, runId, request.signal);
      if (!request.signal.aborted) setResult(diagnosis);
    } catch (error) {
      if (!request.signal.aborted) {
        setProblem(error instanceof ApiClientError ? error.message : "会诊失败，请稍后重试。");
      }
    } finally {
      active.current = null;
      if (!request.signal.aborted) setBusy(false);
    }
  }

  return (
    <section className="space-y-2 rounded-xl border border-slate-200 bg-white p-4 text-xs" aria-label="失败会诊">
      <button type="button" className="rounded-md border px-3 py-1 disabled:opacity-50" onClick={() => void diagnose()} disabled={busy}>
        {busy ? "云端会诊中…" : "发起三路失败会诊"}
      </button>
      <p className="text-slate-600">基于脱敏回执、界面指标和可见历史记忆给出建议，不重新操作设备，也不改写测试结论。</p>
      {problem && <p role="alert" className="text-red-700">{problem}</p>}
      {result && (
        <dl aria-live="polite" className="space-y-2">
          {result.branches.map(({ specialist, focus, findings }) => (
            <div key={specialist}>
              <dt className="font-medium">{focus}</dt>
              <dd className="whitespace-pre-wrap">{findings}</dd>
            </div>
          ))}
        </dl>
      )}
    </section>
  );
}
