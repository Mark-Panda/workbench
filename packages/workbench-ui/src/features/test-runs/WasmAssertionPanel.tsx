import { useEffect, useRef, useState, type FormEvent } from "react";
import { ApiClientError, type WorkbenchApiClient } from "../../lib/apiClient";
import type { WasmAssertionResult } from "../../lib/types";

const outcomes: Record<WasmAssertionResult["outcome"], string> = {
  passed: "断言通过",
  failed: "断言未通过",
  timed_out: "运行超时",
  invalid_module: "模块格式不受支持或声明了不允许的能力",
  execution_error: "运行失败，或未在标准输出返回 JSON 布尔值",
};

function toBase64(bytes: Uint8Array): string {
  let binary = "";
  for (let index = 0; index < bytes.length; index += 8192) {
    binary += String.fromCharCode(...bytes.subarray(index, index + 8192));
  }
  return btoa(binary);
}

export function WasmAssertionPanel({ api, projectId }: { api: WorkbenchApiClient; projectId: string }) {
  const [file, setFile] = useState<File | null>(null);
  const [input, setInput] = useState("{}");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<WasmAssertionResult | null>(null);
  const pending = useRef<AbortController | null>(null);
  useEffect(() => () => pending.current?.abort(), []);

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!file || pending.current) return;
    setResult(null);
    setError(null);
    if (file.size > 256 * 1024 || new TextEncoder().encode(input).length > 64 * 1024) {
      setError("限制：WASM 文件 256 KiB，JSON 输入 64 KiB。");
      return;
    }
    let document: unknown;
    try { document = JSON.parse(input); }
    catch { setError("请输入合法 JSON。"); return; }
    const request = new AbortController();
    pending.current = request;
    setBusy(true);
    try {
      const module = toBase64(new Uint8Array(await file.arrayBuffer()));
      if (request.signal.aborted) return;
      const next = await api.runWasmAssertion(projectId, module, document, request.signal);
      if (!request.signal.aborted) setResult(next);
    } catch (e) {
      if (!request.signal.aborted) setError(e instanceof ApiClientError ? e.message : "无法执行 WASM 断言");
    } finally {
      if (!request.signal.aborted) setBusy(false);
      pending.current = null;
    }
  }

  return (
    <details className="space-y-2 rounded-xl border border-slate-200 bg-white p-4 text-sm">
      <summary className="cursor-pointer font-semibold">WASM 自定义断言</summary>
      <p className="text-slate-600">上传 WASI Preview 1 的 .wasm 文件。模块从标准输入读取 JSON，在标准输出返回 true 或 false。本操作不会修改原报告或发布结论。</p>
      <form className="space-y-2" onSubmit={(event) => void submit(event)}>
        <label className="block">断言模块
          <input className="ml-2" type="file" accept=".wasm,application/wasm" required disabled={busy} onChange={(event) => { setFile(event.currentTarget.files?.[0] ?? null); setResult(null); }} />
        </label>
        <label className="block">JSON 输入
          <textarea className="mt-1 block w-full rounded border p-2 font-mono" value={input} rows={4} maxLength={65536} disabled={busy} onChange={(event) => { setInput(event.currentTarget.value); setResult(null); }} />
        </label>
        <button type="submit" className="rounded border px-3 py-1 disabled:opacity-50" disabled={busy || !file}>{busy ? "执行中…" : "运行断言"}</button>
      </form>
      {error && <p role="alert" className="text-red-700">{error}</p>}
      {result && <p role="status">{outcomes[result.outcome]} · {result.duration_ms} ms</p>}
    </details>
  );
}
