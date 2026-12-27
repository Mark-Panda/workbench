import { useState } from "react";
import { codingCliNames } from "../../lib/labels";
import type { CodingCliCandidate, CodingCliKind, EdgeAgentSummary } from "../../lib/types";
import type { LocalEdgeBridge } from "../../platform/PlatformAdapter";

interface Props {
  edge: LocalEdgeBridge;
  tenantId: string;
  paired: boolean;
  nodes: EdgeAgentSummary[];
  reload: () => Promise<void>;
}

export function CodingCliInventory({ edge, tenantId, paired, nodes, reload }: Props) {
  const [inventory, setInventory] = useState<CodingCliCandidate[] | null>(null);
  const [selected, setSelected] = useState<CodingCliKind[]>([]);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  async function perform(task: () => Promise<void>) {
    setBusy(true);
    setNotice(null);
    setError(null);
    try { await task(); }
    catch (e) { setError(typeof e === "string" ? e : e instanceof Error ? e.message : "操作失败"); }
    finally { setBusy(false); }
  }

  function scan() {
    void perform(async () => {
      setInventory(null);
      setSelected([]);
      setInventory(await edge.discoverCodingClis());
    });
  }

  function register(kinds: CodingCliKind[]) {
    void perform(async () => {
      await edge.registerCodingClis(tenantId, kinds);
      setNotice(kinds.length ? `已登记 ${kinds.length} 个本机 Agent CLI。` : "已清除本机的云端登记。");
      await reload();
    });
  }

  return (
    <section className="space-y-3 rounded-xl border border-slate-200 bg-white p-4 text-sm">
      <h2 className="font-semibold text-slate-900">本机编码 Agent CLI</h2>
      <p className="text-slate-600">扫描只检查可执行文件是否存在。登记后仅节点机主可见；不启动 Agent，不授予云端执行权限。</p>
      {!paired && <p className="text-slate-600">可先扫描；登记前需要配对本机节点。</p>}
      <div className="flex flex-wrap gap-2">
        <button type="button" className="rounded border px-3 py-1 disabled:opacity-50" onClick={scan} disabled={busy}>扫描本机</button>
        <button type="button" className="rounded border px-3 py-1 disabled:opacity-50" onClick={() => register(selected)} disabled={busy || !paired || !selected.length}>登记选中项（替换本机旧登记）</button>
        <button type="button" className="rounded border px-3 py-1 disabled:opacity-50" onClick={() => register([])} disabled={busy || !paired}>清除本机登记</button>
      </div>
      {busy && <p role="status">正在处理…</p>}
      {notice && <p role="status">{notice}</p>}
      {error && <p role="alert" className="text-red-700">{error}</p>}
      {inventory?.length === 0 && <p className="text-slate-600">未找到受支持的 Agent CLI 或适配器。</p>}
      {!!inventory?.length && <ul className="space-y-1">
        {inventory.map(({ kind, acp_entrypoint_detected }) => (
          <li key={kind}>
            <label className="inline-flex items-center gap-2">
              <input type="checkbox" checked={selected.includes(kind)} disabled={busy}
                onChange={(event) => {
                  const checked = event.currentTarget.checked;
                  setSelected((previous) => checked ? [...previous, kind] : previous.filter((id) => id !== kind));
                }} />
              {codingCliNames[kind]} · {acp_entrypoint_detected ? "发现 ACP 候选入口，未握手" : "仅发现 CLI，未找到独立 ACP 适配器"}
            </label>
          </li>
        ))}
      </ul>}
      <div>
        <h3 className="font-medium">已登记到云端</h3>
        {!nodes.some((node) => node.coding_cli_inventory?.length) && <p className="text-slate-600">暂无登记。</p>}
        <ul className="mt-1 space-y-1">
          {nodes.filter((node) => node.coding_cli_inventory?.length).map((node) => (
            <li key={node.id}>{node.hostname}（{node.id}）：{node.coding_cli_inventory?.map((row) => codingCliNames[row.kind]).join("、")}</li>
          ))}
        </ul>
      </div>
    </section>
  );
}
