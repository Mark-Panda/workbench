import { useState, type FormEvent } from "react";
import { Check, Copy, KeyRound, Plus, ShieldCheck, Trash2 } from "lucide-react";
import { ConfirmDialog } from "../../components/ConfirmDialog";
import { useToast } from "../../components/ToastContext";
import { formatDateTime, formatError } from "../../lib/labels";
import type { TestCredentialItem } from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";

interface CredentialsTabProps {
  credentials: TestCredentialItem[];
  onRefresh: () => Promise<void>;
}

export function CredentialsTab({ credentials, onRefresh }: CredentialsTabProps) {
  const adapter = usePlatformAdapter();
  const { pushToast } = useToast();

  const [label, setLabel] = useState("");
  const [targetScope, setTargetScope] = useState("");
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [notes, setNotes] = useState("");
  const [saving, setSaving] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<TestCredentialItem | null>(null);

  async function handleCreate(e: FormEvent) {
    e.preventDefault();
    setSaving(true);
    setErrorMsg(null);
    try {
      await adapter.testCredentials.create({
        label: label.trim(),
        target_scope: targetScope.trim(),
        username: username.trim(),
        password,
        notes: notes.trim(),
      });
      setLabel("");
      setTargetScope("");
      setUsername("");
      setPassword("");
      setNotes("");
      pushToast("success", "已加密保存测试账号凭据。");
      await onRefresh();
    } catch (err) {
      setErrorMsg(formatError(err, "保存测试账号失败"));
    } finally {
      setSaving(false);
    }
  }

  async function handleConfirmDelete() {
    if (!deleteTarget) return;
    setSaving(true);
    try {
      await adapter.testCredentials.delete(deleteTarget.id);
      pushToast("success", `已删除测试账号「${deleteTarget.label}」。`);
      setDeleteTarget(null);
      await onRefresh();
    } catch (err) {
      pushToast("error", formatError(err, "删除测试账号失败"));
    } finally {
      setSaving(false);
    }
  }

  async function copyPlaceholder(key: string, text: string) {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedKey(key);
      pushToast("info", `已复制占位符：${text}`);
      setTimeout(() => setCopiedKey((prev) => (prev === key ? null : prev)), 1600);
    } catch {
      pushToast("error", "复制失败，请手动选中复制");
    }
  }

  return (
    <div className="space-y-5">
      <div className="rounded-xl border border-emerald-200 bg-emerald-50/70 px-4 py-3 text-xs text-emerald-900 flex items-start gap-2.5">
        <ShieldCheck className="w-4 h-4 text-emerald-600 mt-0.5 shrink-0" />
        <div className="space-y-1">
          <div className="font-semibold">本地 AES-256-GCM 密文保管，严禁明文进入模型上下文或日志</div>
          <p className="text-emerald-800/90 leading-relaxed">
            在测试用例步骤中使用占位符{" "}
            <code className="font-mono bg-white/80 px-1 py-0.5 rounded">{"{{CRED:<id>:username}}"}</code>{" "}
            或{" "}
            <code className="font-mono bg-white/80 px-1 py-0.5 rounded">{"{{CRED:<id>:password}}"}</code>
            ，本地自动化测试执行器仅在向设备/页面下发输入前于内存中替换明文，日志与截图轨迹仅保留占位符。
          </p>
        </div>
      </div>

      <div className="grid grid-cols-1 lg:grid-cols-12 gap-5">
        {/* 左侧新建表单 */}
        <form
          onSubmit={(e) => void handleCreate(e)}
          className="lg:col-span-5 rounded-xl border border-slate-200 bg-white p-4 space-y-3 h-fit"
        >
          <div className="flex items-center gap-2 text-sm font-semibold text-slate-900">
            <KeyRound className="w-4 h-4 text-blue-600" />
            添加加密测试账号
          </div>
          {errorMsg && (
            <div className="rounded-lg border border-rose-200 bg-rose-50 px-3 py-2 text-xs text-rose-700">
              {errorMsg}
            </div>
          )}
          <label className="block space-y-1">
            <span className="text-xs font-medium text-slate-700">账号标签 *</span>
            <input
              required
              value={label}
              onChange={(e) => setLabel(e.target.value)}
              placeholder="例如：洋葱学园学生测试账号"
              className="w-full rounded-lg border border-slate-200 px-3 py-1.5 text-sm"
            />
          </label>
          <label className="block space-y-1">
            <span className="text-xs font-medium text-slate-700">适用范围（App / 域名）</span>
            <input
              value={targetScope}
              onChange={(e) => setTargetScope(e.target.value)}
              placeholder="例如：com.yangcong345.math / staging.example.com"
              className="w-full rounded-lg border border-slate-200 px-3 py-1.5 text-sm font-mono"
            />
          </label>
          <label className="block space-y-1">
            <span className="text-xs font-medium text-slate-700">登录账号 / 手机号 *</span>
            <input
              required
              value={username}
              onChange={(e) => setUsername(e.target.value)}
              placeholder="test_user@example.com"
              className="w-full rounded-lg border border-slate-200 px-3 py-1.5 text-sm font-mono"
            />
          </label>
          <label className="block space-y-1">
            <span className="text-xs font-medium text-slate-700">密码（仅密文存储）*</span>
            <input
              required
              type="password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              placeholder="输入测试密码"
              className="w-full rounded-lg border border-slate-200 px-3 py-1.5 text-sm font-mono"
            />
          </label>
          <label className="block space-y-1">
            <span className="text-xs font-medium text-slate-700">备注</span>
            <input
              value={notes}
              onChange={(e) => setNotes(e.target.value)}
              placeholder="例如：含初中数学 VIP 权益"
              className="w-full rounded-lg border border-slate-200 px-3 py-1.5 text-sm"
            />
          </label>
          <button
            type="submit"
            disabled={saving}
            className="w-full inline-flex items-center justify-center gap-1.5 rounded-lg bg-blue-600 px-3.5 py-2 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
          >
            <Plus className="w-3.5 h-3.5" />
            {saving ? "加密保存中..." : "加密保存测试账号"}
          </button>
        </form>

        {/* 右侧账号列表 */}
        <div className="lg:col-span-7 rounded-xl border border-slate-200 bg-white overflow-hidden">
          <div className="px-4 py-3 border-b border-slate-100 flex items-center justify-between">
            <span className="text-sm font-semibold text-slate-900">已保存加密测试账号</span>
            <span className="text-xs text-slate-400">共 {credentials.length} 个</span>
          </div>
          {credentials.length === 0 ? (
            <div className="p-10 text-center text-xs text-slate-400 space-y-2">
              <KeyRound className="w-7 h-7 text-slate-300 mx-auto" />
              <div>暂无加密测试账号，可在左侧添加后复制占位符写入测试用例。</div>
            </div>
          ) : (
            <div className="divide-y divide-slate-100">
              {credentials.map((cred) => {
                const userToken = `{{CRED:${cred.id}:username}}`;
                const passToken = `{{CRED:${cred.id}:password}}`;
                return (
                  <div key={cred.id} className="p-4 space-y-2">
                    <div className="flex items-start justify-between gap-2">
                      <div>
                        <div className="text-sm font-semibold text-slate-900">{cred.label}</div>
                        <div className="text-xs text-slate-500 mt-0.5 flex flex-wrap gap-2">
                          <span className="font-mono">账号：{cred.username}</span>
                          <span>密码：{cred.masked_password}</span>
                          {cred.target_scope && (
                            <span className="font-mono text-blue-700">{cred.target_scope}</span>
                          )}
                        </div>
                      </div>
                      <button
                        type="button"
                        onClick={() => setDeleteTarget(cred)}
                        title="删除测试账号"
                        className="rounded-lg p-1.5 text-slate-400 hover:bg-rose-50 hover:text-rose-600"
                      >
                        <Trash2 className="w-4 h-4" />
                      </button>
                    </div>
                    {cred.notes && <div className="text-xs text-slate-500">{cred.notes}</div>}
                    <div className="flex flex-wrap items-center gap-2 pt-1">
                      <button
                        type="button"
                        onClick={() => void copyPlaceholder(`u:${cred.id}`, userToken)}
                        className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-slate-50 px-2.5 py-1 text-[11px] font-mono text-slate-700 hover:border-blue-300 hover:text-blue-700"
                      >
                        {copiedKey === `u:${cred.id}` ? (
                          <Check className="w-3 h-3 text-emerald-600" />
                        ) : (
                          <Copy className="w-3 h-3" />
                        )}
                        复制账号占位符
                      </button>
                      <button
                        type="button"
                        onClick={() => void copyPlaceholder(`p:${cred.id}`, passToken)}
                        className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-slate-50 px-2.5 py-1 text-[11px] font-mono text-slate-700 hover:border-blue-300 hover:text-blue-700"
                      >
                        {copiedKey === `p:${cred.id}` ? (
                          <Check className="w-3 h-3 text-emerald-600" />
                        ) : (
                          <Copy className="w-3 h-3" />
                        )}
                        复制密码占位符
                      </button>
                      <span className="ml-auto text-[11px] text-slate-400">
                        {formatDateTime(cred.updated_at)}
                      </span>
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      </div>

      <ConfirmDialog
        open={deleteTarget !== null}
        title={`删除测试账号「${deleteTarget?.label ?? ""}」？`}
        description="删除后使用该占位符的测试用例将无法在执行期自动填充凭据，确认继续吗？"
        busy={saving}
        onCancel={() => setDeleteTarget(null)}
        onConfirm={() => void handleConfirmDelete()}
      />
    </div>
  );
}
