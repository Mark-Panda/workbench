import { useCallback, useEffect, useState } from "react";
import { ShieldAlert, CheckCircle2, RefreshCw, AlertCircle, GitCommitHorizontal } from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import { badgeClass, formatDateTime, formatGateStatus } from "../../lib/labels";
import type { CandidateDetail } from "../../lib/types";

interface DeliveryFeatureProps {
  api: WorkbenchApiClient;
  projectId: string;
}

export function DeliveryFeature({ api, projectId }: DeliveryFeatureProps) {
  const [candidates, setCandidates] = useState<CandidateDetail[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [evaluating, setEvaluating] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [envFilter, setEnvFilter] = useState<string>("all");

  const loadCandidates = useCallback(
    async (signal?: AbortSignal) => {
      setLoading(true);
      setErrorMsg(null);
      try {
        const items = await api.listReleaseCandidates(projectId, signal);
        if (!signal?.aborted) {
          setCandidates(items);
          setSelectedId((prev) =>
            prev && items.some((c) => c.candidate_id === prev)
              ? prev
              : (items[0]?.candidate_id ?? null),
          );
        }
      } catch (err) {
        if (!signal?.aborted) {
          setErrorMsg(
            err instanceof ApiClientError && err.status === 404
              ? "找不到或无权查看当前项目的发布候选"
              : err instanceof Error
                ? err.message
                : "加载发布候选失败",
          );
        }
      } finally {
        if (!signal?.aborted) {
          setLoading(false);
        }
      }
    },
    [api, projectId],
  );

  useEffect(() => {
    const controller = new AbortController();
    setCandidates([]);
    setSelectedId(null);
    void loadCandidates(controller.signal);
    return () => controller.abort();
  }, [loadCandidates]);

  async function handleEvaluate(candidateId: string) {
    setEvaluating(true);
    setErrorMsg(null);
    try {
      await api.evaluateCandidateGate(projectId, candidateId);
      await loadCandidates();
    } catch (err) {
      setErrorMsg(err instanceof ApiClientError ? err.message : "评估发布门禁失败");
    } finally {
      setEvaluating(false);
    }
  }

  const envs = Array.from(new Set(candidates.map((c) => c.environment_version)));
  const filtered =
    envFilter === "all"
      ? candidates
      : candidates.filter((c) => c.environment_version === envFilter);
  const blockedCount = candidates.filter((c) => c.gate_status === "blocked").length;
  const selected = filtered.find((c) => c.candidate_id === selectedId) ?? filtered[0] ?? null;

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-xl font-semibold text-slate-900">交付与质量门禁</h2>
          <p className="text-sm text-slate-500 mt-0.5">
            需要处理：{blockedCount} 项阻断 · 发布候选仅接受可信 CI 流水线登记，门禁结论与实际部署状态严格分离。
          </p>
        </div>
        <div className="flex items-center gap-2">
          <span className="inline-flex items-center gap-1.5 rounded-full border border-amber-200 bg-amber-50 px-3 py-1 text-xs font-medium text-amber-800">
            <AlertCircle className="w-3.5 h-3.5" />
            报告模式 · 未设为 CI 必选阻断
          </span>
          <button
            type="button"
            onClick={() => void loadCandidates()}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-sm text-slate-700 hover:bg-slate-50"
          >
            <RefreshCw className="w-4 h-4" />
            刷新
          </button>
        </div>
      </div>

      {errorMsg && (
        <div
          role="alert"
          className="rounded-lg border border-rose-200 bg-rose-50 px-4 py-3 text-sm text-rose-700"
        >
          {errorMsg}
        </div>
      )}

      <div className="flex items-center gap-2">
        <span className="text-xs text-slate-500">目标环境筛选：</span>
        <button
          type="button"
          onClick={() => setEnvFilter("all")}
          className={`rounded-md px-2.5 py-1 text-xs font-medium ${
            envFilter === "all"
              ? "bg-slate-900 text-white"
              : "bg-white border border-slate-200 text-slate-600 hover:bg-slate-50"
          }`}
        >
          全部 ({candidates.length})
        </button>
        {envs.map((env) => (
          <button
            key={env}
            type="button"
            onClick={() => setEnvFilter(env)}
            className={`rounded-md px-2.5 py-1 text-xs font-medium ${
              envFilter === env
                ? "bg-slate-900 text-white"
                : "bg-white border border-slate-200 text-slate-600 hover:bg-slate-50"
            }`}
          >
            {env}
          </button>
        ))}
      </div>

      {loading ? (
        <div className="rounded-xl border border-slate-200 bg-white p-8 text-center text-sm text-slate-500">
          正在加载发布候选...
        </div>
      ) : filtered.length === 0 ? (
        <div className="rounded-xl border border-dashed border-slate-300 bg-white p-10 text-center space-y-2">
          <p className="text-sm font-medium text-slate-700">当前项目暂无发布候选</p>
          <p className="text-xs text-slate-500">
            请由已授权的 GitLab CI 流水线调用候选登记接口提交实际提交与制品摘要，页面不提供手工伪造制品放行入口。
          </p>
        </div>
      ) : (
        <div className="grid grid-cols-1 lg:grid-cols-12 gap-6">
          <div className="lg:col-span-5 rounded-xl border border-slate-200 bg-white overflow-hidden">
            <div className="px-4 py-3 border-b border-slate-100 text-xs font-semibold text-slate-600">
              发布候选清单
            </div>
            <div className="divide-y divide-slate-100">
              {filtered.map((rc) => {
                const gate = formatGateStatus(rc.gate_status);
                const isSelected = selected?.candidate_id === rc.candidate_id;
                return (
                  <button
                    key={rc.candidate_id}
                    type="button"
                    onClick={() => setSelectedId(rc.candidate_id)}
                    className={`w-full text-left px-4 py-3.5 transition ${
                      isSelected ? "bg-blue-50/70" : "hover:bg-slate-50"
                    }`}
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="inline-flex items-center gap-1.5 text-sm font-medium text-slate-900 font-mono">
                        <GitCommitHorizontal className="w-4 h-4 text-slate-400" />
                        {rc.commit_sha.slice(0, 12)}
                      </span>
                      <span
                        className={`inline-flex rounded-full border px-2 py-0.5 text-xs font-medium ${badgeClass(gate.tone)}`}
                      >
                        {gate.label}
                      </span>
                    </div>
                    <div className="mt-1.5 flex items-center justify-between text-xs text-slate-500">
                      <span>
                        环境：{rc.environment_version} · 必测 {rc.required_passed_count}/
                        {rc.required_total_count}
                      </span>
                      <span>{rc.deployment_status === "deployed" ? "已部署" : "未部署"}</span>
                    </div>
                  </button>
                );
              })}
            </div>
          </div>

          {selected && (
            <div className="lg:col-span-7 rounded-xl border border-slate-200 bg-white p-6 space-y-5">
              <div className="flex flex-wrap items-start justify-between gap-3 border-b border-slate-100 pb-4">
                <div>
                  <div className="flex items-center gap-2 flex-wrap">
                    <h3 className="text-base font-semibold text-slate-900">
                      候选 {selected.candidate_id}
                    </h3>
                    <span
                      className={`inline-flex items-center gap-1 rounded-full border px-2.5 py-0.5 text-xs font-medium ${badgeClass(
                        formatGateStatus(selected.gate_status).tone,
                      )}`}
                    >
                      {selected.gate_status === "passed" ? (
                        <CheckCircle2 className="w-3.5 h-3.5" />
                      ) : (
                        <ShieldAlert className="w-3.5 h-3.5" />
                      )}
                      {formatGateStatus(selected.gate_status).label}
                    </span>
                    <span className="inline-flex rounded-full border border-slate-200 bg-slate-50 px-2.5 py-0.5 text-xs text-slate-700">
                      部署状态：{selected.deployment_status === "deployed" ? "已部署" : "未部署（报告不冒充部署）"}
                    </span>
                  </div>
                  <p className="text-xs text-slate-500 mt-1.5">
                    仓库：{selected.repo_id} · 流水线：{selected.pipeline_id} · 创建于{" "}
                    {formatDateTime(selected.created_at)}
                  </p>
                </div>

                <button
                  type="button"
                  disabled={evaluating}
                  onClick={() => void handleEvaluate(selected.candidate_id)}
                  className="rounded-lg bg-blue-600 px-3.5 py-2 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
                >
                  {evaluating ? "正在复核..." : "重新评估门禁"}
                </button>
              </div>

              {selected.blocking_reasons.length > 0 ? (
                <div className="rounded-lg border border-rose-200 bg-rose-50 p-4 space-y-2">
                  <p className="text-xs font-semibold text-rose-800">
                    阻塞原因（共 {selected.blocking_reasons.length} 项）
                  </p>
                  <ul className="list-disc list-inside space-y-1 text-xs text-rose-700">
                    {selected.blocking_reasons.map((reason, idx) => (
                      <li key={idx} className="break-all">
                        {reason}
                      </li>
                    ))}
                  </ul>
                </div>
              ) : (
                <div className="rounded-lg border border-emerald-200 bg-emerald-50 p-4 text-xs text-emerald-800">
                  当前候选全部必测项已具备匹配制品摘要与环境指纹的合格证据。
                  {selected.gate_mode === "report_only"
                    ? "当前处于报告模式，实际发布仍由原 CI/CD 流水线执行并单独回传部署事件。"
                    : ""}
                </div>
              )}

              <dl className="grid grid-cols-1 sm:grid-cols-2 gap-4 text-xs">
                <div className="rounded-lg border border-slate-100 bg-slate-50 p-3">
                  <dt className="text-slate-500">制品摘要 (Immutable Digest)</dt>
                  <dd className="font-mono text-slate-800 break-all mt-1">
                    {selected.artifact_digest}
                  </dd>
                </div>
                <div className="rounded-lg border border-slate-100 bg-slate-50 p-3">
                  <dt className="text-slate-500">目标环境与策略</dt>
                  <dd className="text-slate-800 mt-1">
                    {selected.environment_version} · 策略 {selected.policy_version} · 模式{" "}
                    {selected.gate_mode === "report_only" ? "报告模式" : "门禁拦截"}
                  </dd>
                </div>
                <div className="rounded-lg border border-slate-100 bg-slate-50 p-3">
                  <dt className="text-slate-500">关联需求基线</dt>
                  <dd className="text-slate-800 mt-1">
                    {selected.baseline_id}（
                    {selected.baseline_status === "approved"
                      ? "生效中"
                      : selected.baseline_status === "withdrawn"
                        ? "已撤回"
                        : selected.baseline_status}
                    ）
                  </dd>
                </div>
                <div className="rounded-lg border border-slate-100 bg-slate-50 p-3">
                  <dt className="text-slate-500">必测覆盖进度</dt>
                  <dd className="text-slate-800 mt-1">
                    {selected.required_passed_count} / {selected.required_total_count} 项合格（评估序号 #
                    {selected.evaluation_seq}）
                  </dd>
                </div>
              </dl>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
