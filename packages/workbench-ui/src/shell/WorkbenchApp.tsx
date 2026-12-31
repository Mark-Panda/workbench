import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  MessageSquare,
  Smartphone,
  FileText,
  FlaskConical,
  Sparkles,
  BookOpen,
  Plug,
  Bot,
  Cpu,
  Search,
  PanelRightOpen,
  PanelLeftClose,
  PanelLeftOpen,
  FolderOpen,
  AlertCircle,
  Activity,
  Loader2,
  ExternalLink,
  Square,
  CheckCircle2,
  XCircle,
} from "lucide-react";
import appIconUrl from "../assets/app-icon.png";
import { ToastProvider, useToast } from "../components/ToastContext";
import { BackgroundTasksProvider, useBackgroundTasks } from "./BackgroundTasksContext";
import { agentCategoryLabels, formatError } from "../lib/labels";
import type {
  AgentItem,
  FeishuBotItem,
  LlmModelItem,
  McpServerItem,
  NavSection,
  RequirementItem,
  SkillItem,
  StoragePathsInfo,
} from "../lib/types";
import { usePlatformAdapter } from "../platform/PlatformContext";
import { AgentChatPanel } from "../features/chat/AgentChatPanel";
import { GlobalAgentDrawer } from "../features/chat/GlobalAgentDrawer";
import { DevicesFeature } from "../features/devices/DevicesFeature";
import { RequirementsFeature } from "../features/requirements/RequirementsFeature";
import { TestRunsFeature } from "../features/test-runs/TestRunsFeature";
import { AgentsFeature } from "../features/agents/AgentsFeature";
import { SkillsFeature } from "../features/skills/SkillsFeature";
import { McpServersFeature } from "../features/mcp/McpServersFeature";
import { FeishuBotsFeature } from "../features/feishu-bots/FeishuBotsFeature";
import { ModelsFeature } from "../features/models/ModelsFeature";

interface NavItem {
  section: NavSection;
  label: string;
  subtitle: string;
  group: string;
  keywords: string;
  icon: typeof MessageSquare;
}

const NAV_ITEMS: NavItem[] = [
  {
    section: "chat",
    label: "Agent 对话",
    subtitle: "多角色智能体工作台 · 与绑定的飞书机器人实时同步",
    group: "智能体工作台",
    keywords: "chat agent 对话 全局 聊天",
    icon: MessageSquare,
  },
  {
    section: "devices",
    label: "设备发现管理",
    subtitle: "本机真机/桌面发现、画面操控、环境诊断与沙箱工作区",
    group: "核心业务",
    keywords: "device android harmony ios desktop 硬件 设备 发现",
    icon: Smartphone,
  },
  {
    section: "requirements",
    label: "需求拆分与用例",
    subtitle: "PRD / 飞书文档拆解思维导图与可执行测试用例",
    group: "核心业务",
    keywords: "prd requirement mindmap test case 需求 拆分 用例",
    icon: FileText,
  },
  {
    section: "test-runs",
    label: "测试用例自动化",
    subtitle: "本地 Playwright Web 与真实设备自动化执行与截图报告",
    group: "核心业务",
    keywords: "test run playwright automation 自动化 测试 报告",
    icon: FlaskConical,
  },
  {
    section: "agents",
    label: "Agent 管理",
    subtitle: "配置功能角色、提示词、SKILL / MCP 与 1 对 1 飞书绑定",
    group: "AI 能力配置",
    keywords: "agent studio prompt 智能体",
    icon: Sparkles,
  },
  {
    section: "skills",
    label: "SKILL 管理",
    subtitle: "可复用 Markdown 技能 SOP 知识库",
    group: "AI 能力配置",
    keywords: "skill markdown sop 技能",
    icon: BookOpen,
  },
  {
    section: "mcp-servers",
    label: "MCP 管理",
    subtitle: "Streamable HTTP 工具服务发现与安全策略",
    group: "AI 能力配置",
    keywords: "mcp tool server streamable http 工具",
    icon: Plug,
  },
  {
    section: "feishu-bots",
    label: "飞书机器人管理",
    subtitle: "官方 WebSocket 长连接直连与严格 1 对 1 Agent 绑定",
    group: "AI 能力配置",
    keywords: "feishu lark bot 飞书 机器人 长连接 绑定",
    icon: Bot,
  },
  {
    section: "models",
    label: "模型配置",
    subtitle: "多供应商大模型接口管理与本地加密存储",
    group: "AI 能力配置",
    keywords: "llm model openai deepseek ollama anthropic gemini 模型",
    icon: Cpu,
  },
];

type PaletteEntry =
  | { kind: "nav"; key: string; label: string; badge: string; section: NavSection; keywords: string }
  | { kind: "agent"; key: string; label: string; badge: string; agentId: string; keywords: string };

function WorkbenchShell() {
  const adapter = usePlatformAdapter();
  const { pushToast } = useToast();
  const {
    importJobs,
    runningPlans,
    runningBatches,
    planProgressByReq,
    activeCount: activeTasksCount,
    refreshTasks,
  } = useBackgroundTasks();

  const [section, setSection] = useState<NavSection>("chat");
  const [visitedSections, setVisitedSections] = useState<Record<string, boolean>>({ chat: true });
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const [taskPopoverOpen, setTaskPopoverOpen] = useState(false);
  const taskPopoverRef = useRef<HTMLDivElement | null>(null);

  const navigateTo = useCallback((next: NavSection) => {
    setSection(next);
    setVisitedSections((prev) => (prev[next] ? prev : { ...prev, [next]: true }));
  }, []);

  const [agents, setAgents] = useState<AgentItem[]>([]);
  const [skills, setSkills] = useState<SkillItem[]>([]);
  const [mcps, setMcps] = useState<McpServerItem[]>([]);
  const [models, setModels] = useState<LlmModelItem[]>([]);
  const [feishuBots, setFeishuBots] = useState<FeishuBotItem[]>([]);
  const [requirements, setRequirements] = useState<RequirementItem[]>([]);
  const [storageInfo, setStorageInfo] = useState<StoragePathsInfo | null>(null);

  // 全局 Agent 对话框状态
  const [selectedAgentId, setSelectedAgentId] = useState<string | null>(null);
  const [chatDrawerOpen, setChatDrawerOpen] = useState(false);
  const [unreadChatPing, setUnreadChatPing] = useState(false);
  const [focusedRunId, setFocusedRunId] = useState<string | null>(null);

  // Cmd/Ctrl+K 命令面板状态
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [paletteQuery, setPaletteQuery] = useState("");
  const [paletteIndex, setPaletteIndex] = useState(0);
  const paletteInputRef = useRef<HTMLInputElement | null>(null);

  const sectionRef = useRef(section);
  sectionRef.current = section;
  const drawerRef = useRef(chatDrawerOpen);
  drawerRef.current = chatDrawerOpen;

  const refreshGlobal = useCallback(async () => {
    try {
      const [ag, sk, mc, md, fb, rq, st] = await Promise.all([
        adapter.agents.list(),
        adapter.skills.list(),
        adapter.mcps.list(),
        adapter.models.list(),
        adapter.feishuBots.list(),
        adapter.requirements.list(),
        adapter.storage.getPaths().catch(() => null),
      ]);
      setAgents(ag);
      setSkills(sk);
      setMcps(mc);
      setModels(md);
      setFeishuBots(fb);
      setRequirements(rq);
      setStorageInfo(st);
      setSelectedAgentId((cur) => {
        const prev = ag.find((a) => a.id === cur);
        if (prev && prev.enabled) {
          return cur;
        }
        if (prev) {
          const sameCatActive = ag.find((a) => a.enabled && a.category === prev.category);
          if (sameCatActive) {
            return sameCatActive.id;
          }
        }
        return ag.find((a) => a.enabled)?.id ?? ag[0]?.id ?? null;
      });
    } catch {
      // 非 Tauri 静态预览环境忽略 IPC 不可用
    }
  }, [adapter]);

  useEffect(() => {
    void refreshGlobal();
  }, [refreshGlobal]);

  // 订阅实时事件（飞书消息同步、长连接状态、需求/测试落库）
  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    void adapter.events
      .subscribe((evt) => {
        if (!active) return;
        if (evt.type === "feishu_bot_status") {
          setFeishuBots((prev) =>
            prev.map((b) => (b.id === evt.status.bot_id ? { ...b, connection: evt.status } : b)),
          );
        } else if (evt.type === "chat_updated") {
          if (sectionRef.current !== "chat" && !drawerRef.current) {
            setUnreadChatPing(true);
          }
        } else if (evt.type === "data_changed") {
          if (evt.domain !== "requirement_jobs") {
            void refreshGlobal();
          }
        }
      })
      .then((fn) => {
        if (active) unlisten = fn;
        else fn();
      });
    return () => {
      active = false;
      unlisten?.();
    };
  }, [adapter, refreshGlobal]);

  useEffect(() => {
    if (section === "chat" || chatDrawerOpen) {
      setUnreadChatPing(false);
    }
  }, [section, chatDrawerOpen]);

  // 全局快捷键：⌘K 快速命令面板、⌘J 全局 Agent 对话框、⌘B 折叠侧边栏
  useEffect(() => {
    function onKeyDown(e: KeyboardEvent) {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setPaletteOpen((v) => !v);
        setPaletteQuery("");
        setPaletteIndex(0);
      } else if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "j") {
        e.preventDefault();
        setChatDrawerOpen((v) => !v);
      } else if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "b") {
        e.preventDefault();
        setSidebarCollapsed((v) => !v);
      } else if (e.key === "Escape") {
        setPaletteOpen(false);
        setTaskPopoverOpen(false);
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  useEffect(() => {
    if (!taskPopoverOpen) return;
    function onPointerDown(e: MouseEvent) {
      if (taskPopoverRef.current && !taskPopoverRef.current.contains(e.target as Node)) {
        setTaskPopoverOpen(false);
      }
    }
    document.addEventListener("mousedown", onPointerDown);
    return () => document.removeEventListener("mousedown", onPointerDown);
  }, [taskPopoverOpen]);

  useEffect(() => {
    if (paletteOpen) {
      setTimeout(() => paletteInputRef.current?.focus(), 0);
    }
  }, [paletteOpen]);

  const activeNav = useMemo(
    () => NAV_ITEMS.find((i) => i.section === section) ?? NAV_ITEMS[0],
    [section],
  );
  const activeAgent = useMemo(
    () => agents.find((a) => a.id === selectedAgentId) ?? agents[0] ?? null,
    [agents, selectedAgentId],
  );
  const defaultModel = useMemo(
    () => models.find((m) => m.is_default && m.enabled) ?? models.find((m) => m.enabled) ?? null,
    [models],
  );
  const onlineBotsCount = useMemo(
    () => feishuBots.filter((b) => b.connection.state === "connected").length,
    [feishuBots],
  );

  const paletteEntries = useMemo<PaletteEntry[]>(() => {
    const navEntries: PaletteEntry[] = NAV_ITEMS.map((n) => ({
      kind: "nav",
      key: `nav:${n.section}`,
      label: n.label,
      badge: n.group,
      section: n.section,
      keywords: `${n.label} ${n.group} ${n.keywords}`.toLowerCase(),
    }));
    const agentEntries: PaletteEntry[] = agents
      .filter((a) => a.enabled)
      .map((a) => ({
        kind: "agent",
        key: `agent:${a.id}`,
        label: `与「${a.name}」对话`,
        badge: `Agent · ${agentCategoryLabels[a.category] ?? a.category}`,
        agentId: a.id,
        keywords: `${a.name} ${a.description} ${a.category} agent 对话`.toLowerCase(),
      }));
    const all = [...navEntries, ...agentEntries];
    const q = paletteQuery.trim().toLowerCase();
    if (!q) return all;
    return all.filter((e) => e.keywords.includes(q));
  }, [agents, paletteQuery]);

  const executePaletteEntry = useCallback(
    (entry: PaletteEntry) => {
      if (entry.kind === "nav") {
        navigateTo(entry.section);
      } else {
        setSelectedAgentId(entry.agentId);
        setChatDrawerOpen(true);
      }
      setPaletteOpen(false);
    },
    [navigateTo],
  );

  const handleOpenAgentChat = useCallback((agentId: string) => {
    setSelectedAgentId(agentId);
    setChatDrawerOpen(true);
  }, []);

  const handleRunWebCases = useCallback(
    async (opts: { requirementId?: string; testCaseIds?: string[]; title?: string }) => {
      pushToast("info", `正在本地 Chromium 执行「${opts.title ?? "Web 自动化测试"}」...`);
      try {
        const detail = await adapter.testRuns.executeWeb({
          name: opts.title,
          requirement_id: opts.requirementId ?? null,
          test_case_ids: opts.testCaseIds ?? [],
        });
        setFocusedRunId(detail.run.id);
        navigateTo("test-runs");
        pushToast(
          detail.run.status === "passed" ? "success" : "error",
          detail.run.verdict || "测试执行已完成",
        );
      } catch (err) {
        pushToast("error", formatError(err, "启动 Web 自动化测试失败"));
      }
    },
    [adapter, navigateTo, pushToast],
  );

  const activeImportsCount = useMemo(
    () => importJobs.filter((j) => j.state === "queued" || j.state === "running").length,
    [importJobs],
  );
  const failedImportsCount = useMemo(
    () => importJobs.filter((j) => j.state === "failed").length,
    [importJobs],
  );
  const activePlanGens = useMemo(
    () => Object.values(planProgressByReq).filter((p) => p.active),
    [planProgressByReq],
  );

  async function handleOpenStorageDir() {
    try {
      await adapter.system.openLocalPath(storageInfo?.root_dir);
    } catch (err) {
      pushToast("error", formatError(err, "打开受控存储目录失败"));
    }
  }

  function navBtnClass(target: NavSection): string {
    const active = section === target;
    return `w-full flex items-center ${
      sidebarCollapsed ? "justify-center px-2" : "justify-between px-2.5"
    } gap-2 rounded-xl py-2 text-sm transition ${
      active
        ? "bg-blue-50 text-blue-700 font-medium shadow-2xs ring-1 ring-blue-100"
        : "text-slate-600 hover:bg-slate-100/80 hover:text-slate-900"
    }`;
  }

  return (
    <div className="h-screen bg-slate-50 text-slate-900 flex overflow-hidden">
      {/* 左侧可折叠导航栏 */}
      <aside
        className={`${
          sidebarCollapsed ? "w-[68px]" : "w-60"
        } shrink-0 bg-white border-r border-slate-200/90 flex flex-col transition-[width] duration-200`}
      >
        <div className="p-3.5 border-b border-slate-100 space-y-3">
          <div
            className={`flex items-center ${
              sidebarCollapsed ? "justify-center" : "justify-between"
            } gap-2`}
          >
            <div className="flex items-center gap-2.5 min-w-0">
              <img
                src={appIconUrl}
                alt="AI Workbench"
                className="w-8 h-8 rounded-xl shrink-0 shadow-xs"
              />
              {!sidebarCollapsed && (
                <div className="min-w-0">
                  <div className="text-sm font-semibold text-slate-900 leading-tight truncate">
                    AI Workbench
                  </div>
                  <div className="text-[11px] text-slate-500">本地桌面工作台</div>
                </div>
              )}
            </div>
            {!sidebarCollapsed && (
              <button
                type="button"
                onClick={() => setSidebarCollapsed(true)}
                title="收起侧边栏 (⌘B)"
                className="rounded-lg p-1 text-slate-400 hover:bg-slate-100 hover:text-slate-700 transition"
              >
                <PanelLeftClose className="w-4 h-4" />
              </button>
            )}
          </div>

          {sidebarCollapsed ? (
            <button
              type="button"
              onClick={() => setSidebarCollapsed(false)}
              title="展开侧边栏 (⌘B)"
              className="w-full flex items-center justify-center rounded-lg border border-slate-200 bg-slate-50 py-1.5 text-slate-500 hover:bg-slate-100"
            >
              <PanelLeftOpen className="w-4 h-4" />
            </button>
          ) : (
            <button
              type="button"
              onClick={() => {
                setPaletteOpen(true);
                setPaletteQuery("");
                setPaletteIndex(0);
              }}
              className="w-full flex items-center justify-between rounded-xl border border-slate-200 bg-slate-50/80 px-2.5 py-1.5 text-xs text-slate-500 hover:bg-slate-100 transition"
            >
              <span className="inline-flex items-center gap-1.5">
                <Search className="w-3.5 h-3.5" />
                搜索模块或 Agent...
              </span>
              <kbd className="rounded border border-slate-300/80 bg-white px-1.5 py-0.5 text-[10px] font-mono text-slate-500">
                ⌘K
              </kbd>
            </button>
          )}
        </div>

        <nav className="flex-1 p-2.5 space-y-1 overflow-y-auto" aria-label="主导航">
          {["智能体工作台", "核心业务", "AI 能力配置"].map((group) => (
            <div key={group} className="pb-2">
              {!sidebarCollapsed && (
                <div className="px-2.5 py-1 text-[10px] font-semibold uppercase text-slate-400 tracking-wider">
                  {group}
                </div>
              )}
              <div className="space-y-0.5">
                {NAV_ITEMS.filter((i) => i.group === group).map((item) => {
                  const Icon = item.icon;
                  return (
                    <button
                      key={item.section}
                      type="button"
                      title={sidebarCollapsed ? item.label : undefined}
                      onClick={() => navigateTo(item.section)}
                      className={navBtnClass(item.section)}
                    >
                      <span className="inline-flex items-center gap-2.5 min-w-0">
                        <Icon className="w-4 h-4 shrink-0" />
                        {!sidebarCollapsed && <span className="truncate">{item.label}</span>}
                      </span>
                      {!sidebarCollapsed && item.section === "feishu-bots" && onlineBotsCount > 0 && (
                        <span className="inline-flex items-center gap-1 rounded-full bg-emerald-50 border border-emerald-200 text-emerald-700 px-1.5 py-0.2 text-[10px] font-semibold shrink-0">
                          <span className="w-1.5 h-1.5 rounded-full bg-emerald-500" />
                          {onlineBotsCount}
                        </span>
                      )}
                      {!sidebarCollapsed && item.section === "requirements" && (
                        activeImportsCount > 0 ? (
                          <span className="inline-flex items-center gap-1 rounded-full bg-blue-50 border border-blue-200 text-blue-700 px-1.5 py-0.2 text-[10px] font-semibold shrink-0">
                            <Loader2 className="w-2.5 h-2.5 animate-spin" />
                            {activeImportsCount}
                          </span>
                        ) : requirements.length > 0 ? (
                          <span className="rounded-full bg-slate-100 text-slate-500 px-1.5 py-0.2 text-[10px] font-medium shrink-0">
                            {requirements.length}
                          </span>
                        ) : null
                      )}
                      {!sidebarCollapsed && item.section === "test-runs" && runningBatches.length > 0 && (
                        <span className="inline-flex items-center gap-1 rounded-full bg-blue-50 border border-blue-200 text-blue-700 px-1.5 py-0.2 text-[10px] font-semibold shrink-0">
                          <Loader2 className="w-2.5 h-2.5 animate-spin" />
                          {runningBatches.length}
                        </span>
                      )}
                    </button>
                  );
                })}
              </div>
            </div>
          ))}
        </nav>

        {!sidebarCollapsed && (
          <div className="p-3 border-t border-slate-100 bg-slate-50/50 text-[11px] text-slate-500 space-y-1.5">
            <div className="flex items-center justify-between text-[10px] text-slate-400">
              <span className="inline-flex items-center gap-1.5">
                <FolderOpen className="w-3 h-3 shrink-0" />
                <span>受控存储目录</span>
              </span>
              <span className="text-[9px] text-slate-400">点击打开</span>
            </div>
            <button
              type="button"
              onClick={() => void handleOpenStorageDir()}
              title={`在文件管理器中打开 ${storageInfo?.root_dir ?? "~/ai-workbench"}`}
              className="w-full text-left flex items-center justify-between gap-1.5 rounded-lg bg-white border border-slate-200/80 px-2 py-1 font-mono text-[10px] text-slate-600 hover:border-blue-300 hover:text-blue-700 transition"
            >
              <span className="truncate">{storageInfo?.root_dir ?? "~/ai-workbench"}</span>
              <ExternalLink className="w-3 h-3 shrink-0 opacity-60" />
            </button>
          </div>
        )}
      </aside>

      {/* 右侧主容器 */}
      <div className="flex-1 min-w-0 flex flex-col overflow-hidden">
        <header className="h-14 shrink-0 bg-white/95 backdrop-blur-xs border-b border-slate-200/90 px-5 flex items-center justify-between gap-4">
          <div className="flex items-center gap-2.5 min-w-0">
            <activeNav.icon className="w-4 h-4 text-blue-600 shrink-0" />
            <div className="min-w-0">
              <div className="text-sm font-semibold text-slate-900 leading-tight truncate">
                {activeNav.label}
              </div>
              <div className="text-[11px] text-slate-400 leading-tight truncate hidden sm:block">
                {activeNav.subtitle}
              </div>
            </div>
          </div>

          <div className="flex items-center gap-2 shrink-0">
            {/* 全局后台任务中心胶囊 */}
            <div className="relative" ref={taskPopoverRef}>
              <button
                type="button"
                onClick={() => {
                  setTaskPopoverOpen((v) => !v);
                  void refreshTasks();
                }}
                title="查看全局后台任务（需求导入、造数规划/执行、批量测试）"
                className={`inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-[11px] font-medium transition ${
                  activeTasksCount > 0
                    ? "border-blue-200 bg-blue-50 text-blue-700 hover:bg-blue-100"
                    : failedImportsCount > 0
                      ? "border-rose-200 bg-rose-50 text-rose-700 hover:bg-rose-100"
                      : "border-slate-200 bg-slate-50 text-slate-600 hover:bg-slate-100"
                }`}
              >
                {activeTasksCount > 0 ? (
                  <>
                    <Loader2 className="w-3 h-3 animate-spin text-blue-600" />
                    <span>{activeTasksCount} 项运行中</span>
                  </>
                ) : (
                  <>
                    <Activity className="w-3 h-3" />
                    <span className="hidden sm:inline">
                      {failedImportsCount > 0 ? `任务 (${failedImportsCount} 失败)` : "后台任务"}
                    </span>
                  </>
                )}
              </button>

              {taskPopoverOpen && (
                <div className="absolute right-0 mt-2 w-96 max-w-[90vw] rounded-2xl border border-slate-200 bg-white shadow-2xl z-50 overflow-hidden">
                  <div className="px-4 py-3 border-b border-slate-100 bg-slate-50/70 flex items-center justify-between">
                    <div className="text-xs font-semibold text-slate-900 flex items-center gap-1.5">
                      <Activity className="w-3.5 h-3.5 text-blue-600" />
                      全局后台任务中心
                    </div>
                    <span className="text-[11px] text-slate-500">
                      {activeTasksCount > 0 ? `${activeTasksCount} 项进行中` : "当前空闲"}
                    </span>
                  </div>
                  <div className="max-h-96 overflow-y-auto divide-y divide-slate-100 text-xs">
                    {activePlanGens.map((pg) => (
                      <div key={pg.requirementId} className="p-3 space-y-1.5 bg-cyan-50/40">
                        <div className="flex items-center justify-between gap-2">
                          <span className="inline-flex items-center gap-1 font-medium text-cyan-900">
                            <Loader2 className="w-3 h-3 animate-spin text-cyan-600" />
                            AI 规划造数方案
                          </span>
                          <span className="font-mono font-semibold text-cyan-700">
                            {pg.percent}%
                          </span>
                        </div>
                        <div className="w-full h-1.5 rounded-full bg-white overflow-hidden">
                          <div
                            className="h-full bg-cyan-600 rounded-full transition-all"
                            style={{ width: `${Math.max(pg.percent, 5)}%` }}
                          />
                        </div>
                        <div className="flex items-center justify-between gap-2">
                          <span className="text-[11px] text-slate-600 truncate">{pg.message}</span>
                          <button
                            type="button"
                            onClick={() => {
                              navigateTo("requirements");
                              setTaskPopoverOpen(false);
                            }}
                            className="text-[11px] text-blue-600 hover:underline shrink-0"
                          >
                            查看
                          </button>
                        </div>
                      </div>
                    ))}

                    {runningPlans.map((plan) => (
                      <div key={plan.id} className="p-3 space-y-1.5 bg-blue-50/30">
                        <div className="flex items-center justify-between gap-2">
                          <span className="inline-flex items-center gap-1 font-medium text-slate-900 truncate">
                            <Loader2 className="w-3 h-3 animate-spin text-blue-600 shrink-0" />
                            <span className="truncate">造数执行：{plan.name}</span>
                          </span>
                          <span className="font-mono text-[11px] text-blue-700 shrink-0">
                            {plan.ready_items}/{plan.total_items}
                          </span>
                        </div>
                        <div className="flex items-center justify-between gap-2">
                          <button
                            type="button"
                            onClick={() => {
                              navigateTo("requirements");
                              setTaskPopoverOpen(false);
                            }}
                            className="text-[11px] text-blue-600 hover:underline"
                          >
                            前往查看轨迹
                          </button>
                          <button
                            type="button"
                            onClick={() => {
                              void adapter.testData.cancelPlan(plan.id).then(() => {
                                pushToast("info", `已中止造数任务「${plan.name}」`);
                                void refreshTasks();
                              });
                            }}
                            className="inline-flex items-center gap-1 rounded border border-rose-200 bg-rose-50 px-2 py-0.5 text-[10px] font-medium text-rose-700 hover:bg-rose-100"
                          >
                            <Square className="w-2.5 h-2.5 fill-current" />
                            中止
                          </button>
                        </div>
                      </div>
                    ))}

                    {runningBatches.map((b) => {
                      const pct =
                        b.total_items > 0
                          ? Math.round((b.completed_items / b.total_items) * 100)
                          : 0;
                      return (
                        <div key={b.id} className="p-3 space-y-1.5 bg-blue-50/30">
                          <div className="flex items-center justify-between gap-2">
                            <span className="inline-flex items-center gap-1 font-medium text-slate-900 truncate">
                              <Loader2 className="w-3 h-3 animate-spin text-blue-600 shrink-0" />
                              <span className="truncate">批量测试：{b.name}</span>
                            </span>
                            <span className="font-mono text-[11px] text-blue-700 shrink-0">
                              {b.completed_items}/{b.total_items} ({pct}%)
                            </span>
                          </div>
                          <div className="w-full h-1.5 rounded-full bg-slate-100 overflow-hidden">
                            <div
                              className="h-full bg-blue-600 rounded-full transition-all"
                              style={{ width: `${Math.max(pct, 4)}%` }}
                            />
                          </div>
                          <div className="flex items-center justify-between gap-2">
                            <button
                              type="button"
                              onClick={() => {
                                navigateTo("test-runs");
                                setTaskPopoverOpen(false);
                              }}
                              className="text-[11px] text-blue-600 hover:underline"
                            >
                              前往测试控制台
                            </button>
                            <button
                              type="button"
                              onClick={() => {
                                void adapter.testRuns.cancelBatch(b.id).then(() => {
                                  pushToast("info", `已中止批量测试「${b.name}」`);
                                  void refreshTasks();
                                });
                              }}
                              className="inline-flex items-center gap-1 rounded border border-rose-200 bg-rose-50 px-2 py-0.5 text-[10px] font-medium text-rose-700 hover:bg-rose-100"
                            >
                              <Square className="w-2.5 h-2.5 fill-current" />
                              中止
                            </button>
                          </div>
                        </div>
                      );
                    })}

                    {importJobs.slice(0, 5).map((job) => {
                      const running = job.state === "queued" || job.state === "running";
                      return (
                        <div key={job.id} className="p-3 space-y-1">
                          <div className="flex items-center justify-between gap-2">
                            <span className="inline-flex items-center gap-1.5 min-w-0 font-medium text-slate-800">
                              {running ? (
                                <Loader2 className="w-3 h-3 animate-spin text-blue-600 shrink-0" />
                              ) : job.state === "succeeded" ? (
                                <CheckCircle2 className="w-3 h-3 text-emerald-600 shrink-0" />
                              ) : (
                                <XCircle className="w-3 h-3 text-rose-500 shrink-0" />
                              )}
                              <span className="truncate">{job.source_ref}</span>
                            </span>
                            <span className="font-mono text-[11px] text-slate-500 shrink-0">
                              {job.progress_percent}%
                            </span>
                          </div>
                          <div className="flex items-center justify-between gap-2">
                            <span className="text-[11px] text-slate-500 truncate">
                              {job.progress_message || job.error_message || job.stage}
                            </span>
                            <button
                              type="button"
                              onClick={() => {
                                navigateTo("requirements");
                                setTaskPopoverOpen(false);
                              }}
                              className="text-[11px] text-blue-600 hover:underline shrink-0"
                            >
                              打开
                            </button>
                          </div>
                        </div>
                      );
                    })}

                    {activeTasksCount === 0 && importJobs.length === 0 && (
                      <div className="py-8 text-center text-slate-400">
                        暂无后台异步任务记录
                      </div>
                    )}
                  </div>
                </div>
              )}
            </div>

            {/* 模型状态胶囊 */}
            <button
              type="button"
              onClick={() => navigateTo("models")}
              title="查看或切换默认大模型"
              className={`hidden md:inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-[11px] font-medium transition ${
                defaultModel
                  ? "border-slate-200 bg-slate-50 text-slate-700 hover:bg-slate-100"
                  : "border-amber-200 bg-amber-50 text-amber-800 hover:bg-amber-100"
              }`}
            >
              {defaultModel ? (
                <>
                  <Cpu className="w-3 h-3 text-blue-600" />
                  <span className="max-w-[140px] truncate">{defaultModel.model_name}</span>
                </>
              ) : (
                <>
                  <AlertCircle className="w-3 h-3 text-amber-600" />
                  未配置模型
                </>
              )}
            </button>

            {/* 飞书机器人在线胶囊 */}
            <button
              type="button"
              onClick={() => navigateTo("feishu-bots")}
              title="管理飞书机器人与长连接"
              className={`hidden lg:inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-[11px] font-medium transition ${
                onlineBotsCount > 0
                  ? "border-emerald-200 bg-emerald-50 text-emerald-800 hover:bg-emerald-100"
                  : "border-slate-200 bg-slate-50 text-slate-600 hover:bg-slate-100"
              }`}
            >
              <span
                className={`w-1.5 h-1.5 rounded-full ${
                  onlineBotsCount > 0 ? "bg-emerald-500 animate-pulse" : "bg-slate-400"
                }`}
              />
              <Bot className="w-3 h-3" />
              <span>
                飞书 {onlineBotsCount}/{feishuBots.length}
              </span>
            </button>

            {/* 全局 Agent 对话抽屉唤起按钮 */}
            {section !== "chat" && (
              <button
                type="button"
                onClick={() => setChatDrawerOpen(true)}
                className="relative inline-flex items-center gap-2 rounded-xl bg-blue-600 px-3.5 py-1.5 text-xs font-medium text-white hover:bg-blue-700 shadow-xs transition"
              >
                {unreadChatPing && (
                  <span className="absolute -top-1 -right-1 w-2.5 h-2.5 rounded-full bg-emerald-400 ring-2 ring-white" />
                )}
                <PanelRightOpen className="w-3.5 h-3.5" />
                <span>全局对话</span>
                {activeAgent && (
                  <span className="hidden sm:inline rounded-md bg-blue-500/80 px-1.5 py-0.2 text-[10px]">
                    {activeAgent.name}
                  </span>
                )}
                <kbd className="rounded bg-blue-700/80 px-1 py-0.2 text-[10px] font-mono">⌘J</kbd>
              </button>
            )}
          </div>
        </header>

        <main className="flex-1 min-h-0 overflow-y-auto p-5 lg:p-6">
          {visitedSections.chat && (
            <div className={section === "chat" ? "h-full min-h-[520px]" : "hidden"}>
              <AgentChatPanel
                agents={agents}
                feishuBots={feishuBots}
                selectedAgentId={selectedAgentId}
                onSelectAgent={setSelectedAgentId}
                onNavigate={navigateTo}
              />
            </div>
          )}
          {visitedSections.devices && (
            <div className={section === "devices" ? "" : "hidden"}>
              <DevicesFeature />
            </div>
          )}
          {visitedSections.requirements && (
            <div className={section === "requirements" ? "" : "hidden"}>
              <RequirementsFeature
                requirements={requirements}
                agents={agents}
                feishuBots={feishuBots}
                onRefreshGlobal={refreshGlobal}
                onRunWebCases={handleRunWebCases}
                onOpenTestRun={(runId) => {
                  setFocusedRunId(runId || null);
                  navigateTo("test-runs");
                }}
              />
            </div>
          )}
          {visitedSections["test-runs"] && (
            <div className={section === "test-runs" ? "" : "hidden"}>
              <TestRunsFeature
                requirements={requirements}
                agents={agents}
                initialRunId={focusedRunId}
              />
            </div>
          )}
          {visitedSections.agents && (
            <div className={section === "agents" ? "" : "hidden"}>
              <AgentsFeature
                agents={agents}
                skills={skills}
                mcps={mcps}
                models={models}
                feishuBots={feishuBots}
                onRefreshGlobal={refreshGlobal}
                onOpenAgentChat={handleOpenAgentChat}
              />
            </div>
          )}
          {visitedSections.skills && (
            <div className={section === "skills" ? "" : "hidden"}>
              <SkillsFeature skills={skills} onRefreshGlobal={refreshGlobal} />
            </div>
          )}
          {visitedSections["mcp-servers"] && (
            <div className={section === "mcp-servers" ? "" : "hidden"}>
              <McpServersFeature servers={mcps} onRefreshGlobal={refreshGlobal} />
            </div>
          )}
          {visitedSections["feishu-bots"] && (
            <div className={section === "feishu-bots" ? "" : "hidden"}>
              <FeishuBotsFeature
                agents={agents}
                bots={feishuBots}
                onRefreshGlobal={refreshGlobal}
                onOpenAgentChat={handleOpenAgentChat}
              />
            </div>
          )}
          {visitedSections.models && (
            <div className={section === "models" ? "" : "hidden"}>
              <ModelsFeature models={models} onRefreshGlobal={refreshGlobal} />
            </div>
          )}
        </main>
      </div>

      {/* 全局可随时唤起/收起的右侧 Agent 对话抽屉 */}
      <GlobalAgentDrawer
        open={chatDrawerOpen}
        onClose={() => setChatDrawerOpen(false)}
        agents={agents}
        feishuBots={feishuBots}
        selectedAgentId={selectedAgentId}
        onSelectAgent={setSelectedAgentId}
        onNavigate={navigateTo}
      />

      {/* Cmd/Ctrl+K 命令面板（支持键盘上下选择，同时支持搜索模块与直达任意 Agent 对话） */}
      {paletteOpen && (
        <div
          role="dialog"
          aria-modal="true"
          aria-label="快速跳转与切换 Agent"
          className="fixed inset-0 z-50 bg-slate-900/40 backdrop-blur-[1px] flex items-start justify-center pt-20 px-4"
          onClick={() => setPaletteOpen(false)}
        >
          <div
            className="animate-modal-in w-full max-w-lg rounded-2xl border border-slate-200 bg-white shadow-2xl overflow-hidden"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="flex items-center gap-2.5 border-b border-slate-100 px-4 py-3">
              <Search className="w-4 h-4 text-slate-400" />
              <input
                ref={paletteInputRef}
                value={paletteQuery}
                onChange={(e) => {
                  setPaletteQuery(e.target.value);
                  setPaletteIndex(0);
                }}
                onKeyDown={(e) => {
                  if (e.key === "ArrowDown") {
                    e.preventDefault();
                    setPaletteIndex((i) =>
                      paletteEntries.length === 0 ? 0 : (i + 1) % paletteEntries.length,
                    );
                  } else if (e.key === "ArrowUp") {
                    e.preventDefault();
                    setPaletteIndex((i) =>
                      paletteEntries.length === 0
                        ? 0
                        : (i - 1 + paletteEntries.length) % paletteEntries.length,
                    );
                  } else if (e.key === "Enter" && paletteEntries[paletteIndex]) {
                    e.preventDefault();
                    executePaletteEntry(paletteEntries[paletteIndex]);
                  }
                }}
                placeholder="输入模块名或 Agent 名称快速跳转（↑↓ 移动，Enter 确认）..."
                className="flex-1 text-sm text-slate-900 outline-none"
              />
              <kbd className="rounded border border-slate-200 bg-slate-50 px-1.5 py-0.5 text-[10px] font-mono text-slate-400">
                ESC
              </kbd>
            </div>
            <div className="max-h-80 overflow-y-auto p-2 space-y-0.5">
              {paletteEntries.length === 0 ? (
                <div className="py-8 text-center text-xs text-slate-400">无匹配的模块或 Agent</div>
              ) : (
                paletteEntries.map((entry, idx) => (
                  <button
                    key={entry.key}
                    type="button"
                    onMouseEnter={() => setPaletteIndex(idx)}
                    onClick={() => executePaletteEntry(entry)}
                    className={`w-full flex items-center justify-between rounded-xl px-3 py-2 text-left text-sm transition ${
                      idx === paletteIndex
                        ? "bg-blue-50 text-blue-700 font-medium"
                        : "text-slate-700 hover:bg-slate-50"
                    }`}
                  >
                    <span className="truncate">{entry.label}</span>
                    <span className="text-[11px] text-slate-400 shrink-0 ml-2">{entry.badge}</span>
                  </button>
                ))
              )}
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

export function WorkbenchApp() {
  return (
    <ToastProvider>
      <BackgroundTasksProvider>
        <WorkbenchShell />
      </BackgroundTasksProvider>
    </ToastProvider>
  );
}
