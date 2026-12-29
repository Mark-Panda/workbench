import { useState, type FormEvent } from "react";
import { ShieldCheck, Play, Loader2, CheckCircle2, XCircle } from "lucide-react";
import { formatError } from "../../lib/labels";
import type { WasmAssertionResult } from "../../lib/types";
import { usePlatformAdapter } from "../../platform/PlatformContext";

const OUTCOME_LABELS: Record<WasmAssertionResult["outcome"], string> = {
  passed: "断言通过（返回 true）",
  failed: "断言未通过（返回 false）",
  timed_out: "沙箱运行超时（>2s）",
  invalid_module: "模块格式不受支持或声明了禁止的系统/网络导入",
  execution_error: "沙箱运行异常或未在标准输出返回 JSON 布尔值",
};

function toBase64(bytes: Uint8Array): string {
  let binary = "";
  for (let i = 0; i < bytes.length; i += 8192) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 8192));
  }
  return btoa(binary);
}

interface WasmAssertionPanelProps {
  defaultInputJson?: string;
}

export function WasmAssertionPanel({ defaultInputJson }: WasmAssertionPanelProps) {
  const adapter = usePlatformAdapter();
  const [file, setFile] = useState<File | null>(null);
  const [input, setInput] = useState(defaultInputJson ?? "{}");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<WasmAssertionResult | null>(null);

  async function handleSubmit(e: FormEvent) {
    e.preventDefault();
    if (!file) return;
    setError(null);
    setResult(null);

    if (file.size > 256 * 1024 || new TextEncoder().encode(input).length > 64 * 1024) {
      setError("大小限制：WASM 文件最大 256 KiB，JSON 输入最大 64 KiB。");
      return;
    }

    let document: unknown;
    try {
      document = JSON.parse(input);
    } catch {
      setError("请输入合法的 JSON 文本。");
      return;
    }

    setBusy(true);
    try {
      const module_b64 = toBase64(new Uint8Array(await file.arrayBuffer()));
      const next = await adapter.testRuns.runWasmAssertion({ module_b64, document });
      setResult(next);
    } catch (err) {
      setError(formatError(err, "执行 WASM 沙箱断言失败"));
    } finally {
      setBusy(false);
    }
  }

  return (
    <details className="rounded-xl border border-slate-200 bg-white p-4 text-xs">
      <summary className="cursor-pointer font-semibold text-slate-900 flex items-center gap-2 list-none">
        <ShieldCheck className="w-4 h-4 text-indigo-600" />
        <span>WASM 自定义确定性断言沙箱（adk-sandbox / WASI Preview 1）</span>
      </summary>

      <div className="mt-3 space-y-3">
        <p className="text-slate-600">
          上传编译为 WASI Preview 1 的 <code className="font-mono">.wasm</code> 文件。沙箱仅开放 stdin/stdout，严禁文件系统与网络调用，模块从标准输入读取 JSON 并在标准输出返回 <code className="font-mono">true</code> 或 <code className="font-mono">false</code>。
        </p>

        <form onSubmit={(e) => void handleSubmit(e)} className="space-y-3">
          <label className="block space-y-1">
            <span className="font-medium text-slate-700">选择 .wasm 断言模块（≤ 256 KiB）</span>
            <input
              type="file"
              accept=".wasm,application/wasm"
              required
              disabled={busy}
              onChange={(e) => {
                setFile(e.currentTarget.files?.[0] ?? null);
                setResult(null);
              }}
              className="block w-full text-xs text-slate-600 file:mr-3 file:rounded-lg file:border file:border-slate-200 file:bg-slate-50 file:px-3 file:py-1.5 file:text-xs file:font-medium hover:file:bg-slate-100"
            />
          </label>

          <label className="block space-y-1">
            <span className="font-medium text-slate-700">输入 JSON（自动传入模块 stdin）</span>
            <textarea
              rows={4}
              value={input}
              maxLength={65536}
              disabled={busy}
              onChange={(e) => {
                setInput(e.target.value);
                setResult(null);
              }}
              className="w-full rounded-lg border border-slate-200 p-2.5 font-mono text-xs"
            />
          </label>

          <div className="flex items-center gap-3">
            <button
              type="submit"
              disabled={busy || !file}
              className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white hover:bg-indigo-700 disabled:opacity-50"
            >
              {busy ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Play className="w-3.5 h-3.5" />}
              {busy ? "沙箱运行中..." : "运行 WASM 断言"}
            </button>
            {result && (
              <div
                role="status"
                className={`inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1 font-medium ${
                  result.outcome === "passed"
                    ? "border-emerald-200 bg-emerald-50 text-emerald-700"
                    : "border-rose-200 bg-rose-50 text-rose-700"
                }`}
              >
                {result.outcome === "passed" ? (
                  <CheckCircle2 className="w-3.5 h-3.5" />
                ) : (
                  <XCircle className="w-3.5 h-3.5" />
                )}
                <span>
                  {OUTCOME_LABELS[result.outcome]} · {result.duration_ms} ms
                </span>
              </div>
            )}
          </div>
        </form>

        {error && (
          <div role="alert" className="rounded-lg border border-rose-200 bg-rose-50 px-3 py-2 text-rose-700">
            {error}
          </div>
        )}
      </div>
    </details>
  );
}
