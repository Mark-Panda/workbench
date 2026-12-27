import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import {
  LayoutDashboard,
  Inbox,
  FileText,
  FlaskConical,
  ShieldCheck,
  LogOut,
  KeyRound,
  MailPlus,
  Building2,
  FolderKanban,
  Laptop,
  Bot,
  Cpu,
  Smartphone,
  Server,
  Sparkles,
  BookOpen,
  Plug,
  Brain,
  Activity,
  Settings,
  Search,
  Cloud,
  ArrowLeftRight,
} from "lucide-react";
import { ApiClientError, WorkbenchApiClient } from "../lib/apiClient";
import type {
  AccountMe,
  LoginResult,
  MyPermissions,
  ProjectSummary,
} from "../lib/types";
import type { CloudEndpointsState } from "../platform/PlatformAdapter";
import { usePlatformAdapter } from "../platform/PlatformContext";
import { AuthPage } from "../features/auth/AuthPage";
import { CloudEndpointModal } from "../features/cloud-connection/CloudEndpointModal";
import { RequirementsFeature } from "../features/requirements/RequirementsFeature";
import { TestRunsFeature } from "../features/test-runs/TestRunsFeature";
import { DeliveryFeature } from "../features/delivery/DeliveryFeature";
import { LocalEdgeFeature } from "../features/desktop-edge/LocalEdgeFeature";
import { PersonalFeishuBotFeature } from "../features/feishu-bot/PersonalFeishuBotFeature";
import { ModelManagementFeature } from "../features/models/ModelManagementFeature";
import { DeviceManagementFeature } from "../features/devices/DeviceManagementFeature";
import { EdgeNodesFeature } from "../features/devices/EdgeNodesFeature";
import { AgentsFeature } from "../features/ai-hub/AgentsFeature";
import { AgentTracesFeature } from "../features/ai-hub/AgentTracesFeature";
import { SkillsFeature } from "../features/ai-hub/SkillsFeature";
import { McpServersFeature } from "../features/ai-hub/McpServersFeature";
import { MemoriesFeature } from "../features/memories/MemoriesFeature";
import { OverviewFeature } from "../features/workspace/OverviewFeature";
import { InboxFeature } from "../features/workspace/InboxFeature";
import { SystemSettingsFeature } from "../features/workspace/SystemSettingsFeature";

type NavSection =
  | "overview"
  | "inbox"
  | "test-runs"
  | "requirements"
  | "delivery"
  | "agents"
  | "skills"
  | "mcp-servers"
  | "memories"
  | "agent-traces"
  | "model-management"
  | "devices"
  | "edge-nodes"
  | "local-edge"
  | "settings"
  | "feishu-bot"
  | "my-permissions";

interface CommandOption {
  section: NavSection;
  label: string;
  group: string;
  keywords: string;
}

export function WorkbenchApp() {
  const adapter = usePlatformAdapter();
  const api = useMemo(() => new WorkbenchApiClient(adapter), [adapter]);

  const [booting, setBooting] = useState(true);
  const [account, setAccount] = useState<AccountMe | null>(null);
  const [selectedTenantId, setSelectedTenantId] = useState<string | null>(null);
  const [projects, setProjects] = useState<ProjectSummary[]>([]);
  const [selectedProjectId, setSelectedProjectId] = useState<string | null>(null);
  const [permissions, setPermissions] = useState<MyPermissions | null>(null);
  const [section, setSection] = useState<NavSection>("test-runs");
  const [focusedEdgeAgentId, setFocusedEdgeAgentId] = useState<string | null>(null);
  const [focusedTraceRunId, setFocusedTraceRunId] = useState<string | null>(null);
  const [inboxCount, setInboxCount] = useState(0);

  // Command Palette (Cmd/Ctrl+K)
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [paletteQuery, setPaletteQuery] = useState("");
  const [paletteIndex, setPaletteIndex] = useState(0);
  const paletteInputRef = useRef<HTMLInputElement | null>(null);

  // Invitation modal/panel for verified users waiting for membership or joining another tenant
  const [inviteCode, setInviteCode] = useState("");
  const [inviteBusy, setInviteBusy] = useState(false);
  const [inviteFeedback, setInviteFeedback] = useState<string | null>(null);
  const [showInviteModal, setShowInviteModal] = useState(false);

  // 桌面端云端连接地址管理与环境切换状态
  const [cloudState, setCloudState] = useState<CloudEndpointsState | null>(null);
  const [cloudModalOpen, setCloudModalOpen] = useState(false);
  const [cloudEpoch, setCloudEpoch] = useState(0);

  const activeCloudProfile = useMemo(() => {
    if (!cloudState) {
      return null;
    }
    return (
      cloudState.profiles.find((p) => p.id === cloudState.active_profile_id) ??
      cloudState.profiles[0] ??
      null
    );
  }, [cloudState]);

  const handleCloudStateChanged = useCallback(
    (next: CloudEndpointsState, switchedActive: boolean) => {
      setCloudState(next);
      if (switchedActive) {
        // 切换云端地址时立即清理当前内存态会话、租户、项目与权限上下文，再由新环境命名空间重新校验登录态
        setAccount(null);
        setSelectedTenantId(null);
        setProjects([]);
        setSelectedProjectId(null);
        setPermissions(null);
        setInboxCount(0);
        setPaletteOpen(false);
        setBooting(true);
        setCloudEpoch((n) => n + 1);
      }
    },
    [],
  );

  // 会话刷新彻底失效时自动返回登录页，避免页面停留在 401 死态
  useEffect(() => {
    api.setOnSessionExpired(() => {
      setAccount(null);
    });
    return () => api.setOnSessionExpired(null);
  }, [api]);

  // 启动或切换云端地址时恢复会话：先同步桌面端已持久化的云端地址，再按当前环境命名空间校验登录态（严禁 localStorage）
  useEffect(() => {
    let active = true;
    void (async () => {
      try {
        if (adapter.cloudConnection) {
          try {
            const endpoints = await adapter.cloudConnection.getEndpoints();
            if (active) {
              setCloudState(endpoints);
            }
          } catch {
            // 读取云端配置失败时保留默认本地地址
          }
        }
        if (adapter.runtimeType === "desktop") {
          const existingToken = await adapter.auth.getAccessToken();
          if (existingToken) {
            try {
              const me = await api.getMe();
              if (active) {
                setAccount(me);
                setSelectedTenantId(me.tenants[0]?.tenant_id ?? null);
                return;
              }
            } catch {
              await adapter.auth.setAccessToken(null);
            }
          }
        }
        const refreshed = await api.tryRefresh();
        if (!active) {
          return;
        }
        if (refreshed) {
          setAccount({ user: refreshed.user, tenants: refreshed.tenants });
          setSelectedTenantId(refreshed.tenants[0]?.tenant_id ?? null);
        }
      } catch {
        // 网络不可达或凭据库异常时直接降级展示登录页，严禁卡死在白屏/加载态
      } finally {
        if (active) {
          setBooting(false);
        }
      }
    })();
    return () => {
      active = false;
    };
  }, [adapter, api, cloudEpoch]);

  // 租户变化时重新拉取当前用户实际有成员资格的项目清单，清空旧项目上下文
  useEffect(() => {
    if (!account || !selectedTenantId) {
      setProjects([]);
      setSelectedProjectId(null);
      setPermissions(null);
      setInboxCount(0);
      return;
    }
    const controller = new AbortController();
    setProjects([]);
    setSelectedProjectId(null);
    setPermissions(null);

    void (async () => {
      try {
        const items = await api.listProjects(selectedTenantId, controller.signal);
        if (!controller.signal.aborted) {
          setProjects(items);
          setSelectedProjectId(items[0]?.id ?? null);
        }
      } catch {
        if (!controller.signal.aborted) {
          setProjects([]);
          setSelectedProjectId(null);
        }
      }
    })();

    return () => controller.abort();
  }, [account, selectedTenantId, api]);

  // 项目变化时立即拉取当前用户在该项目的实时有效权限模板
  useEffect(() => {
    if (!selectedProjectId) {
      setPermissions(null);
      return;
    }
    const controller = new AbortController();
    setPermissions(null);
    void (async () => {
      try {
        const myPerms = await api.getMyPermissions(selectedProjectId, controller.signal);
        if (!controller.signal.aborted) {
          setPermissions(myPerms);
        }
      } catch {
        if (!controller.signal.aborted) {
          setPermissions(null);
        }
      }
    })();
    return () => controller.abort();
  }, [selectedProjectId, api]);

  // 拉取受控待办角标计数（仅统计当前用户有权处理的事项）
  useEffect(() => {
    if (!account || !selectedTenantId) {
      setInboxCount(0);
      return;
    }
    const controller = new AbortController();
    void (async () => {
      try {
        const data = await api.getUnifiedInbox(
          selectedTenantId,
          selectedProjectId,
          controller.signal,
        );
        if (!controller.signal.aborted) {
          setInboxCount(data.total_count);
        }
      } catch {
        if (!controller.signal.aborted) {
          setInboxCount(0);
        }
      }
    })();
    return () => controller.abort();
  }, [account, selectedTenantId, selectedProjectId, api]);

  const activeProject = projects.find((p) => p.id === selectedProjectId) ?? null;
  const activeTenant = account?.tenants.find((t) => t.tenant_id === selectedTenantId) ?? null;
  const isTenantAdmin =
    activeTenant?.tenant_role === "owner" || activeTenant?.tenant_role === "admin";
  const canManageMembers = Boolean(permissions?.permissions.includes("project.members.manage"));
  const canManagePermissions = Boolean(
    permissions?.permissions.includes("project.permissions.manage"),
  );
  const canOpenSettings = Boolean(
    selectedTenantId && (isTenantAdmin || (activeProject && (canManageMembers || canManagePermissions))),
  );

  // 仅包含当前用户有权访问的命令面板路由项（严禁暴露无权入口）
  const authorizedCommands = useMemo<CommandOption[]>(() => {
    if (!account || !selectedTenantId) {
      return [];
    }
    const items: CommandOption[] = [];
    if (activeProject) {
      items.push({
        section: "overview",
        label: "工作台概览",
        group: "快捷视图",
        keywords: "overview dashboard 概览 统计",
      });
    }
    items.push({
      section: "inbox",
      label: "我的待办",
      group: "快捷视图",
      keywords: "inbox todo 待办 介入 审批",
    });
    if (activeProject) {
      items.push(
        {
          section: "requirements",
          label: "飞书需求与用例",
          group: "业务工作台",
          keywords: "prd feishu base 需求 用例 基线",
        },
        {
          section: "test-runs",
          label: "测试运行与报告",
          group: "业务工作台",
          keywords: "test run report 回归 测试 运行",
        },
        {
          section: "delivery",
          label: "交付与质量",
          group: "业务工作台",
          keywords: "delivery release gate 交付 门禁 发布",
        },
        {
          section: "agents",
          label: "Agent 智能体",
          group: "AI 能力",
          keywords: "agent studio ai 智能体 调试",
        },
        {
          section: "skills",
          label: "SKILL 技能库",
          group: "AI 能力",
          keywords: "skill markdown sop 技能",
        },
        {
          section: "mcp-servers",
          label: "MCP 服务",
          group: "AI 能力",
          keywords: "mcp tool server 工具 策略",
        },
        {
          section: "memories",
          label: "长期记忆库",
          group: "AI 能力",
          keywords: "memory long term vector bm25 rrf 记忆 经验 规范",
        },
      );
    } else if (selectedTenantId) {
      items.push({
        section: "memories",
        label: "长期记忆库",
        group: "AI 能力",
        keywords: "memory long term vector bm25 rrf 记忆 经验 规范",
      });
    }
    if (activeProject) {
      items.push({
        section: "agent-traces",
        label: "链路追踪",
        group: "AI 能力",
        keywords: "trace span flamegraph mcp approval kv cache loop breaker 链路 追踪 火焰图 审批",
      });
    }
    if (isTenantAdmin) {
      items.push({
        section: "model-management",
        label: "模型管理",
        group: "AI 能力",
        keywords: "llm model provider routing 模型 供应商 路由",
      });
    }
    if (activeProject) {
      items.push({
        section: "devices",
        label: "设备管理",
        group: "设备资源",
        keywords: "device android ios web 设备 纳管 迁移",
      });
    }
    items.push({
      section: "edge-nodes",
      label: "边缘节点",
      group: "设备资源",
      keywords: "edge agent node token 边缘 节点 令牌",
    });
    if (adapter.supportsLocalEdge && adapter.localEdge) {
      items.push({
        section: "local-edge",
        label: "本机边缘控制",
        group: "桌面本机边缘",
        keywords: "local edge desktop 本机 桌面",
      });
    }
    if (canOpenSettings) {
      items.push({
        section: "settings",
        label: "系统设置与安全治理",
        group: "系统",
        keywords: "settings members permissions audit invitation 设置 成员 权限 审计 邀请",
      });
    }
    items.push({
      section: "feishu-bot",
      label: "个人飞书机器人",
      group: "个人账号",
      keywords: "feishu bot 飞书 机器人 通知",
    });
    if (activeProject) {
      items.push({
        section: "my-permissions",
        label: "我的权限",
        group: "个人账号",
        keywords: "permissions rbac 权限",
      });
    }
    return items;
  }, [account, selectedTenantId, activeProject, isTenantAdmin, adapter, canOpenSettings]);

  const filteredCommands = useMemo(() => {
    const q = paletteQuery.trim().toLowerCase();
    if (!q) {
      return authorizedCommands;
    }
    return authorizedCommands.filter(
      (c) =>
        c.label.toLowerCase().includes(q) ||
        c.group.toLowerCase().includes(q) ||
        c.keywords.toLowerCase().includes(q),
    );
  }, [authorizedCommands, paletteQuery]);

  // Global Cmd/Ctrl+K shortcut
  useEffect(() => {
    function onKeyDown(e: KeyboardEvent) {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        if (!account || !selectedTenantId) {
          return;
        }
        e.preventDefault();
        setPaletteOpen((open) => !open);
        setPaletteQuery("");
        setPaletteIndex(0);
      } else if (e.key === "Escape") {
        setPaletteOpen(false);
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [account, selectedTenantId]);

  useEffect(() => {
    if (paletteOpen) {
      setTimeout(() => paletteInputRef.current?.focus(), 0);
    }
  }, [paletteOpen]);

  const handleNavigate = useCallback((target: string) => {
    setSection(target as NavSection);
    setPaletteOpen(false);
  }, []);

  const handleAuthenticated = useCallback((result: LoginResult) => {
    setAccount({ user: result.user, tenants: result.tenants });
    setSelectedTenantId(result.tenants[0]?.tenant_id ?? null);
    setSection("test-runs");
  }, []);

  async function handleLogout() {
    await api.logout();
    setAccount(null);
    setSelectedTenantId(null);
    setProjects([]);
    setSelectedProjectId(null);
    setPermissions(null);
    setInboxCount(0);
    setPaletteOpen(false);
  }

  async function handleAcceptInvitation(e: FormEvent) {
    e.preventDefault();
    setInviteBusy(true);
    setInviteFeedback(null);
    try {
      const res = await api.acceptInvitation(inviteCode);
      setInviteCode("");
      const updated = await api.getMe();
      setAccount(updated);
      setSelectedTenantId(res.tenant_id);
      setShowInviteModal(false);
      setInviteFeedback("邀请已接受，已为您刷新授权项目清单。");
    } catch (err) {
      setInviteFeedback(err instanceof ApiClientError ? err.message : "邀请码无效或已过期");
    } finally {
      setInviteBusy(false);
    }
  }

  if (booting) {
    return (
      <div className="min-h-screen bg-slate-50 flex items-center justify-center text-sm text-slate-500">
        正在校验会话状态...
      </div>
    );
  }

  if (!account) {
    return (
      <>
        <AuthPage
          key={cloudEpoch}
          api={api}
          onAuthenticated={handleAuthenticated}
          activeCloudProfile={activeCloudProfile}
          onOpenCloudConfig={adapter.cloudConnection ? () => setCloudModalOpen(true) : undefined}
        />
        {adapter.cloudConnection && (
          <CloudEndpointModal
            open={cloudModalOpen}
            bridge={adapter.cloudConnection}
            state={cloudState}
            onClose={() => setCloudModalOpen(false)}
            onStateChanged={handleCloudStateChanged}
          />
        )}
      </>
    );
  }

  function navBtnClass(target: NavSection): string {
    return `w-full flex items-center justify-between gap-2 rounded-lg px-2.5 py-1.5 text-sm transition disabled:opacity-40 ${
      section === target
        ? "bg-blue-50 text-blue-700 font-medium"
        : "text-slate-700 hover:bg-slate-100"
    }`;
  }

  return (
    <div className="min-h-screen bg-slate-50 text-slate-900 flex">
      {/* 左侧导航栏（严格按权限裁剪：仅展示当前用户有权操作的已实现模块） */}
      <aside className="w-64 shrink-0 bg-white border-r border-slate-200 flex flex-col">
        <div className="p-4 border-b border-slate-100 space-y-3">
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <div className="w-7 h-7 rounded-lg bg-blue-600 text-white flex items-center justify-center">
                <ShieldCheck className="w-4 h-4" />
              </div>
              <div>
                <div className="text-sm font-semibold text-slate-900 leading-tight">
                  AI Workbench
                </div>
                <div className="text-[11px] text-slate-500">AI 研发测试工作台</div>
              </div>
            </div>
          </div>

          {adapter.cloudConnection && activeCloudProfile && (
            <button
              type="button"
              onClick={() => setCloudModalOpen(true)}
              aria-label="配置和切换云端连接地址"
              className="w-full flex items-center justify-between gap-2 rounded-lg border border-blue-200/80 bg-blue-50/50 px-2.5 py-2 text-left hover:bg-blue-50 transition"
            >
              <div className="min-w-0 flex items-center gap-2">
                <Cloud className="w-3.5 h-3.5 text-blue-600 shrink-0" />
                <div className="min-w-0">
                  <div className="text-[11px] font-semibold text-slate-800 truncate">
                    {activeCloudProfile.name}
                  </div>
                  <div className="text-[10px] font-mono text-slate-500 truncate">
                    {activeCloudProfile.api_base_url}
                  </div>
                </div>
              </div>
              <span className="inline-flex items-center gap-0.5 text-[11px] font-medium text-blue-600 shrink-0">
                <ArrowLeftRight className="w-3 h-3" />
                切换
              </span>
            </button>
          )}

          {selectedTenantId && (
            <button
              type="button"
              onClick={() => {
                setPaletteOpen(true);
                setPaletteQuery("");
                setPaletteIndex(0);
              }}
              aria-label="打开快捷命令面板"
              className="w-full flex items-center justify-between rounded-lg border border-slate-200 bg-slate-50 px-2.5 py-1.5 text-xs text-slate-500 hover:bg-slate-100"
            >
              <span className="inline-flex items-center gap-1.5">
                <Search className="w-3.5 h-3.5" />
                快速跳转模块...
              </span>
              <kbd className="rounded border border-slate-300 bg-white px-1.5 py-0.5 text-[10px] font-mono text-slate-500">
                ⌘K
              </kbd>
            </button>
          )}

          {account.tenants.length > 0 && (
            <div className="space-y-2">
              <label className="block text-[11px] font-medium text-slate-500">
                <span className="inline-flex items-center gap-1 mb-1">
                  <Building2 className="w-3 h-3" /> 所属租户
                </span>
                <select
                  aria-label="选择租户"
                  value={selectedTenantId ?? ""}
                  onChange={(e) => setSelectedTenantId(e.target.value)}
                  className="w-full rounded-md border border-slate-200 bg-slate-50 px-2 py-1.5 text-xs text-slate-800"
                >
                  {account.tenants.map((t) => (
                    <option key={t.tenant_id} value={t.tenant_id}>
                      {t.name}
                    </option>
                  ))}
                </select>
              </label>

              <label className="block text-[11px] font-medium text-slate-500">
                <span className="inline-flex items-center gap-1 mb-1">
                  <FolderKanban className="w-3 h-3" /> 项目空间
                </span>
                <select
                  aria-label="选择项目"
                  value={selectedProjectId ?? ""}
                  onChange={(e) => setSelectedProjectId(e.target.value)}
                  disabled={projects.length === 0}
                  className="w-full rounded-md border border-slate-200 bg-slate-50 px-2 py-1.5 text-xs text-slate-800 disabled:opacity-60"
                >
                  {projects.length === 0 ? (
                    <option value="">暂无有权访问的项目</option>
                  ) : (
                    projects.map((p) => (
                      <option key={p.id} value={p.id}>
                        {p.name} ({p.project_role})
                      </option>
                    ))
                  )}
                </select>
              </label>
            </div>
          )}
        </div>

        <nav className="flex-1 p-3 space-y-1 overflow-y-auto" aria-label="主导航">
          {/* 快捷视图 */}
          {selectedTenantId && (
            <div className="space-y-0.5 pb-2">
              <button
                type="button"
                disabled={!activeProject}
                onClick={() => setSection("overview")}
                className={navBtnClass("overview")}
              >
                <span className="inline-flex items-center gap-2.5">
                  <LayoutDashboard className="w-4 h-4" />
                  工作台概览
                </span>
              </button>
              <button
                type="button"
                onClick={() => setSection("inbox")}
                className={navBtnClass("inbox")}
              >
                <span className="inline-flex items-center gap-2.5">
                  <Inbox className="w-4 h-4" />
                  我的待办
                </span>
                {inboxCount > 0 && (
                  <span className="rounded-full bg-amber-100 text-amber-800 px-1.5 py-0.5 text-[11px] font-semibold">
                    {inboxCount}
                  </span>
                )}
              </button>
            </div>
          )}

          {/* 业务工作台 */}
          <div className="px-2 py-1 text-[11px] font-semibold text-slate-400 uppercase tracking-wider">
            业务工作台
          </div>
          <button
            type="button"
            disabled={!activeProject}
            onClick={() => setSection("requirements")}
            className={navBtnClass("requirements")}
          >
            <span className="inline-flex items-center gap-2.5">
              <FileText className="w-4 h-4" />
              飞书需求与用例
            </span>
          </button>
          <button
            type="button"
            disabled={!activeProject}
            onClick={() => setSection("test-runs")}
            className={navBtnClass("test-runs")}
          >
            <span className="inline-flex items-center gap-2.5">
              <FlaskConical className="w-4 h-4" />
              测试运行与报告
            </span>
          </button>
          <button
            type="button"
            disabled={!activeProject}
            onClick={() => setSection("delivery")}
            className={navBtnClass("delivery")}
          >
            <span className="inline-flex items-center gap-2.5">
              <ShieldCheck className="w-4 h-4" />
              交付与质量
            </span>
          </button>

          {/* AI 能力 */}
          {selectedTenantId && (
            <>
              <div className="pt-3 px-2 py-1 text-[11px] font-semibold text-slate-400 uppercase tracking-wider">
                AI 能力
              </div>
              {activeProject && (
                <>
                  <button
                    type="button"
                    onClick={() => setSection("agents")}
                    className={navBtnClass("agents")}
                  >
                    <span className="inline-flex items-center gap-2.5">
                      <Sparkles className="w-4 h-4" />
                      Agent 智能体
                    </span>
                  </button>
                  <button
                    type="button"
                    onClick={() => setSection("skills")}
                    className={navBtnClass("skills")}
                  >
                    <span className="inline-flex items-center gap-2.5">
                      <BookOpen className="w-4 h-4" />
                      SKILL 技能库
                    </span>
                  </button>
                  <button
                    type="button"
                    onClick={() => setSection("mcp-servers")}
                    className={navBtnClass("mcp-servers")}
                  >
                    <span className="inline-flex items-center gap-2.5">
                      <Plug className="w-4 h-4" />
                      MCP 服务
                    </span>
                  </button>
                  <button
                    type="button"
                    onClick={() => setSection("agent-traces")}
                    className={navBtnClass("agent-traces")}
                  >
                    <span className="inline-flex items-center gap-2.5">
                      <Activity className="w-4 h-4" />
                      链路追踪
                    </span>
                  </button>
                </>
              )}
              <button
                type="button"
                onClick={() => setSection("memories")}
                className={navBtnClass("memories")}
              >
                <span className="inline-flex items-center gap-2.5">
                  <Brain className="w-4 h-4" />
                  长期记忆库
                </span>
              </button>
              {isTenantAdmin && (
                <button
                  type="button"
                  onClick={() => setSection("model-management")}
                  className={navBtnClass("model-management")}
                >
                  <span className="inline-flex items-center gap-2.5">
                    <Cpu className="w-4 h-4" />
                    模型管理
                  </span>
                </button>
              )}
            </>
          )}

          {/* 设备资源 */}
          {selectedTenantId && (
            <>
              <div className="pt-3 px-2 py-1 text-[11px] font-semibold text-slate-400 uppercase tracking-wider">
                设备资源
              </div>
              <button
                type="button"
                disabled={!activeProject}
                onClick={() => setSection("devices")}
                className={navBtnClass("devices")}
              >
                <span className="inline-flex items-center gap-2.5">
                  <Smartphone className="w-4 h-4" />
                  设备管理
                </span>
              </button>
              <button
                type="button"
                onClick={() => setSection("edge-nodes")}
                className={navBtnClass("edge-nodes")}
              >
                <span className="inline-flex items-center gap-2.5">
                  <Server className="w-4 h-4" />
                  边缘节点
                </span>
              </button>
              {adapter.supportsLocalEdge && adapter.localEdge && (
                <button
                  type="button"
                  onClick={() => setSection("local-edge")}
                  className={navBtnClass("local-edge")}
                >
                  <span className="inline-flex items-center gap-2.5">
                    <Laptop className="w-4 h-4" />
                    本机边缘控制
                  </span>
                </button>
              )}
            </>
          )}

          {/* 系统设置（仅租户管理员或有权管理项目成员/权限者可见） */}
          {canOpenSettings && (
            <>
              <div className="pt-3 px-2 py-1 text-[11px] font-semibold text-slate-400 uppercase tracking-wider">
                系统治理
              </div>
              <button
                type="button"
                onClick={() => setSection("settings")}
                className={navBtnClass("settings")}
              >
                <span className="inline-flex items-center gap-2.5">
                  <Settings className="w-4 h-4" />
                  系统设置
                </span>
              </button>
            </>
          )}
        </nav>

        <div className="p-3 border-t border-slate-100 space-y-1 text-xs">
          <div className="px-2 py-1">
            <div className="font-medium text-slate-900 truncate">{account.user.display_name}</div>
            <div className="text-slate-500 truncate">{account.user.email}</div>
          </div>
          {selectedTenantId && (
            <button
              type="button"
              onClick={() => setSection("feishu-bot")}
              className={`w-full flex items-center gap-2 rounded-md px-2 py-1.5 text-slate-700 hover:bg-slate-100 ${
                section === "feishu-bot" ? "bg-blue-50 text-blue-700 font-medium" : ""
              }`}
            >
              <Bot className="w-3.5 h-3.5" />
              个人飞书机器人
            </button>
          )}
          {activeProject && (
            <button
              type="button"
              onClick={() => setSection("my-permissions")}
              className={`w-full flex items-center gap-2 rounded-md px-2 py-1.5 text-slate-700 hover:bg-slate-100 ${
                section === "my-permissions" ? "bg-slate-100 font-medium" : ""
              }`}
            >
              <KeyRound className="w-3.5 h-3.5" />
              我的权限
            </button>
          )}
          <button
            type="button"
            onClick={() => setShowInviteModal((v) => !v)}
            className="w-full flex items-center gap-2 rounded-md px-2 py-1.5 text-slate-700 hover:bg-slate-100"
          >
            <MailPlus className="w-3.5 h-3.5" />
            接受企业邀请
          </button>
          <button
            type="button"
            onClick={() => void handleLogout()}
            className="w-full flex items-center gap-2 rounded-md px-2 py-1.5 text-rose-700 hover:bg-rose-50"
          >
            <LogOut className="w-3.5 h-3.5" />
            退出登录
          </button>
        </div>
      </aside>

      {/* Cmd/Ctrl+K 命令面板（仅列出当前用户有权访问的模块） */}
      {adapter.cloudConnection && (
        <CloudEndpointModal
          open={cloudModalOpen}
          bridge={adapter.cloudConnection}
          state={cloudState}
          onClose={() => setCloudModalOpen(false)}
          onStateChanged={handleCloudStateChanged}
        />
      )}

      {paletteOpen && (
        <div
          role="dialog"
          aria-modal="true"
          aria-label="快捷命令面板"
          className="fixed inset-0 z-50 bg-slate-900/40 flex items-start justify-center pt-24 px-4"
          onClick={() => setPaletteOpen(false)}
        >
          <div
            className="w-full max-w-lg rounded-xl border border-slate-200 bg-white shadow-xl overflow-hidden"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="flex items-center gap-2 border-b border-slate-100 px-4 py-3">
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
                      filteredCommands.length === 0 ? 0 : (i + 1) % filteredCommands.length,
                    );
                  } else if (e.key === "ArrowUp") {
                    e.preventDefault();
                    setPaletteIndex((i) =>
                      filteredCommands.length === 0
                        ? 0
                        : (i - 1 + filteredCommands.length) % filteredCommands.length,
                    );
                  } else if (e.key === "Enter" && filteredCommands[paletteIndex]) {
                    e.preventDefault();
                    handleNavigate(filteredCommands[paletteIndex].section);
                  }
                }}
                placeholder="输入模块名称快速跳转（仅展示已授权入口）..."
                className="flex-1 text-sm text-slate-900 outline-none"
              />
              <button
                type="button"
                onClick={() => setPaletteOpen(false)}
                className="text-xs text-slate-400 hover:text-slate-600"
              >
                ESC
              </button>
            </div>
            <div className="max-h-72 overflow-y-auto p-2 space-y-1">
              {filteredCommands.length === 0 ? (
                <div className="py-6 text-center text-xs text-slate-400">无匹配的已授权模块</div>
              ) : (
                filteredCommands.map((cmd, idx) => (
                  <button
                    key={cmd.section}
                    type="button"
                    onClick={() => handleNavigate(cmd.section)}
                    className={`w-full flex items-center justify-between rounded-lg px-3 py-2 text-left text-sm ${
                      idx === paletteIndex
                        ? "bg-blue-50 text-blue-700 font-medium"
                        : "text-slate-700 hover:bg-slate-50"
                    }`}
                  >
                    <span>{cmd.label}</span>
                    <span className="text-[11px] text-slate-400">{cmd.group}</span>
                  </button>
                ))
              )}
            </div>
          </div>
        </div>
      )}

      <main className="flex-1 min-w-0 p-6 lg:p-8 overflow-y-auto">
        {showInviteModal && (
          <form
            onSubmit={handleAcceptInvitation}
            className="mb-6 max-w-xl rounded-xl border border-blue-200 bg-white p-5 space-y-3 shadow-xs"
          >
            <div className="flex items-center justify-between">
              <h3 className="text-sm font-semibold text-slate-900">输入企业邀请码</h3>
              <button
                type="button"
                onClick={() => setShowInviteModal(false)}
                className="text-xs text-slate-500 hover:text-slate-800"
              >
                关闭
              </button>
            </div>
            <p className="text-xs text-slate-500">
              仅当邀请目标邮箱与当前登录邮箱（{account.user.email}）匹配且在有效期内时，才会授予对应租户与项目成员资格。
            </p>
            <div className="flex gap-2">
              <input
                required
                value={inviteCode}
                onChange={(e) => setInviteCode(e.target.value)}
                placeholder="粘贴邀请码"
                className="flex-1 rounded-lg border border-slate-300 px-3 py-2 text-sm"
              />
              <button
                type="submit"
                disabled={inviteBusy}
                className="rounded-lg bg-blue-600 px-4 py-2 text-sm font-medium text-white hover:bg-blue-700 disabled:opacity-50"
              >
                {inviteBusy ? "处理中..." : "接受邀请"}
              </button>
            </div>
            {inviteFeedback && <p className="text-xs text-slate-700">{inviteFeedback}</p>}
          </form>
        )}

        {account.tenants.length === 0 ? (
          <div className="max-w-lg mx-auto mt-12 rounded-xl border border-slate-200 bg-white p-8 space-y-4 text-center">
            <h2 className="text-lg font-semibold text-slate-900">等待企业邀请</h2>
            <p className="text-sm text-slate-500">
              当前账号已完成邮箱验证，但尚未加入任何租户或项目空间。请向企业管理员获取邀请码并在下方接受邀请。
            </p>
            <form onSubmit={handleAcceptInvitation} className="space-y-3 text-left pt-2">
              <input
                required
                value={inviteCode}
                onChange={(e) => setInviteCode(e.target.value)}
                placeholder="输入企业邀请码"
                className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm"
              />
              <button
                type="submit"
                disabled={inviteBusy}
                className="w-full rounded-lg bg-blue-600 py-2 text-sm font-medium text-white hover:bg-blue-700 disabled:opacity-50"
              >
                {inviteBusy ? "验证中..." : "接受邀请并加入工作台"}
              </button>
              {inviteFeedback && (
                <p className="text-xs text-rose-600 text-center">{inviteFeedback}</p>
              )}
            </form>
          </div>
        ) : section === "model-management" && selectedTenantId && isTenantAdmin ? (
          <ModelManagementFeature
            api={api}
            tenantId={selectedTenantId}
            projectId={activeProject?.id ?? null}
            projects={projects}
          />
        ) : section === "memories" && selectedTenantId ? (
          <MemoriesFeature
            api={api}
            tenantId={selectedTenantId}
            projectId={activeProject?.id ?? null}
            projectName={activeProject?.name ?? null}
          />
        ) : section === "feishu-bot" && selectedTenantId ? (
          <PersonalFeishuBotFeature
            api={api}
            tenantId={selectedTenantId}
            tenantRole={activeTenant?.tenant_role ?? "member"}
          />
        ) : section === "local-edge" && selectedTenantId && adapter.supportsLocalEdge ? (
          <LocalEdgeFeature api={api} tenantId={selectedTenantId} projectId={selectedProjectId} />
        ) : section === "edge-nodes" && selectedTenantId ? (
          <EdgeNodesFeature
            api={api}
            tenantId={selectedTenantId}
            projectId={selectedProjectId}
            highlightedAgentId={focusedEdgeAgentId}
            onInspectAgentDevices={(agentId) => {
              setFocusedEdgeAgentId(agentId);
              setSection("devices");
            }}
          />
        ) : section === "inbox" && selectedTenantId ? (
          <InboxFeature
            api={api}
            tenantId={selectedTenantId}
            projectId={selectedProjectId}
            onNavigate={handleNavigate}
            onCountChange={setInboxCount}
          />
        ) : section === "settings" && selectedTenantId && canOpenSettings ? (
          <SystemSettingsFeature
            api={api}
            tenantId={selectedTenantId}
            projectId={activeProject?.id ?? null}
            projectName={activeProject?.name ?? null}
            projects={projects}
            isTenantAdmin={isTenantAdmin}
            canManageMembers={canManageMembers}
            canManagePermissions={canManagePermissions}
          />
        ) : !activeProject ? (
          <div className="max-w-lg mx-auto mt-12 rounded-xl border border-slate-200 bg-white p-8 space-y-2 text-center">
            <h2 className="text-lg font-semibold text-slate-900">暂无有权访问的项目空间</h2>
            <p className="text-sm text-slate-500">
              您已加入当前租户，但尚未获得任何项目的显式成员分配。租户管理角色不会自动授予项目业务数据查看权限。
            </p>
          </div>
        ) : section === "overview" ? (
          <OverviewFeature
            api={api}
            projectId={activeProject.id}
            projectName={activeProject.name}
            onNavigate={handleNavigate}
          />
        ) : section === "devices" && selectedTenantId ? (
          <DeviceManagementFeature
            api={api}
            tenantId={selectedTenantId}
            projectId={activeProject.id}
            initialEdgeAgentId={focusedEdgeAgentId}
            onClearEdgeAgentFilter={() => setFocusedEdgeAgentId(null)}
            onJumpToEdgeNode={(agentId) => {
              setFocusedEdgeAgentId(agentId);
              setSection("edge-nodes");
            }}
          />
        ) : section === "agents" ? (
          <AgentsFeature
            api={api}
            projectId={activeProject.id}
            onInspectTraceRun={(runId) => {
              setFocusedTraceRunId(runId);
              setSection("agent-traces");
            }}
          />
        ) : section === "agent-traces" ? (
          <AgentTracesFeature
            api={api}
            projectId={activeProject.id}
            currentUserId={account.user.id}
            initialRunId={focusedTraceRunId}
            onClearInitialRunId={() => setFocusedTraceRunId(null)}
          />
        ) : section === "skills" ? (
          <SkillsFeature api={api} projectId={activeProject.id} />
        ) : section === "mcp-servers" ? (
          <McpServersFeature api={api} projectId={activeProject.id} />
        ) : section === "my-permissions" ? (
          <div className="max-w-2xl rounded-xl border border-slate-200 bg-white p-6 space-y-4">
            <h2 className="text-lg font-semibold text-slate-900">
              我的有效权限（{activeProject.name}）
            </h2>
            <p className="text-xs text-slate-500">
              仅展示本人实时计算后的有效项目动作；具体资源操作仍受私有归属与环境策略约束。
            </p>
            {permissions ? (
              <>
                <div className="text-xs text-slate-600">
                  项目角色：
                  <span className="font-medium text-slate-900">{permissions.project_role}</span> ·
                  授权版本：v{permissions.authz_revision}
                </div>
                <div className="flex flex-wrap gap-2">
                  {permissions.permissions.map((perm) => (
                    <span
                      key={perm}
                      className="rounded-md border border-slate-200 bg-slate-50 px-2.5 py-1 text-xs font-mono text-slate-700"
                    >
                      {perm}
                    </span>
                  ))}
                </div>
              </>
            ) : (
              <p className="text-xs text-slate-500">正在读取权限...</p>
            )}
          </div>
        ) : section === "requirements" ? (
          <RequirementsFeature
            key={`${account.user.id}:${activeProject.id}`}
            api={api} projectId={activeProject.id} permissions={permissions}
          />
        ) : section === "delivery" ? (
          <DeliveryFeature api={api} projectId={activeProject.id} />
        ) : (
          <TestRunsFeature api={api} projectId={activeProject.id} permissions={permissions} currentUserId={account.user.id} />
        )}
      </main>
    </div>
  );
}
