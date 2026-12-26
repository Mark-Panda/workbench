import { useCallback, useEffect, useState } from "react";
import {
  LayoutDashboard,
  RefreshCw,
  FlaskConical,
  FileText,
  ShieldCheck,
  Smartphone,
  Sparkles,
  Inbox,
  ArrowRight,
  BookOpen,
  Plug,
} from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import type { ProjectOverview } from "../../lib/types";

interface OverviewFeatureProps {
  api: WorkbenchApiClient;
  projectId: string;
  projectName: string;
  onNavigate: (section: string) => void;
}

export function OverviewFeature({
  api,
  projectId,
  projectName,
  onNavigate,
}: OverviewFeatureProps) {
  const [overview, setOverview] = useState<ProjectOverview | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const loadOverview = useCallback(
    async (signal?: AbortSignal) => {
      setLoading(true);
      setError(null);
      try {
        const data = await api.getProjectOverview(projectId, signal);
        if (!signal?.aborted) {
          setOverview(data);
        }
      } catch (err) {
        if (!signal?.aborted) {
          setError(err instanceof ApiClientError ? err.message : "加载工作台概览失败");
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
    setOverview(null);
    void loadOverview(controller.signal);
    return () => controller.abort();
  }, [loadOverview]);

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div>
          <h2 className="text-xl font-semibold text-slate-900 flex items-center gap-2">
            <LayoutDashboard className="w-5 h-5 text-blue-600" />
            工作台概览 · {projectName}
          </h2>
          <p className="text-sm text-slate-500 mt-1">
            聚合当前项目下您有权访问的测试运行、需求基线、发布门禁、受控设备与云端 AI 能力实时状态。
          </p>
        </div>
        <button
          type="button"
          onClick={() => void loadOverview()}
          disabled={loading}
          className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-2 text-xs font-medium text-slate-700 hover:bg-slate-50"
        >
          <RefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
          刷新统计
        </button>
      </div>

      {error && (
        <div className="rounded-lg border border-rose-200 bg-rose-50 px-4 py-3 text-xs text-rose-800">
          {error}
        </div>
      )}

      {loading && !overview ? (
        <div className="rounded-xl border border-slate-200 bg-white p-10 text-center text-xs text-slate-500">
          正在汇总您的项目实时视图...
        </div>
      ) : overview ? (
        <>
          <div className="grid grid-cols-1 sm:grid-cols-2 xl:grid-cols-3 gap-4">
            {/* 测试运行 */}
            <div className="rounded-xl border border-slate-200 bg-white p-5 flex flex-col justify-between gap-4">
              <div className="flex items-start justify-between">
                <div>
                  <div className="text-xs font-medium text-slate-500">测试运行</div>
                  <div className="mt-1 flex items-baseline gap-2">
                    <span className="text-2xl font-semibold text-slate-900">
                      {overview.active_runs}
                    </span>
                    <span className="text-xs text-slate-500">
                      活跃中 · {overview.completed_runs} 已完成
                    </span>
                  </div>
                </div>
                <div className="w-9 h-9 rounded-lg bg-blue-50 text-blue-600 flex items-center justify-center">
                  <FlaskConical className="w-4 h-4" />
                </div>
              </div>
              <button
                type="button"
                onClick={() => onNavigate("test-runs")}
                className="inline-flex items-center gap-1 text-xs font-medium text-blue-700 hover:underline"
              >
                前往测试运行与报告 <ArrowRight className="w-3.5 h-3.5" />
              </button>
            </div>

            {/* 待处理介入 */}
            <div className="rounded-xl border border-slate-200 bg-white p-5 flex flex-col justify-between gap-4">
              <div className="flex items-start justify-between">
                <div>
                  <div className="text-xs font-medium text-slate-500">待我处理事项</div>
                  <div className="mt-1 flex items-baseline gap-2">
                    <span
                      className={`text-2xl font-semibold ${
                        overview.open_interventions + overview.pending_discoveries > 0
                          ? "text-amber-700"
                          : "text-slate-900"
                      }`}
                    >
                      {overview.open_interventions + overview.draft_prds + overview.pending_discoveries}
                    </span>
                    <span className="text-xs text-slate-500">
                      {overview.open_interventions} 运行介入 · {overview.draft_prds} 待审需求
                    </span>
                  </div>
                </div>
                <div className="w-9 h-9 rounded-lg bg-amber-50 text-amber-700 flex items-center justify-center">
                  <Inbox className="w-4 h-4" />
                </div>
              </div>
              <button
                type="button"
                onClick={() => onNavigate("inbox")}
                className="inline-flex items-center gap-1 text-xs font-medium text-blue-700 hover:underline"
              >
                打开统一待办箱 <ArrowRight className="w-3.5 h-3.5" />
              </button>
            </div>

            {/* 飞书需求与基线 */}
            <div className="rounded-xl border border-slate-200 bg-white p-5 flex flex-col justify-between gap-4">
              <div className="flex items-start justify-between">
                <div>
                  <div className="text-xs font-medium text-slate-500">飞书需求与用例基线</div>
                  <div className="mt-1 flex items-baseline gap-2">
                    <span className="text-2xl font-semibold text-slate-900">
                      {overview.approved_baselines}
                    </span>
                    <span className="text-xs text-slate-500">
                      已批准基线 · {overview.draft_prds} 份待审草案
                    </span>
                  </div>
                </div>
                <div className="w-9 h-9 rounded-lg bg-emerald-50 text-emerald-700 flex items-center justify-center">
                  <FileText className="w-4 h-4" />
                </div>
              </div>
              <button
                type="button"
                onClick={() => onNavigate("requirements")}
                className="inline-flex items-center gap-1 text-xs font-medium text-blue-700 hover:underline"
              >
                前往飞书需求与用例 <ArrowRight className="w-3.5 h-3.5" />
              </button>
            </div>

            {/* 交付与质量门禁 */}
            <div className="rounded-xl border border-slate-200 bg-white p-5 flex flex-col justify-between gap-4">
              <div className="flex items-start justify-between">
                <div>
                  <div className="text-xs font-medium text-slate-500">交付候选版本与门禁</div>
                  <div className="mt-1 flex items-baseline gap-2">
                    <span className="text-2xl font-semibold text-slate-900">
                      {overview.total_candidates}
                    </span>
                    <span className="text-xs text-slate-500">
                      总候选 · {overview.blocked_candidates} 已阻断
                    </span>
                  </div>
                </div>
                <div className="w-9 h-9 rounded-lg bg-rose-50 text-rose-700 flex items-center justify-center">
                  <ShieldCheck className="w-4 h-4" />
                </div>
              </div>
              <button
                type="button"
                onClick={() => onNavigate("delivery")}
                className="inline-flex items-center gap-1 text-xs font-medium text-blue-700 hover:underline"
              >
                查看发布质量门禁 <ArrowRight className="w-3.5 h-3.5" />
              </button>
            </div>

            {/* 设备资源 */}
            <div className="rounded-xl border border-slate-200 bg-white p-5 flex flex-col justify-between gap-4">
              <div className="flex items-start justify-between">
                <div>
                  <div className="text-xs font-medium text-slate-500">受控设备资源池</div>
                  <div className="mt-1 flex items-baseline gap-2">
                    <span className="text-2xl font-semibold text-slate-900">
                      {overview.registered_devices}
                    </span>
                    <span className="text-xs text-slate-500">
                      已纳管 · {overview.pending_discoveries} 台待确认发现
                    </span>
                  </div>
                </div>
                <div className="w-9 h-9 rounded-lg bg-slate-100 text-slate-700 flex items-center justify-center">
                  <Smartphone className="w-4 h-4" />
                </div>
              </div>
              <button
                type="button"
                onClick={() => onNavigate("devices")}
                className="inline-flex items-center gap-1 text-xs font-medium text-blue-700 hover:underline"
              >
                管理设备与边缘节点 <ArrowRight className="w-3.5 h-3.5" />
              </button>
            </div>

            {/* AI 能力资产 */}
            <div className="rounded-xl border border-slate-200 bg-white p-5 flex flex-col justify-between gap-4">
              <div className="flex items-start justify-between">
                <div>
                  <div className="text-xs font-medium text-slate-500">AI 能力资产</div>
                  <div className="mt-1 flex items-baseline gap-2">
                    <span className="text-2xl font-semibold text-slate-900">
                      {overview.enabled_agents}
                    </span>
                    <span className="text-xs text-slate-500">
                      Agent · {overview.enabled_skills} SKILL · {overview.enabled_mcps} MCP
                    </span>
                  </div>
                </div>
                <div className="w-9 h-9 rounded-lg bg-indigo-50 text-indigo-700 flex items-center justify-center">
                  <Sparkles className="w-4 h-4" />
                </div>
              </div>
              <div className="flex flex-wrap items-center gap-3 text-xs font-medium text-blue-700">
                <button
                  type="button"
                  onClick={() => onNavigate("agents")}
                  className="inline-flex items-center gap-1 hover:underline"
                >
                  <Sparkles className="w-3 h-3" /> Agent
                </button>
                <button
                  type="button"
                  onClick={() => onNavigate("skills")}
                  className="inline-flex items-center gap-1 hover:underline"
                >
                  <BookOpen className="w-3 h-3" /> SKILL
                </button>
                <button
                  type="button"
                  onClick={() => onNavigate("mcp-servers")}
                  className="inline-flex items-center gap-1 hover:underline"
                >
                  <Plug className="w-3 h-3" /> MCP
                </button>
              </div>
            </div>
          </div>

          <p className="text-xs text-slate-400">
            安全边界提示：所有计数均由服务端按您当前的项目成员身份、有效权限与资源归属实时裁剪，他人未共享的私有草稿、私有运行与私有设备绝不计入。
          </p>
        </>
      ) : null}
    </div>
  );
}
