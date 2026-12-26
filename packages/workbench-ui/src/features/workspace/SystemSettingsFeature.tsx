import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  Settings,
  Users,
  MailPlus,
  ShieldCheck,
  RefreshCw,
  KeyRound,
  Trash2,
  CheckCircle2,
  AlertTriangle,
} from "lucide-react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import { badgeClass, formatDateTime } from "../../lib/labels";
import type {
  AuditLogListResponse,
  InvitationSummaryItem,
  PermissionOverrideItem,
  ProjectMemberItem,
  ProjectRoleName,
  ProjectSummary,
  TenantRoleName,
} from "../../lib/types";

interface SystemSettingsFeatureProps {
  api: WorkbenchApiClient;
  tenantId: string;
  projectId: string | null;
  projectName: string | null;
  projects: ProjectSummary[];
  isTenantAdmin: boolean;
  canManageMembers: boolean;
  canManagePermissions: boolean;
}

type SettingsTab = "members" | "invitations" | "audit";

const PROJECT_ROLES: Array<{ value: ProjectRoleName; label: string }> = [
  { value: "maintainer", label: "项目负责人 (Maintainer)" },
  { value: "developer", label: "研发工程师 (Developer)" },
  { value: "qa", label: "测试工程师 (QA)" },
  { value: "sre", label: "运维工程师 (SRE)" },
  { value: "viewer", label: "只读观察者 (Viewer)" },
];

const DELEGATABLE_PERMISSIONS: Array<{ key: string; label: string }> = [
  { key: "requirements.read", label: "查看需求与用例" },
  { key: "requirements.edit", label: "导入/编辑需求草案" },
  { key: "requirements.baseline.approve", label: "确认需求基线并同步" },
  { key: "test.read", label: "查看测试运行" },
  { key: "test.run", label: "发起测试运行" },
  { key: "test.run.pause", label: "暂停测试运行" },
  { key: "test.run.resume", label: "恢复测试运行" },
  { key: "test.run.cancel", label: "取消测试运行" },
  { key: "test.evidence.read", label: "在线查看测试证据" },
  { key: "test.evidence.download", label: "下载导出测试证据" },
  { key: "test.share", label: "将私有运行共享给项目" },
  { key: "delivery.read", label: "查看交付候选与门禁" },
  { key: "delivery.policy.edit", label: "调整交付质量门禁策略" },
  { key: "device.takeover", label: "接管受控设备" },
  { key: "project.members.manage", label: "管理项目成员" },
  { key: "project.permissions.manage", label: "配置成员精细权限覆写" },
];

export function SystemSettingsFeature({
  api,
  tenantId,
  projectId,
  projectName,
  projects,
  isTenantAdmin,
  canManageMembers,
  canManagePermissions,
}: SystemSettingsFeatureProps) {
  const showMembersTab = Boolean(projectId && (canManageMembers || canManagePermissions));
  const defaultTab: SettingsTab = showMembersTab ? "members" : "audit";
  const [tab, setTab] = useState<SettingsTab>(defaultTab);

  // Members & Overrides state
  const [members, setMembers] = useState<ProjectMemberItem[]>([]);
  const [membersEtag, setMembersEtag] = useState<string | null>(null);
  const [editingMember, setEditingMember] = useState<ProjectMemberItem | null>(null);
  const [overrides, setOverrides] = useState<PermissionOverrideItem[]>([]);
  const [overridesEtag, setOverridesEtag] = useState<string | null>(null);
  const [overrideReason, setOverrideReason] = useState("");
  const [newPermKey, setNewPermKey] = useState(DELEGATABLE_PERMISSIONS[0].key);
  const [newPermEffect, setNewPermEffect] = useState<"allow" | "deny">("deny");

  // Invitations state
  const [invitations, setInvitations] = useState<InvitationSummaryItem[]>([]);
  const [invEmail, setInvEmail] = useState("");
  const [invTenantRole, setInvTenantRole] = useState<TenantRoleName>("member");
  const [invProjectId, setInvProjectId] = useState("");
  const [invProjectRole, setInvProjectRole] = useState<ProjectRoleName>("qa");

  // Audit logs state
  const [auditResp, setAuditResp] = useState<AuditLogListResponse | null>(null);
  const [auditSearch, setAuditSearch] = useState("");

  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);

  useEffect(() => {
    if (!showMembersTab && tab === "members") {
      setTab(isTenantAdmin ? "invitations" : "audit");
    }
  }, [showMembersTab, isTenantAdmin, tab]);

  const loadMembers = useCallback(
    async (signal?: AbortSignal) => {
      if (!projectId || !showMembersTab) {
        return;
      }
      setLoading(true);
      try {
        const res = await api.listProjectMembers(projectId, signal);
        if (!signal?.aborted) {
          setMembers(res.data);
          setMembersEtag(res.etag);
        }
      } catch (err) {
        if (!signal?.aborted) {
          setFeedback({
            kind: "err",
            text: err instanceof ApiClientError ? err.message : "加载项目成员失败",
          });
        }
      } finally {
        if (!signal?.aborted) {
          setLoading(false);
        }
      }
    },
    [api, projectId, showMembersTab],
  );

  const loadInvitations = useCallback(
    async (signal?: AbortSignal) => {
      if (!isTenantAdmin) {
        return;
      }
      setLoading(true);
      try {
        const items = await api.listInvitations(tenantId, signal);
        if (!signal?.aborted) {
          setInvitations(items);
        }
      } catch (err) {
        if (!signal?.aborted) {
          setFeedback({
            kind: "err",
            text: err instanceof ApiClientError ? err.message : "加载企业邀请列表失败",
          });
        }
      } finally {
        if (!signal?.aborted) {
          setLoading(false);
        }
      }
    },
    [api, tenantId, isTenantAdmin],
  );

  const loadAuditLogs = useCallback(
    async (signal?: AbortSignal) => {
      if (!isTenantAdmin) {
        return;
      }
      setLoading(true);
      try {
        const data = await api.listAuditLogs(tenantId, 50, true, signal);
        if (!signal?.aborted) {
          setAuditResp(data);
        }
      } catch (err) {
        if (!signal?.aborted) {
          setFeedback({
            kind: "err",
            text: err instanceof ApiClientError ? err.message : "加载审计日志失败",
          });
        }
      } finally {
        if (!signal?.aborted) {
          setLoading(false);
        }
      }
    },
    [api, tenantId, isTenantAdmin],
  );

  useEffect(() => {
    const controller = new AbortController();
    setEditingMember(null);
    setFeedback(null);
    if (tab === "members") {
      void loadMembers(controller.signal);
    } else if (tab === "invitations") {
      void loadInvitations(controller.signal);
    } else {
      void loadAuditLogs(controller.signal);
    }
    return () => controller.abort();
  }, [tab, loadMembers, loadInvitations, loadAuditLogs]);

  async function handleRoleChange(member: ProjectMemberItem, nextRole: ProjectRoleName) {
    if (!projectId) {
      return;
    }
    setBusy(true);
    setFeedback(null);
    try {
      const res = await api.upsertProjectMember(projectId, member.user_id, nextRole, membersEtag);
      setMembersEtag(res.etag);
      setFeedback({
        kind: "ok",
        text: `已将成员「${member.display_name}」的项目角色更新为 ${nextRole}（授权版本 v${res.data.authz_revision}）。`,
      });
      await loadMembers();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "更新成员角色失败",
      });
    } finally {
      setBusy(false);
    }
  }

  async function handleRemoveMember(member: ProjectMemberItem) {
    if (!projectId || !membersEtag) {
      return;
    }
    setBusy(true);
    setFeedback(null);
    try {
      const res = await api.removeProjectMember(projectId, member.user_id, membersEtag);
      setMembersEtag(res.etag);
      setFeedback({
        kind: "ok",
        text: `已移除项目成员「${member.display_name}」，其相关会话与订阅将即时失效。`,
      });
      await loadMembers();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "移除项目成员失败",
      });
    } finally {
      setBusy(false);
    }
  }

  async function openOverrides(member: ProjectMemberItem) {
    if (!projectId) {
      return;
    }
    setBusy(true);
    setFeedback(null);
    try {
      const res = await api.getMemberPermissions(projectId, member.user_id);
      setEditingMember(member);
      setOverrides(res.data);
      setOverridesEtag(res.etag);
      setOverrideReason("");
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "读取成员权限覆写失败",
      });
    } finally {
      setBusy(false);
    }
  }

  function handleAddOverrideItem() {
    setOverrides((prev) => {
      const filtered = prev.filter((item) => item.permission_key !== newPermKey);
      return [...filtered, { permission_key: newPermKey, effect: newPermEffect, expires_at: null }];
    });
  }

  async function handleSaveOverrides(e: FormEvent) {
    e.preventDefault();
    if (!projectId || !editingMember || !overridesEtag) {
      return;
    }
    setBusy(true);
    setFeedback(null);
    try {
      const res = await api.replaceMemberPermissions(
        projectId,
        editingMember.user_id,
        overridesEtag,
        overrides,
        overrideReason.trim() || "项目管理员调整成员精细权限",
      );
      setOverridesEtag(res.etag);
      setEditingMember(null);
      setFeedback({
        kind: "ok",
        text: `已保存成员「${editingMember.display_name}」的逐用户权限覆写并写入审计日志（授权版本 v${res.data.authz_revision}）。`,
      });
      await loadMembers();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "保存权限覆写失败（可能版本已变更）",
      });
    } finally {
      setBusy(false);
    }
  }

  async function handleCreateInvitation(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setFeedback(null);
    try {
      const assignments = invProjectId
        ? [{ project_id: invProjectId, project_role: invProjectRole }]
        : [];
      await api.createInvitation(tenantId, {
        email: invEmail.trim(),
        tenant_role: invTenantRole,
        project_assignments: assignments,
      });
      setInvEmail("");
      setFeedback({
        kind: "ok",
        text: "企业邀请已签发并进入投递队列（仅目标邮箱本人验证后可接受）。",
      });
      await loadInvitations();
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof ApiClientError ? err.message : "创建企业邀请失败",
      });
    } finally {
      setBusy(false);
    }
  }

  const filteredAudits = (auditResp?.items ?? []).filter((item) => {
    const q = auditSearch.trim().toLowerCase();
    if (!q) {
      return true;
    }
    return (
      item.action.toLowerCase().includes(q) ||
      item.actor_id.toLowerCase().includes(q) ||
      item.target_type.toLowerCase().includes(q) ||
      item.target_id.toLowerCase().includes(q)
    );
  });

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div>
          <h2 className="text-xl font-semibold text-slate-900 flex items-center gap-2">
            <Settings className="w-5 h-5 text-blue-600" />
            系统设置与安全治理
          </h2>
          <p className="text-sm text-slate-500 mt-1">
            管理项目成员角色与逐用户精细权限覆写、签发租户邀请，以及核验防篡改审计日志哈希链完整性。
          </p>
        </div>
      </div>

      {/* 标签栏 */}
      <div className="flex flex-wrap gap-2 border-b border-slate-200 pb-2">
        {showMembersTab && (
          <button
            type="button"
            onClick={() => setTab("members")}
            className={`inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-medium ${
              tab === "members"
                ? "bg-blue-50 text-blue-700 border border-blue-200"
                : "text-slate-600 hover:bg-slate-100"
            }`}
          >
            <Users className="w-3.5 h-3.5" />
            项目成员与权限覆写
          </button>
        )}
        {isTenantAdmin && (
          <button
            type="button"
            onClick={() => setTab("invitations")}
            className={`inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-medium ${
              tab === "invitations"
                ? "bg-blue-50 text-blue-700 border border-blue-200"
                : "text-slate-600 hover:bg-slate-100"
            }`}
          >
            <MailPlus className="w-3.5 h-3.5" />
            企业邀请管理
          </button>
        )}
        {isTenantAdmin && (
          <button
            type="button"
            onClick={() => setTab("audit")}
            className={`inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-medium ${
              tab === "audit"
                ? "bg-blue-50 text-blue-700 border border-blue-200"
                : "text-slate-600 hover:bg-slate-100"
            }`}
          >
            <ShieldCheck className="w-3.5 h-3.5" />
            审计日志与防篡改校验
          </button>
        )}
      </div>

      {feedback && (
        <div
          role="status"
          className={`rounded-lg border px-4 py-3 text-xs ${
            feedback.kind === "ok"
              ? "border-emerald-200 bg-emerald-50 text-emerald-800"
              : "border-rose-200 bg-rose-50 text-rose-800"
          }`}
        >
          {feedback.text}
        </div>
      )}

      {/* TAB 1: 项目成员与权限覆写 */}
      {tab === "members" && showMembersTab && (
        <div className="space-y-4">
          <div className="flex items-center justify-between">
            <div className="text-xs text-slate-600">
              当前项目：<span className="font-semibold text-slate-900">{projectName}</span> · 乐观锁版本{" "}
              <code className="font-mono">{membersEtag ?? "—"}</code>
            </div>
            <button
              type="button"
              onClick={() => void loadMembers()}
              disabled={loading}
              className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
            >
              <RefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
              刷新成员
            </button>
          </div>

          {editingMember && (
            <form
              onSubmit={handleSaveOverrides}
              className="rounded-xl border border-blue-200 bg-white p-5 space-y-4 shadow-xs"
            >
              <div className="flex items-center justify-between">
                <h3 className="text-sm font-semibold text-slate-900 flex items-center gap-1.5">
                  <KeyRound className="w-4 h-4 text-blue-600" />
                  逐用户精细权限覆写：{editingMember.display_name} ({editingMember.email})
                </h3>
                <button
                  type="button"
                  onClick={() => setEditingMember(null)}
                  className="text-xs text-slate-500 hover:text-slate-800"
                >
                  关闭
                </button>
              </div>
              <p className="text-xs text-slate-500">
                显式拒绝（Deny）优先级高于角色模板与显式允许（Allow）。保留的门禁签名与租户治理动作不可通过项目覆写授予。
              </p>

              <div className="flex flex-wrap items-center gap-2">
                <select
                  value={newPermKey}
                  onChange={(e) => setNewPermKey(e.target.value)}
                  className="flex-1 min-w-56 rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-xs"
                >
                  {DELEGATABLE_PERMISSIONS.map((p) => (
                    <option key={p.key} value={p.key}>
                      {p.label} ({p.key})
                    </option>
                  ))}
                </select>
                <select
                  value={newPermEffect}
                  onChange={(e) => setNewPermEffect(e.target.value as "allow" | "deny")}
                  className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-xs"
                >
                  <option value="deny">显式拒绝 (Deny)</option>
                  <option value="allow">显式允许 (Allow)</option>
                </select>
                <button
                  type="button"
                  onClick={handleAddOverrideItem}
                  className="rounded-lg border border-blue-300 bg-blue-50 px-3 py-1.5 text-xs font-medium text-blue-700 hover:bg-blue-100"
                >
                  加入规则
                </button>
              </div>

              <div className="space-y-1.5">
                {overrides.length === 0 ? (
                  <div className="text-xs text-slate-400">当前无逐用户覆写（完全按角色模板生效）。</div>
                ) : (
                  overrides.map((ov) => (
                    <div
                      key={ov.permission_key}
                      className="flex items-center justify-between rounded-lg border border-slate-200 bg-slate-50 px-3 py-1.5 text-xs"
                    >
                      <div className="flex items-center gap-2">
                        <code className="font-mono text-slate-800">{ov.permission_key}</code>
                        <span
                          className={`rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(
                            ov.effect === "deny" ? "rose" : "emerald",
                          )}`}
                        >
                          {ov.effect === "deny" ? "显式拒绝" : "显式允许"}
                        </span>
                      </div>
                      <button
                        type="button"
                        onClick={() =>
                          setOverrides((prev) =>
                            prev.filter((item) => item.permission_key !== ov.permission_key),
                          )
                        }
                        className="text-rose-600 hover:underline"
                      >
                        移除
                      </button>
                    </div>
                  ))
                )}
              </div>

              <label className="block space-y-1 text-xs">
                <span className="font-medium text-slate-700">变更审计原因（必填）</span>
                <input
                  required
                  value={overrideReason}
                  onChange={(e) => setOverrideReason(e.target.value)}
                  placeholder="例如：限制临时协作者下载生产证据包"
                  className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm"
                />
              </label>

              <div className="flex justify-end gap-2">
                <button
                  type="button"
                  onClick={() => setEditingMember(null)}
                  className="rounded-lg border border-slate-200 px-3 py-1.5 text-xs text-slate-700"
                >
                  取消
                </button>
                <button
                  type="submit"
                  disabled={busy}
                  className="rounded-lg bg-blue-600 px-4 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
                >
                  {busy ? "提交中..." : "保存并同步撤权"}
                </button>
              </div>
            </form>
          )}

          <div className="rounded-xl border border-slate-200 bg-white divide-y divide-slate-100">
            {members.map((member) => (
              <div
                key={member.user_id}
                className="p-4 flex flex-wrap items-center justify-between gap-4"
              >
                <div>
                  <div className="text-sm font-semibold text-slate-900">{member.display_name}</div>
                  <div className="text-xs text-slate-500">
                    {member.email} · 加入于 {formatDateTime(member.created_at)}
                  </div>
                </div>
                <div className="flex flex-wrap items-center gap-2">
                  {canManageMembers && (
                    <select
                      aria-label={`调整 ${member.display_name} 角色`}
                      disabled={busy}
                      value={member.project_role}
                      onChange={(e) =>
                        void handleRoleChange(member, e.target.value as ProjectRoleName)
                      }
                      className="rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 text-xs"
                    >
                      {PROJECT_ROLES.map((r) => (
                        <option key={r.value} value={r.value}>
                          {r.label}
                        </option>
                      ))}
                    </select>
                  )}
                  {canManagePermissions && (
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void openOverrides(member)}
                      className="inline-flex items-center gap-1 rounded-md border border-slate-200 px-2.5 py-1.5 text-xs text-slate-700 hover:bg-slate-50"
                    >
                      <KeyRound className="w-3.5 h-3.5" />
                      权限覆写
                    </button>
                  )}
                  {canManageMembers && (
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void handleRemoveMember(member)}
                      className="inline-flex items-center gap-1 rounded-md border border-rose-200 px-2.5 py-1.5 text-xs text-rose-700 hover:bg-rose-50"
                    >
                      <Trash2 className="w-3.5 h-3.5" />
                      移除
                    </button>
                  )}
                </div>
              </div>
            ))}
          </div>
        </div>
      )}

      {/* TAB 2: 企业邀请管理 */}
      {tab === "invitations" && isTenantAdmin && (
        <div className="space-y-5">
          <form
            onSubmit={handleCreateInvitation}
            className="rounded-xl border border-slate-200 bg-white p-5 space-y-4"
          >
            <h3 className="text-sm font-semibold text-slate-900">邀请新成员加入当前租户</h3>
            <div className="grid grid-cols-1 md:grid-cols-4 gap-3 text-xs">
              <label className="space-y-1">
                <span className="font-medium text-slate-700">目标邮箱</span>
                <input
                  required
                  type="email"
                  value={invEmail}
                  onChange={(e) => setInvEmail(e.target.value)}
                  placeholder="teammate@company.com"
                  className="w-full rounded-lg border border-slate-300 px-3 py-2 text-sm"
                />
              </label>
              <label className="space-y-1">
                <span className="font-medium text-slate-700">租户角色</span>
                <select
                  value={invTenantRole}
                  onChange={(e) => setInvTenantRole(e.target.value as TenantRoleName)}
                  className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
                >
                  <option value="member">普通成员 (Member)</option>
                  <option value="viewer">只读访客 (Viewer)</option>
                  <option value="admin">租户管理员 (Admin)</option>
                </select>
              </label>
              <label className="space-y-1">
                <span className="font-medium text-slate-700">初始分配项目（可选）</span>
                <select
                  value={invProjectId}
                  onChange={(e) => setInvProjectId(e.target.value)}
                  className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm"
                >
                  <option value="">暂不分配项目</option>
                  {projects.map((p) => (
                    <option key={p.id} value={p.id}>
                      {p.name}
                    </option>
                  ))}
                </select>
              </label>
              <label className="space-y-1">
                <span className="font-medium text-slate-700">项目角色</span>
                <select
                  disabled={!invProjectId}
                  value={invProjectRole}
                  onChange={(e) => setInvProjectRole(e.target.value as ProjectRoleName)}
                  className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm disabled:opacity-50"
                >
                  {PROJECT_ROLES.map((r) => (
                    <option key={r.value} value={r.value}>
                      {r.label}
                    </option>
                  ))}
                </select>
              </label>
            </div>
            <div className="flex justify-end">
              <button
                type="submit"
                disabled={busy}
                className="rounded-lg bg-blue-600 px-4 py-2 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
              >
                {busy ? "签发中..." : "发送企业邀请"}
              </button>
            </div>
          </form>

          <div className="rounded-xl border border-slate-200 bg-white divide-y divide-slate-100">
            {invitations.length === 0 ? (
              <div className="p-8 text-center text-xs text-slate-500">暂无邀请记录</div>
            ) : (
              invitations.map((inv) => {
                const statusBadge = inv.revoked_at
                  ? { label: "已撤销", tone: "rose" as const }
                  : inv.accepted_at
                    ? { label: "已接受", tone: "emerald" as const }
                    : { label: "待接受", tone: "amber" as const };
                return (
                  <div
                    key={inv.id}
                    className="p-4 flex flex-wrap items-center justify-between gap-3"
                  >
                    <div className="space-y-1">
                      <div className="flex items-center gap-2">
                        <span className="font-medium text-sm text-slate-900">{inv.email}</span>
                        <span
                          className={`rounded-full border px-2 py-0.5 text-[11px] font-medium ${badgeClass(statusBadge.tone)}`}
                        >
                          {statusBadge.label}
                        </span>
                        <span className="text-xs text-slate-500">租户角色：{inv.tenant_role}</span>
                      </div>
                      <div className="text-xs text-slate-400">
                        过期时间：{formatDateTime(inv.expires_at)}
                        {inv.accepted_at ? ` · 接受于 ${formatDateTime(inv.accepted_at)}` : ""}
                      </div>
                    </div>
                  </div>
                );
              })
            )}
          </div>
        </div>
      )}

      {/* TAB 3: 防篡改审计日志与哈希链校验 */}
      {tab === "audit" && isTenantAdmin && (
        <div className="space-y-4">
          <div className="rounded-xl border border-slate-200 bg-white p-4 flex flex-wrap items-center justify-between gap-4">
            <div className="flex items-center gap-3">
              {auditResp?.hash_chain_valid === true ? (
                <span
                  className={`inline-flex items-center gap-1.5 rounded-full border px-3 py-1 text-xs font-medium ${badgeClass("emerald")}`}
                >
                  <CheckCircle2 className="w-4 h-4" />
                  哈希链完整性校验通过
                </span>
              ) : auditResp?.hash_chain_valid === false ? (
                <span
                  className={`inline-flex items-center gap-1.5 rounded-full border px-3 py-1 text-xs font-medium ${badgeClass("rose")}`}
                >
                  <AlertTriangle className="w-4 h-4" />
                  警告：检测到审计链异常
                </span>
              ) : (
                <span className="text-xs text-slate-500">尚未校验</span>
              )}
              <span className="text-xs text-slate-500">
                共展示最近 {auditResp?.items.length ?? 0} 条敏感治理操作记录
              </span>
            </div>
            <div className="flex items-center gap-2">
              <input
                value={auditSearch}
                onChange={(e) => setAuditSearch(e.target.value)}
                placeholder="筛选动作、主体或目标..."
                className="rounded-lg border border-slate-200 px-3 py-1.5 text-xs w-56"
              />
              <button
                type="button"
                disabled={loading}
                onClick={() => void loadAuditLogs()}
                className="inline-flex items-center gap-1 rounded-lg bg-slate-900 px-3 py-1.5 text-xs font-medium text-white hover:bg-slate-800 disabled:opacity-50"
              >
                <RefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
                重新校验哈希链
              </button>
            </div>
          </div>

          <div className="rounded-xl border border-slate-200 bg-white overflow-x-auto">
            <table className="w-full text-left text-xs">
              <thead className="bg-slate-50 border-b border-slate-200 text-slate-600">
                <tr>
                  <th className="px-4 py-2.5 font-medium">时间</th>
                  <th className="px-4 py-2.5 font-medium">操作动作</th>
                  <th className="px-4 py-2.5 font-medium">操作主体</th>
                  <th className="px-4 py-2.5 font-medium">目标资源</th>
                  <th className="px-4 py-2.5 font-medium">防篡改摘要</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100">
                {filteredAudits.length === 0 ? (
                  <tr>
                    <td colSpan={5} className="px-4 py-8 text-center text-slate-500">
                      暂无匹配的审计记录
                    </td>
                  </tr>
                ) : (
                  filteredAudits.map((row) => (
                    <tr key={row.id} className="hover:bg-slate-50/70">
                      <td className="px-4 py-2.5 whitespace-nowrap text-slate-500">
                        {formatDateTime(row.created_at)}
                      </td>
                      <td className="px-4 py-2.5 font-mono text-slate-900">{row.action}</td>
                      <td className="px-4 py-2.5 text-slate-700">
                        {row.actor_type}: <code className="font-mono">{row.actor_id}</code>
                      </td>
                      <td className="px-4 py-2.5 text-slate-700">
                        {row.target_type}: <code className="font-mono">{row.target_id}</code>
                      </td>
                      <td className="px-4 py-2.5 font-mono text-[11px] text-slate-400">
                        {row.entry_hash.slice(0, 14)}…
                      </td>
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          </div>
        </div>
      )}
    </div>
  );
}
