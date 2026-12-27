import { useCallback, useEffect, useMemo, useState, type FormEvent } from "react";
import {
  Activity,
  AlertOctagon,
  Brain,
  CheckCircle2,
  Clock,
  Cpu,
  Flame,
  Lock,
  Play,
  Plug,
  RefreshCw,
  Search,
  Share2,
  ShieldAlert,
  ShieldCheck,
  Sparkles,
  Wrench,
  XCircle,
} from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import { badgeClass, formatDateTime } from "../../lib/labels";
import { AgentRunReviewTools } from "./AgentRunReviewTools";
import type {
  AgentItem,
  AgentRunSummary,
  AgentRunTraceDetail,
  AgentToolApprovalItem,
  AgentTraceSpan,
  StartAgentRunPayload,
  TraceCenterStats,
} from "../../lib/types";

interface AgentTracesFeatureProps {
  api: WorkbenchApiClient;
  projectId: string;
  currentUserId: string;
  initialRunId?: string | null;
  onClearInitialRunId?: () => void;
}

const STATUS_META: Record<
  string,
  { label: string; tone: "emerald" | "amber" | "rose" | "blue" | "neutral" }
> = {
  running: { label: "运行中", tone: "blue" },
  waiting_approval: { label: "待工具审批", tone: "amber" },
  loop_broken: { label: "死循环熔断", tone: "rose" },
  needs_reconciliation: { label: "动作结果待核对", tone: "amber" },
  completed: { label: "已完成", tone: "emerald" },
  failed: { label: "已失败", tone: "rose" },
};

const SPAN_STYLE: Record<
  string,
  { label: string; bar: string; pill: string }
> = {
  agent_run: {
    label: "根链路",
    bar: "bg-slate-700",
    pill: "bg-slate-100 text-slate-700 border-slate-200",
  },
  memory_recall: {
    label: "记忆召回",
    bar: "bg-indigo-500",
    pill: "bg-indigo-50 text-indigo-700 border-indigo-200",
  },
  mcp_discovery: {
    label: "MCP 发现",
    bar: "bg-cyan-500",
    pill: "bg-cyan-50 text-cyan-700 border-cyan-200",
  },
  context_compression: {
    label: "上下文压缩",
    bar: "bg-violet-500",
    pill: "bg-violet-50 text-violet-700 border-violet-200",
  },
  llm_call: {
    label: "云端推理",
    bar: "bg-blue-600",
    pill: "bg-blue-50 text-blue-700 border-blue-200",
  },
  mcp_tool_call: {
    label: "MCP 调用",
    bar: "bg-emerald-600",
    pill: "bg-emerald-50 text-emerald-700 border-emerald-200",
  },
  approval_gate: {
    label: "审批门禁",
    bar: "bg-amber-500",
    pill: "bg-amber-50 text-amber-800 border-amber-200",
  },
  loop_breaker: {
    label: "熔断保护",
    bar: "bg-rose-600",
    pill: "bg-rose-50 text-rose-700 border-rose-200",
  },
  human_guidance: {
    label: "人工续跑",
    bar: "bg-orange-500",
    pill: "bg-orange-50 text-orange-800 border-orange-200",
  },
};

function formatDuration(ms: number): string {
  if (ms < 1000) return `${ms} ms`;
  return `${(ms / 1000).toFixed(2)} s`;
}

export function AgentTracesFeature({
  api,
  projectId,
  currentUserId,
  initialRunId,
  onClearInitialRunId,
}: AgentTracesFeatureProps) {
  const [stats, setStats] = useState<TraceCenterStats | null>(null);
  const [runs, setRuns] = useState<AgentRunSummary[]>([]);
  const [agents, setAgents] = useState<AgentItem[]>([]);
  const [selectedRunId, setSelectedRunId] = useState<string | null>(initialRunId ?? null);
  const [detail, setDetail] = useState<AgentRunTraceDetail | null>(null);
  const [selectedSpanId, setSelectedSpanId] = useState<string | null>(null);

  const [statusFilter, setStatusFilter] = useState("all");
  const [searchQuery, setSearchQuery] = useState("");
  const [loadingList, setLoadingList] = useState(true);
  const [loadingDetail, setLoadingDetail] = useState(false);
  const [actionBusy, setActionBusy] = useState(false);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);

  // Quick launcher modal
  const [launcherOpen, setLauncherOpen] = useState(false);
  const [launchAgentId, setLaunchAgentId] = useState("");
  const [launchMessage, setLaunchMessage] = useState("");
  const [launchMode, setLaunchMode] = useState<"live" | "dry_run">("live");
  const [launchVisibility, setLaunchVisibility] = useState<"private" | "project">("private");
  const [routing, setRouting] = useState<StartAgentRunPayload["routing_strategy"]>();

  // Approval note & guidance resume inputs
  const [approvalNotes, setApprovalNotes] = useState<Record<string, string>>({});
  const [guidanceHint, setGuidanceHint] = useState("");

  const loadList = useCallback(
    async (signal?: AbortSignal) => {
      setLoadingList(true);
      try {
        const [res, agts] = await Promise.all([
          api.listAgentRuns(
            projectId,
            { status: statusFilter, q: searchQuery },
            signal,
          ),
          api.listAgents(projectId, signal),
        ]);
        if (signal?.aborted) return;
        setStats(res.stats);
        setRuns(res.items);
        setAgents(agts.filter((a) => a.enabled));
        if (!launchAgentId && agts.length > 0) {
          const withMcp = agts.find((a) => a.enabled && a.bound_mcp_ids.length > 0) ?? agts[0];
          setLaunchAgentId(withMcp.id);
        }
        setSelectedRunId((prev) => {
          if (initialRunId && res.items.some((r) => r.id === initialRunId)) {
            return initialRunId;
          }
          if (prev && res.items.some((r) => r.id === prev)) {
            return prev;
          }
          return res.items[0]?.id ?? null;
        });
      } catch (err) {
        if (!signal?.aborted) {
          setFeedback({
            kind: "err",
            text: err instanceof ApiClientError ? err.message : "加载 AgentOps 链路追踪列表失败",
          });
        }
      } finally {
        if (!signal?.aborted) setLoadingList(false);
      }
    },
    [api, projectId, statusFilter, searchQuery, initialRunId, launchAgentId],
  );

  useEffect(() => {
    const controller = new AbortController();
    void loadList(controller.signal);
    return () => controller.abort();
  }, [loadList]);

  useEffect(() => {
    if (initialRunId) {
      setSelectedRunId(initialRunId);
      onClearInitialRunId?.();
    }
  }, [initialRunId, onClearInitialRunId]);

  const loadDetail = useCallback(
    async (runId: string, signal?: AbortSignal) => {
      setLoadingDetail(true);
      try {
        const d = await api.getAgentRunTrace(projectId, runId, signal);
        if (signal?.aborted) return;
        setDetail(d);
        setSelectedSpanId((prev) =>
          prev && d.spans.some((s) => s.id === prev) ? prev : (d.spans[d.spans.length - 1]?.id ?? null),
        );
      } catch (err) {
        if (!signal?.aborted) {
          setDetail(null);
          setFeedback({
            kind: "err",
            text: err instanceof ApiClientError ? err.message : "读取 Trace 详情失败",
          });
        }
      } finally {
        if (!signal?.aborted) setLoadingDetail(false);
      }
    },
    [api, projectId],
  );

  useEffect(() => {
    if (!selectedRunId) {
      setDetail(null);
      return;
    }
    const controller = new AbortController();
    void loadDetail(selectedRunId, controller.signal);
    return () => controller.abort();
  }, [selectedRunId, loadDetail]);

  const selectedSpan: AgentTraceSpan | null = useMemo(() => {
    if (!detail || !selectedSpanId) return null;
    return detail.spans.find((s) => s.id === selectedSpanId) ?? null;
  }, [detail, selectedSpanId]);

  const timelineTotalMs = useMemo(() => {
    if (!detail || detail.spans.length === 0) return 1;
    const maxEnd = detail.spans.reduce(
      (acc, sp) => Math.max(acc, sp.offset_ms + Math.max(sp.duration_ms, 1)),
      1,
    );
    return Math.max(maxEnd, detail.run.total_duration_ms, 1);
  }, [detail]);

  async function handleLaunchRun(e: FormEvent) {
    e.preventDefault();
    if (!launchAgentId || !launchMessage.trim()) return;
    setActionBusy(true);
    setFeedback(null);
    try {
      const created = await api.startAgentRun(projectId, launchAgentId, {
        message: launchMessage.trim(),
        execution_mode: launchMode,
        visibility_scope: launchVisibility,
        routing_strategy: routing,
      });
      setLauncherOpen(false);
      setLaunchMessage("");
      setDetail(created);
      setSelectedRunId(created.run.id);
      setSelectedSpanId(created.spans[created.spans.length - 1]?.id ?? null);
      setFeedback({
        kind: "ok",
        text:
          created.run.status === "waiting_approval"
            ? "运行已触发受控 MCP 工具，正在挂起等待人工审批。"
            : created.run.status === "loop_broken"
              ? "运行触发重复调用指纹死循环熔断，请查看火焰图并按需注入人工引导续跑。"
              : `云端运行已完成（共 ${created.run.step_count} 步、调用 ${created.run.tool_call_count} 次真实 MCP 工具）。`,
      });
      await loadList();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "发起 Agent MCP 运行失败",
      });
    } finally {
      setActionBusy(false);
    }
  }

  async function handleApprovalDecision(
    approval: AgentToolApprovalItem,
    decision: "approve" | "reject",
  ) {
    if (!detail) return;
    setActionBusy(true);
    setFeedback(null);
    try {
      const updated = await api.decideAgentToolApproval(
        projectId,
        detail.run.id,
        approval.id,
        decision,
        approvalNotes[approval.id] ?? "",
      );
      setDetail(updated);
      setSelectedSpanId(updated.spans[updated.spans.length - 1]?.id ?? null);
      setFeedback({
        kind: "ok",
        text:
          decision === "reject"
            ? `已拒绝调用 ${approval.mcp_server_name}.${approval.tool_name}，Agent 已按拒绝结果收尾。`
            : updated.run.status === "waiting_approval"
              ? "已签署第 1 票四眼审批；请邀请另一位项目授权成员完成第 2 票确认。"
              : `审批已生效，已执行 ${approval.mcp_server_name}.${approval.tool_name} 并恢复 Agent 运行完成。`,
      });
      await loadList();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "审批提交失败",
      });
    } finally {
      setActionBusy(false);
    }
  }

  async function handleResumeWithGuidance(e: FormEvent) {
    e.preventDefault();
    if (!detail || !guidanceHint.trim()) return;
    setActionBusy(true);
    setFeedback(null);
    try {
      const updated = await api.resumeAgentRunWithGuidance(
        projectId,
        detail.run.id,
        guidanceHint.trim(),
      );
      setDetail(updated);
      setGuidanceHint("");
      setSelectedSpanId(updated.spans[updated.spans.length - 1]?.id ?? null);
      setFeedback({
        kind: "ok",
        text: `已从 Checkpoint 断点恢复执行，最新状态：${STATUS_META[updated.run.status]?.label ?? updated.run.status}。`,
      });
      await loadList();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "断点续跑失败",
      });
    } finally {
      setActionBusy(false);
    }
  }

  async function handleToggleVisibility() {
    if (!detail) return;
    const nextScope = detail.run.visibility_scope === "project" ? "private" : "project";
    setActionBusy(true);
    setFeedback(null);
    try {
      const updated = await api.updateAgentRunVisibility(projectId, detail.run.id, nextScope);
      setDetail(updated);
      setFeedback({
        kind: "ok",
        text:
          nextScope === "project"
            ? "已将该运行共享至项目空间，项目内授权同事现可查看链路并参与双人四眼审批。"
            : "已收回共享，当前运行恢复为仅发起人私密可见。",
      });
      await loadList();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "更新可见范围失败",
      });
    } finally {
      setActionBusy(false);
    }
  }

  return (
    <div className="space-y-5">
      {/* 顶部标题与操作栏 */}
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div>
          <h2 className="text-xl font-semibold text-slate-900 flex items-center gap-2">
            <Activity className="w-5 h-5 text-blue-600" />
            AgentOps 全链路追踪中心
          </h2>
          <p className="text-sm text-slate-500 mt-1">
            白盒追踪云端 Agent 推理步骤、真实 MCP 工具执行与参数哈希审批、KV Cache 命中率、上下文压缩及死循环指纹熔断。
          </p>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => void loadList()}
            disabled={loadingList}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-2 text-xs font-medium text-slate-700 hover:bg-slate-50"
          >
            <RefreshCw className={`w-3.5 h-3.5 ${loadingList ? "animate-spin" : ""}`} />
            刷新队列
          </button>
          <button
            type="button"
            onClick={() => setLauncherOpen((v) => !v)}
            className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-2 text-xs font-medium text-white hover:bg-blue-700"
          >
            <Play className="w-3.5 h-3.5" />
            发起实时 MCP 运行
          </button>
        </div>
      </div>

      {/* 顶部 KPI 指标卡 */}
      {stats && (
        <div className="grid grid-cols-2 lg:grid-cols-6 gap-3">
          <div className="rounded-xl border border-slate-200 bg-white p-3.5">
            <div className="text-[11px] text-slate-500">可见总运行数</div>
            <div className="text-xl font-semibold text-slate-900 mt-0.5">{stats.total_runs}</div>
            <div className="text-[11px] text-slate-500 mt-0.5">
              完成 {stats.completed_runs} · 失败 {stats.failed_runs}
            </div>
          </div>
          <div className="rounded-xl border border-amber-200 bg-amber-50/50 p-3.5">
            <div className="text-[11px] text-amber-800">待工具审批</div>
            <div className="text-xl font-semibold text-amber-900 mt-0.5">
              {stats.waiting_approval_runs}
            </div>
            <div className="text-[11px] text-amber-700 mt-0.5">受控变更 / 四眼复核</div>
          </div>
          <div className="rounded-xl border border-rose-200 bg-rose-50/40 p-3.5">
            <div className="text-[11px] text-rose-800">死循环熔断</div>
            <div className="text-xl font-semibold text-rose-900 mt-0.5">
              {stats.loop_broken_runs}
            </div>
            <div className="text-[11px] text-rose-700 mt-0.5">支持人工引导断点续跑</div>
          </div>
          <div className="rounded-xl border border-slate-200 bg-white p-3.5">
            <div className="text-[11px] text-slate-500">真实 MCP 调用</div>
            <div className="text-xl font-semibold text-emerald-700 mt-0.5">
              {stats.total_tool_calls}
            </div>
            <div className="text-[11px] text-slate-500 mt-0.5">全链路入参/结果脱敏存证</div>
          </div>
          <div className="rounded-xl border border-slate-200 bg-white p-3.5">
            <div className="text-[11px] text-slate-500">累计 Token 消耗</div>
            <div className="text-xl font-semibold text-slate-900 mt-0.5">
              {stats.total_tokens.toLocaleString()}
            </div>
            <div className="text-[11px] text-slate-500 mt-0.5">
              压缩节省 ~{stats.total_compressed_tokens_saved.toLocaleString()}
            </div>
          </div>
          <div className="rounded-xl border border-blue-200 bg-blue-50/50 p-3.5">
            <div className="text-[11px] text-blue-800">KV Cache 平均命中率</div>
            <div className="text-xl font-semibold text-blue-900 mt-0.5">
              {stats.avg_kv_cache_hit_rate.toFixed(1)}%
            </div>
            <div className="text-[11px] text-blue-700 mt-0.5">固定前缀免破坏缓存</div>
          </div>
        </div>
      )}

      {feedback && (
        <div
          role="status"
          className={`rounded-lg border px-4 py-2.5 text-xs ${
            feedback.kind === "ok"
              ? "border-emerald-200 bg-emerald-50 text-emerald-800"
              : "border-rose-200 bg-rose-50 text-rose-800"
          }`}
        >
          {feedback.text}
        </div>
      )}

      {/* 快捷发起实时 MCP Agent 运行抽屉 */}
      {launcherOpen && (
        <form
          onSubmit={(e) => void handleLaunchRun(e)}
          className="rounded-xl border border-blue-200 bg-blue-50/30 p-4 space-y-3"
        >
          <div className="flex items-center justify-between">
            <h3 className="text-sm font-semibold text-slate-900 flex items-center gap-1.5">
              <Sparkles className="w-4 h-4 text-blue-600" />
              发起带真实 MCP 工具调用的云端 Agent 运行
            </h3>
            <button
              type="button"
              onClick={() => setLauncherOpen(false)}
              className="text-xs text-slate-500 hover:text-slate-700"
            >
              收起
            </button>
          </div>
          <div className="grid grid-cols-1 md:grid-cols-3 gap-3">
            <label className="block space-y-1 text-xs">
              <span className="font-medium text-slate-700">选择云端 Agent</span>
              <select
                required
                value={launchAgentId}
                onChange={(e) => setLaunchAgentId(e.target.value)}
                className="w-full rounded-lg border border-slate-300 bg-white px-2.5 py-2 text-xs"
              >
                {agents.length === 0 ? (
                  <option value="">暂无可用 Agent</option>
                ) : (
                  agents.map((a) => (
                    <option key={a.id} value={a.id}>
                      {a.name}（MCP {a.bound_mcp_ids.length} · 技能 {a.bound_skill_ids.length}）
                    </option>
                  ))
                )}
              </select>
            </label>
            <label className="block space-y-1 text-xs">
              <span className="font-medium text-slate-700">工具执行模式</span>
              <select
                value={launchMode}
                onChange={(e) => setLaunchMode(e.target.value as "live" | "dry_run")}
                className="w-full rounded-lg border border-slate-300 bg-white px-2.5 py-2 text-xs"
              >
                <option value="live">真实执行（只读自动执行，写工具挂起审批）</option>
                <option value="dry_run">Dry-Run（只读执行，写工具直接拦截）</option>
              </select>
            </label>
            <label className="block space-y-1 text-xs">
              <span className="font-medium text-slate-700">运行可见范围</span>
              <select
                value={launchVisibility}
                onChange={(e) => setLaunchVisibility(e.target.value as "private" | "project")}
                className="w-full rounded-lg border border-slate-300 bg-white px-2.5 py-2 text-xs"
              >
                <option value="private">默认私有（仅本人可见）</option>
                <option value="project">项目共享（便于同事复核/双人四眼审批）</option>
              </select>
            </label>
          </div>
          <label className="block space-y-1 text-xs">
            <span className="font-medium text-slate-700">模型路由（分流与故障切换需配置备用模型）</span>
            <select
              value={routing ?? ""}
              onChange={(event) => {
                const value = event.target.value;
                setRouting(value === "single" || value === "fallback" || value === "routed_decision" ? value : undefined);
              }}
              className="w-full rounded-lg border border-slate-300 bg-white px-2.5 py-2 text-xs"
            >
              <option value="">遵循已配置的路由</option>
              <option value="single">只用主模型</option>
              <option value="fallback">主模型失败时回退</option>
              <option value="routed_decision">按请求分流（仅兼容支持的主模型）</option>
            </select>
          </label>
          <label className="block space-y-1 text-xs">
            <span className="font-medium text-slate-700">任务指令</span>
            <textarea
              required
              rows={2}
              value={launchMessage}
              onChange={(e) => setLaunchMessage(e.target.value)}
              placeholder="例如：请调用已绑定的 MCP 工具查询订单网关最新健康状态与错误日志，若需要重启实例请按审批流程发起申请。"
              className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-xs"
            />
          </label>
          <div className="flex justify-end gap-2">
            <button
              type="button"
              onClick={() => setLauncherOpen(false)}
              className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-xs text-slate-700"
            >
              取消
            </button>
            <button
              type="submit"
              disabled={actionBusy || !launchAgentId || !launchMessage.trim()}
              className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-4 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
            >
              <Play className="w-3.5 h-3.5" />
              {actionBusy ? "云端执行与采集 Trace 中..." : "立即执行"}
            </button>
          </div>
        </form>
      )}

      {/* 主体左右双栏：左侧运行队列，右侧白盒火焰图 + 审批 + 断点续跑 */}
      <div className="grid grid-cols-1 xl:grid-cols-12 gap-5 items-start">
        {/* 左栏：运行队列 */}
        <div className="xl:col-span-4 rounded-xl border border-slate-200 bg-white overflow-hidden">
          <div className="p-3.5 border-b border-slate-100 space-y-2.5">
            <div className="relative">
              <Search className="w-3.5 h-3.5 text-slate-400 absolute left-2.5 top-1/2 -translate-y-1/2" />
              <input
                value={searchQuery}
                onChange={(e) => setSearchQuery(e.target.value)}
                placeholder="按 Agent 名称、指令或 Run ID 搜索..."
                className="w-full rounded-lg border border-slate-200 bg-slate-50 pl-8 pr-3 py-1.5 text-xs"
              />
            </div>
            <div className="flex flex-wrap gap-1">
              {[
                { key: "all", label: "全部" },
                { key: "waiting_approval", label: "待审批" },
                { key: "loop_broken", label: "死循环" },
                { key: "completed", label: "已完成" },
                { key: "failed", label: "失败" },
              ].map((tab) => (
                <button
                  key={tab.key}
                  type="button"
                  onClick={() => setStatusFilter(tab.key)}
                  className={`rounded-md px-2 py-1 text-[11px] font-medium transition ${
                    statusFilter === tab.key
                      ? "bg-blue-50 text-blue-700 border border-blue-200"
                      : "text-slate-600 hover:bg-slate-100 border border-transparent"
                  }`}
                >
                  {tab.label}
                </button>
              ))}
            </div>
          </div>

          <div className="divide-y divide-slate-100 max-h-[680px] overflow-y-auto">
            {loadingList ? (
              <div className="p-8 text-center text-xs text-slate-400">加载运行队列中...</div>
            ) : runs.length === 0 ? (
              <div className="p-8 text-center space-y-2">
                <div className="text-xs font-medium text-slate-600">暂无可见的 Agent 运行记录</div>
                <p className="text-[11px] text-slate-400">
                  点击右上角「发起实时 MCP 运行」或在 Agent Studio 中开启真实 MCP 试跑即可生成白盒链路。
                </p>
              </div>
            ) : (
              runs.map((run) => {
                const st = STATUS_META[run.status] ?? {
                  label: run.status,
                  tone: "neutral" as const,
                };
                const pct = Math.min(
                  100,
                  Math.round((run.step_count / Math.max(run.max_steps, 1)) * 100),
                );
                const selected = run.id === selectedRunId;
                return (
                  <button
                    key={run.id}
                    type="button"
                    onClick={() => setSelectedRunId(run.id)}
                    className={`w-full text-left p-3.5 space-y-2 transition ${
                      selected ? "bg-blue-50/70" : "hover:bg-slate-50"
                    }`}
                  >
                    <div className="flex items-start justify-between gap-2">
                      <div className="min-w-0">
                        <div className="text-xs font-semibold text-slate-900 truncate">
                          {run.agent_name || "未命名 Agent"}
                        </div>
                        <div className="text-[11px] text-slate-600 line-clamp-2 mt-0.5">
                          {run.user_prompt}
                        </div>
                      </div>
                      <span
                        className={`shrink-0 inline-flex items-center rounded-full border px-2 py-0.5 text-[10px] font-medium ${badgeClass(st.tone)}`}
                      >
                        {st.label}
                      </span>
                    </div>

                    {/* 步数预算进度条 */}
                    <div className="space-y-1">
                      <div className="flex items-center justify-between text-[10px] text-slate-500">
                        <span>
                          步数 {run.step_count}/{run.max_steps} · MCP {run.tool_call_count} 次
                        </span>
                        <span>{formatDuration(run.total_duration_ms)}</span>
                      </div>
                      <div className="h-1.5 rounded-full bg-slate-100 overflow-hidden">
                        <div
                          className={`h-full rounded-full ${
                            run.status === "completed"
                              ? "bg-emerald-500"
                              : run.status === "waiting_approval"
                                ? "bg-amber-500"
                                : run.status === "loop_broken" || run.status === "failed"
                                  ? "bg-rose-500"
                                  : "bg-blue-500"
                          }`}
                          style={{ width: `${Math.max(pct, 8)}%` }}
                        />
                      </div>
                    </div>

                    <div className="flex items-center justify-between text-[10px] text-slate-400">
                      <span>
                        {run.token_usage.total_tokens.toLocaleString()} tok · KV{" "}
                        {run.token_usage.kv_cache_hit_rate.toFixed(1)}%
                      </span>
                      <span>{formatDateTime(run.created_at)}</span>
                    </div>
                  </button>
                );
              })
            )}
          </div>
        </div>

        {/* 右栏：Trace 详情、待审批高危工具、火焰图、Span 检视器 */}
        <div className="xl:col-span-8 space-y-4">
          {loadingDetail ? (
            <div className="rounded-xl border border-slate-200 bg-white p-12 text-center text-xs text-slate-400">
              正在加载 Span 火焰图与审批明细...
            </div>
          ) : !detail ? (
            <div className="rounded-xl border border-slate-200 bg-white p-12 text-center text-xs text-slate-400">
              从左侧选择一条 Agent 运行记录查看完整白盒 Trace 链路。
            </div>
          ) : (
            <>
              {/* 运行概览卡片 */}
              <div className="rounded-xl border border-slate-200 bg-white p-5 space-y-3.5">
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <div className="space-y-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <h3 className="text-base font-semibold text-slate-900">
                        {detail.run.agent_name}
                      </h3>
                      <span
                        className={`inline-flex items-center rounded-full border px-2.5 py-0.5 text-[11px] font-medium ${badgeClass(
                          (STATUS_META[detail.run.status] ?? { tone: "neutral" as const }).tone,
                        )}`}
                      >
                        {(STATUS_META[detail.run.status] ?? { label: detail.run.status }).label}
                      </span>
                      <span className="rounded-full border border-slate-200 bg-slate-50 px-2 py-0.5 text-[11px] text-slate-600">
                        {detail.run.execution_mode === "dry_run" ? "Dry-Run 预演" : "真实 MCP 执行"}
                      </span>
                      <span className="inline-flex items-center gap-1 rounded-full border border-slate-200 bg-slate-50 px-2 py-0.5 text-[11px] text-slate-600">
                        {detail.run.visibility_scope === "project" ? (
                          <>
                            <Share2 className="w-3 h-3 text-emerald-600" /> 项目共享
                          </>
                        ) : (
                          <>
                            <Lock className="w-3 h-3 text-slate-500" /> 仅本人私有
                          </>
                        )}
                      </span>
                    </div>
                    <div className="text-[11px] font-mono text-slate-400">
                      Run ID: {detail.run.id} · 模型：{detail.run.model_label} · 耗时：
                      {formatDuration(detail.run.total_duration_ms)}
                    </div>
                  </div>

                  {detail.run.owner_user_id === currentUserId && (
                    <button
                      type="button"
                      disabled={actionBusy}
                      onClick={() => void handleToggleVisibility()}
                      className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-50"
                    >
                      <Share2 className="w-3.5 h-3.5" />
                      {detail.run.visibility_scope === "project"
                        ? "收回为仅本人私有"
                        : "共享至项目（供同事四眼复核）"}
                    </button>
                  )}
                </div>

                {/* Token & KV Cache 指标细条 */}
                <div className="grid grid-cols-2 sm:grid-cols-5 gap-2 rounded-lg bg-slate-50 border border-slate-100 p-3 text-xs">
                  <div>
                    <div className="text-[10px] text-slate-500">输入 / 输出 Token</div>
                    <div className="font-mono font-semibold text-slate-800">
                      {detail.run.token_usage.prompt_tokens.toLocaleString()} /{" "}
                      {detail.run.token_usage.completion_tokens.toLocaleString()}
                    </div>
                  </div>
                  <div>
                    <div className="text-[10px] text-slate-500">KV Cache 命中</div>
                    <div className="font-mono font-semibold text-blue-700">
                      {detail.run.token_usage.cached_tokens.toLocaleString()} (
                      {detail.run.token_usage.kv_cache_hit_rate.toFixed(1)}%)
                    </div>
                  </div>
                  <div>
                    <div className="text-[10px] text-slate-500">阶梯压缩节省</div>
                    <div className="font-mono font-semibold text-violet-700">
                      ~{detail.run.token_usage.compressed_tokens_saved.toLocaleString()} tok
                    </div>
                  </div>
                  <div>
                    <div className="text-[10px] text-slate-500">步数 / MCP 调用</div>
                    <div className="font-mono font-semibold text-slate-800">
                      {detail.run.step_count}/{detail.run.max_steps} · {detail.run.tool_call_count} 次
                    </div>
                  </div>
                  <div>
                    <div className="text-[10px] text-slate-500">参考估算费用</div>
                    <div className="font-mono font-semibold text-slate-800">
                      ${detail.run.token_usage.estimated_cost_usd.toFixed(5)}
                    </div>
                  </div>
                </div>

                <div className="space-y-2 text-xs">
                  <div className="rounded-lg border border-slate-200 bg-slate-50/70 px-3 py-2">
                    <span className="font-medium text-slate-500 mr-2">任务指令：</span>
                    <span className="text-slate-900">{detail.run.user_prompt}</span>
                  </div>
                  {detail.run.final_response && (
                    <div className="rounded-lg border border-emerald-200 bg-emerald-50/50 px-3.5 py-2.5">
                      <div className="text-[11px] font-semibold text-emerald-800 mb-1">
                        最终答复结论
                      </div>
                      <div className="text-slate-800 whitespace-pre-wrap leading-relaxed">
                        {detail.run.final_response}
                      </div>
                    </div>
                  )}
                  {detail.run.error_message && (
                    <div className="rounded-lg border border-rose-200 bg-rose-50 px-3.5 py-2.5 text-rose-800">
                      {detail.run.error_message}
                    </div>
                  )}
                </div>
              </div>

              <AgentRunReviewTools
                key={`${projectId}:${detail.run.id}`}
                api={api}
                projectId={projectId}
                detail={detail}
                canEvaluate={detail.run.owner_user_id === currentUserId && detail.run.status === "completed" && Boolean(detail.run.final_response)}
              />

              {/* 待审批 MCP 高危工具调用门禁卡片 */}
              {detail.approvals.length > 0 && (
                <div className="space-y-2.5">
                  {detail.approvals.map((appr) => {
                    const isPending = appr.status === "pending";
                    const approvedCount = appr.approvals.filter(
                      (s) => s.decision === "approve",
                    ).length;
                    const alreadySignedByMe = appr.approvals.some(
                      (s) => s.user_id === currentUserId && s.decision === "approve",
                    );
                    return (
                      <div
                        key={appr.id}
                        className={`rounded-xl border p-4 space-y-3 ${
                          isPending
                            ? "border-amber-300 bg-amber-50/60"
                            : "border-slate-200 bg-white"
                        }`}
                      >
                        <div className="flex flex-wrap items-center justify-between gap-2">
                          <div className="flex items-center gap-2">
                            <ShieldAlert
                              className={`w-4 h-4 ${isPending ? "text-amber-600" : "text-slate-500"}`}
                            />
                            <span className="text-sm font-semibold text-slate-900">
                              受控 MCP 工具审批：{appr.mcp_server_name}.{appr.tool_name}
                            </span>
                            <span
                              className={`inline-flex items-center rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(
                                appr.policy === "critical_four_eyes" ? "rose" : "amber",
                              )}`}
                            >
                              {appr.policy === "critical_four_eyes"
                                ? `高危双人四眼 (${approvedCount}/${appr.required_approvals})`
                                : `变更单人确认 (${approvedCount}/${appr.required_approvals})`}
                            </span>
                            {isPending && (
                              <span className="inline-flex items-center rounded-full border border-blue-200 bg-blue-50 px-2 py-0.5 text-[11px] font-medium text-blue-700">
                                已联动飞书交互审批卡片
                              </span>
                            )}
                          </div>
                          <span
                            className={`rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(
                              appr.execution_outcome === "succeeded"
                                ? "emerald"
                                : appr.status === "rejected"
                                  ? "rose"
                                  : "amber",
                            )}`}
                          >
                            {appr.execution_outcome === "succeeded" ? "已确认执行成功"
                              : appr.execution_outcome === "failed" ? "外部工具报告失败"
                              : appr.execution_outcome === "not_run" ? "未下发"
                              : appr.execution_outcome === "outcome_unknown" ? "结果待核对"
                              : appr.execution_outcome === "dispatching" ? "待回执"
                              : appr.status === "pending" ? "待审批"
                              : appr.status === "executed" ? "旧记录，回执未核验"
                              : appr.status === "approved" ? "已批准，未确认执行"
                              : appr.status === "rejected" ? "已拒绝"
                              : appr.status === "expired" ? "审批已过期" : appr.status}
                          </span>
                        </div>

                        <div className="grid grid-cols-1 md:grid-cols-2 gap-3 text-xs">
                          <div className="rounded-lg border border-slate-200 bg-white p-2.5">
                            <div className="text-[10px] font-medium text-slate-500 mb-1">
                              调用参数（审批绑定参数与 MCP 配置版本）
                            </div>
                            <pre className="font-mono text-[11px] text-slate-800 whitespace-pre-wrap break-all">
                              {JSON.stringify(appr.arguments_json, null, 2)}
                            </pre>
                          </div>
                          <div className="rounded-lg border border-slate-200 bg-white p-2.5 space-y-1.5">
                            <div className="text-[10px] font-medium text-slate-500">
                              防篡改参数哈希与签署流水
                            </div>
                            <div className="font-mono text-[10px] text-slate-600 break-all">
                              SHA256: {appr.arguments_hash}
                            </div>
                            <div className="font-mono text-[10px] text-slate-500">
                              Call UID: {appr.call_uid}
                            </div>
                            {appr.approvals.length === 0 ? (
                              <div className="text-[11px] text-slate-400">暂无签署记录</div>
                            ) : (
                              <div className="space-y-1 pt-1">
                                {appr.approvals.map((sig, idx) => (
                                  <div
                                    key={`${sig.user_id}-${idx}`}
                                    className="flex items-center justify-between text-[11px] rounded bg-slate-50 px-2 py-1"
                                  >
                                    <span className="text-slate-700">
                                      {sig.display_name} ({sig.email})
                                      {sig.note ? ` · ${sig.note}` : ""}
                                    </span>
                                    <span
                                      className={
                                        sig.decision === "approve"
                                          ? "text-emerald-700 font-medium"
                                          : "text-rose-700 font-medium"
                                      }
                                    >
                                      {sig.decision === "approve" ? "已批准" : "已拒绝"}
                                    </span>
                                  </div>
                                ))}
                              </div>
                            )}
                          </div>
                        </div>

                        {isPending && (
                          <div className="flex flex-wrap items-center gap-2 pt-1">
                            <input
                              type="text"
                              value={approvalNotes[appr.id] ?? ""}
                              onChange={(e) =>
                                setApprovalNotes((prev) => ({
                                  ...prev,
                                  [appr.id]: e.target.value,
                                }))
                              }
                              placeholder="填写审批意见或变更核对说明（可选）..."
                              className="flex-1 min-w-[200px] rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-xs"
                            />
                            <button
                              type="button"
                              disabled={actionBusy || alreadySignedByMe}
                              onClick={() => void handleApprovalDecision(appr, "approve")}
                              className="inline-flex items-center gap-1.5 rounded-lg bg-emerald-600 px-3.5 py-1.5 text-xs font-medium text-white hover:bg-emerald-700 disabled:opacity-50"
                            >
                              <CheckCircle2 className="w-3.5 h-3.5" />
                              {alreadySignedByMe
                                ? "您已签署第 1 票（待第 2 人确认）"
                                : appr.policy === "critical_four_eyes" && approvedCount === 0
                                  ? "签署第 1 票批准"
                                  : "批准并继续执行"}
                            </button>
                            <button
                              type="button"
                              disabled={actionBusy}
                              onClick={() => void handleApprovalDecision(appr, "reject")}
                              className="inline-flex items-center gap-1.5 rounded-lg border border-rose-300 bg-white px-3.5 py-1.5 text-xs font-medium text-rose-700 hover:bg-rose-50 disabled:opacity-50"
                            >
                              <XCircle className="w-3.5 h-3.5" />
                              拒绝调用
                            </button>
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}

              {/* 死循环熔断 / 失败断点续跑卡片 */}
              {(detail.run.status === "loop_broken" || detail.run.status === "failed") && (
                <form
                  onSubmit={(e) => void handleResumeWithGuidance(e)}
                  className="rounded-xl border border-rose-200 bg-rose-50/50 p-4 space-y-2.5"
                >
                  <div className="flex items-center gap-2 text-sm font-semibold text-rose-900">
                    <AlertOctagon className="w-4 h-4 text-rose-600" />
                    {detail.run.status === "loop_broken"
                      ? "检测到重复工具调用死循环，已保存 Checkpoint 熔断"
                      : "运行已中断，支持注入人工引导从最近 Checkpoint 恢复"}
                  </div>
                  <div className="flex flex-wrap gap-2">
                    <input
                      required
                      value={guidanceHint}
                      onChange={(e) => setGuidanceHint(e.target.value)}
                      placeholder="输入人工引导指令（例如：请换用其他参数查询，或直接基于已有数据给出结论）..."
                      className="flex-1 min-w-[240px] rounded-lg border border-rose-200 bg-white px-3 py-1.5 text-xs"
                    />
                    <button
                      type="submit"
                      disabled={actionBusy || !guidanceHint.trim()}
                      className="inline-flex items-center gap-1.5 rounded-lg bg-rose-600 px-4 py-1.5 text-xs font-medium text-white hover:bg-rose-700 disabled:opacity-50"
                    >
                      <Play className="w-3.5 h-3.5" />
                      {actionBusy ? "断点续跑中..." : "注入引导并断点续跑"}
                    </button>
                  </div>
                </form>
              )}

              {/* Span 瀑布流火焰图 */}
              <div className="rounded-xl border border-slate-200 bg-white overflow-hidden">
                <div className="flex items-center justify-between px-5 py-3.5 border-b border-slate-100">
                  <div className="flex items-center gap-2">
                    <Flame className="w-4 h-4 text-orange-500" />
                    <h4 className="text-sm font-semibold text-slate-900">
                      Span 瀑布流火焰图（共 {detail.spans.length} 个 Span）
                    </h4>
                  </div>
                  <span className="text-[11px] font-mono text-slate-500">
                    总时间窗：{formatDuration(timelineTotalMs)}
                  </span>
                </div>

                <div className="divide-y divide-slate-100">
                  {detail.spans.map((sp) => {
                    const style = SPAN_STYLE[sp.span_kind] ?? {
                      label: sp.span_kind,
                      bar: "bg-slate-500",
                      pill: "bg-slate-100 text-slate-700 border-slate-200",
                    };
                    const leftPct = Math.min(96, (sp.offset_ms / timelineTotalMs) * 100);
                    const widthPct = Math.max(
                      2,
                      Math.min(100 - leftPct, (Math.max(sp.duration_ms, 1) / timelineTotalMs) * 100),
                    );
                    const isSelected = sp.id === selectedSpanId;
                    const isChild = sp.parent_span_id !== null;
                    return (
                      <button
                        key={sp.id}
                        type="button"
                        onClick={() => setSelectedSpanId(sp.id)}
                        className={`w-full text-left px-4 py-2.5 grid grid-cols-12 gap-3 items-center transition ${
                          isSelected ? "bg-blue-50/70" : "hover:bg-slate-50"
                        }`}
                      >
                        <div className={`col-span-5 min-w-0 flex items-center gap-2 ${isChild ? "pl-3" : ""}`}>
                          <span
                            className={`shrink-0 rounded border px-1.5 py-0.5 text-[10px] font-medium ${style.pill}`}
                          >
                            {style.label}
                          </span>
                          <span className="text-xs text-slate-800 truncate font-medium">
                            {sp.name}
                          </span>
                        </div>
                        <div className="col-span-5">
                          <div className="h-4 rounded bg-slate-100 relative overflow-hidden">
                            <div
                              className={`absolute top-0.5 bottom-0.5 rounded ${style.bar} ${
                                sp.status === "error" || sp.status === "blocked" ? "opacity-75" : ""
                              }`}
                              style={{ left: `${leftPct}%`, width: `${widthPct}%` }}
                            />
                          </div>
                        </div>
                        <div className="col-span-2 text-right font-mono text-[11px] text-slate-600">
                          {formatDuration(sp.duration_ms)}
                        </div>
                      </button>
                    );
                  })}
                </div>
              </div>

              {/* 选中 Span 白盒属性检视器 */}
              {selectedSpan && (
                <div className="rounded-xl border border-slate-200 bg-white p-5 space-y-3">
                  <div className="flex flex-wrap items-center justify-between gap-2 border-b border-slate-100 pb-3">
                    <div className="flex items-center gap-2">
                      {selectedSpan.span_kind === "mcp_tool_call" ? (
                        <Wrench className="w-4 h-4 text-emerald-600" />
                      ) : selectedSpan.span_kind === "memory_recall" ? (
                        <Brain className="w-4 h-4 text-indigo-600" />
                      ) : selectedSpan.span_kind === "mcp_discovery" ? (
                        <Plug className="w-4 h-4 text-cyan-600" />
                      ) : selectedSpan.span_kind === "llm_call" ? (
                        <Cpu className="w-4 h-4 text-blue-600" />
                      ) : (
                        <ShieldCheck className="w-4 h-4 text-slate-600" />
                      )}
                      <h4 className="text-sm font-semibold text-slate-900">{selectedSpan.name}</h4>
                      <span className="rounded-full border border-slate-200 bg-slate-50 px-2 py-0.5 text-[10px] font-mono text-slate-600">
                        {selectedSpan.status}
                      </span>
                    </div>
                    <div className="flex items-center gap-3 text-[11px] font-mono text-slate-500">
                      <span className="inline-flex items-center gap-1">
                        <Clock className="w-3 h-3" /> +{selectedSpan.offset_ms} ms · 耗时{" "}
                        {formatDuration(selectedSpan.duration_ms)}
                      </span>
                    </div>
                  </div>
                  <pre className="rounded-lg border border-slate-200 bg-slate-950 text-slate-100 p-3.5 text-[11px] font-mono overflow-x-auto max-h-80 leading-relaxed">
                    {JSON.stringify(selectedSpan.attributes, null, 2)}
                  </pre>
                </div>
              )}
            </>
          )}
        </div>
      </div>
    </div>
  );
}
