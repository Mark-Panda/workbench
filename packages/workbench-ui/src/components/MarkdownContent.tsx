import { Fragment, useState, type ReactNode } from "react";
import { Check, Copy } from "lucide-react";

interface MarkdownContentProps {
  content: string;
  inverted?: boolean;
}

function CodeBlock({ lang, code }: { lang: string; code: string }) {
  const [copied, setCopied] = useState(false);

  function handleCopy() {
    void navigator.clipboard?.writeText(code).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    });
  }

  return (
    <div className="my-2 rounded-lg border border-slate-200/80 bg-slate-900 text-slate-100 overflow-hidden">
      <div className="flex items-center justify-between px-3 py-1.5 bg-slate-800/80 text-[11px] text-slate-300">
        <span className="font-mono">{lang || "text"}</span>
        <button
          type="button"
          onClick={handleCopy}
          className="inline-flex items-center gap-1 hover:text-white transition"
        >
          {copied ? <Check className="w-3 h-3 text-emerald-400" /> : <Copy className="w-3 h-3" />}
          {copied ? "已复制" : "复制"}
        </button>
      </div>
      <pre className="p-3 text-xs font-mono overflow-x-auto leading-relaxed">
        <code>{code}</code>
      </pre>
    </div>
  );
}

function renderInline(text: string, inverted: boolean): ReactNode[] {
  // 安全行内解析：支持 `code`、**bold**、普通文本，绝不使用 innerHTML
  const nodes: ReactNode[] = [];
  const pattern = /(`[^`\n]+`|\*\*[^*\n]+\*\*)/g;
  let lastIndex = 0;
  let match: RegExpExecArray | null;
  let keyIdx = 0;

  while ((match = pattern.exec(text)) !== null) {
    if (match.index > lastIndex) {
      nodes.push(<Fragment key={keyIdx++}>{text.slice(lastIndex, match.index)}</Fragment>);
    }
    const token = match[0];
    if (token.startsWith("`") && token.endsWith("`")) {
      nodes.push(
        <code
          key={keyIdx++}
          className={`rounded px-1.5 py-0.5 text-[12px] font-mono ${
            inverted ? "bg-white/20 text-white" : "bg-slate-100 text-slate-800 border border-slate-200/80"
          }`}
        >
          {token.slice(1, -1)}
        </code>,
      );
    } else if (token.startsWith("**") && token.endsWith("**")) {
      nodes.push(
        <strong key={keyIdx++} className="font-semibold">
          {token.slice(2, -2)}
        </strong>,
      );
    }
    lastIndex = match.index + token.length;
  }

  if (lastIndex < text.length) {
    nodes.push(<Fragment key={keyIdx++}>{text.slice(lastIndex)}</Fragment>);
  }
  return nodes;
}

function splitTableCells(line: string): string[] {
  return line
    .trim()
    .replace(/^\|/, "")
    .replace(/\|$/, "")
    .split("|")
    .map((c) => c.trim());
}

function isTableSeparator(line: string): boolean {
  const t = line.trim();
  return /^\|?[\s:-]+\|[\s|:-]+$/.test(t);
}

/**
 * 零外部依赖的安全 Markdown 渲染器（纯 React 元素树，不注入 HTML）。
 * 支持标题、代码块、表格、有序/无序列表、粗体与行内代码。
 */
export function MarkdownContent({ content, inverted = false }: MarkdownContentProps) {
  const lines = content.replace(/\r\n/g, "\n").split("\n");
  const blocks: ReactNode[] = [];
  let i = 0;
  let blockKey = 0;

  while (i < lines.length) {
    const line = lines[i];
    const trimmed = line.trim();

    if (!trimmed) {
      i += 1;
      continue;
    }

    // 1. 围栏代码块 ```
    if (trimmed.startsWith("```")) {
      const lang = trimmed.slice(3).trim();
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length && !lines[i].trim().startsWith("```")) {
        codeLines.push(lines[i]);
        i += 1;
      }
      if (i < lines.length) i += 1;
      blocks.push(<CodeBlock key={blockKey++} lang={lang} code={codeLines.join("\n")} />);
      continue;
    }

    // 2. Markdown 表格
    if (trimmed.includes("|") && i + 1 < lines.length && isTableSeparator(lines[i + 1])) {
      const headers = splitTableCells(trimmed);
      i += 2;
      const rows: string[][] = [];
      while (i < lines.length && lines[i].trim().includes("|") && lines[i].trim() !== "") {
        rows.push(splitTableCells(lines[i]));
        i += 1;
      }
      blocks.push(
        <div
          key={blockKey++}
          className="my-2 overflow-x-auto rounded-lg border border-slate-200 bg-white"
        >
          <table className="w-full text-left text-xs border-collapse">
            <thead className="bg-slate-50 border-b border-slate-200">
              <tr>
                {headers.map((h, hi) => (
                  <th key={hi} className="px-3 py-2 font-semibold text-slate-700 whitespace-nowrap">
                    {renderInline(h, false)}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-100">
              {rows.map((row, ri) => (
                <tr key={ri} className="hover:bg-slate-50/60">
                  {headers.map((_, ci) => (
                    <td key={ci} className="px-3 py-1.5 text-slate-700">
                      {renderInline(row[ci] ?? "", false)}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>,
      );
      continue;
    }

    // 3. 标题 # / ## / ###
    if (trimmed.startsWith("### ")) {
      blocks.push(
        <h4 key={blockKey++} className="text-sm font-semibold mt-2.5 mb-1">
          {renderInline(trimmed.slice(4), inverted)}
        </h4>,
      );
      i += 1;
      continue;
    }
    if (trimmed.startsWith("## ")) {
      blocks.push(
        <h3 key={blockKey++} className="text-[15px] font-semibold mt-3 mb-1.5">
          {renderInline(trimmed.slice(3), inverted)}
        </h3>,
      );
      i += 1;
      continue;
    }
    if (trimmed.startsWith("# ")) {
      blocks.push(
        <h2 key={blockKey++} className="text-base font-bold mt-3 mb-1.5">
          {renderInline(trimmed.slice(2), inverted)}
        </h2>,
      );
      i += 1;
      continue;
    }

    // 4. 无序列表
    if (trimmed.startsWith("- ") || trimmed.startsWith("* ")) {
      const items: string[] = [];
      while (
        i < lines.length &&
        (lines[i].trim().startsWith("- ") || lines[i].trim().startsWith("* "))
      ) {
        items.push(lines[i].trim().slice(2));
        i += 1;
      }
      blocks.push(
        <ul key={blockKey++} className="my-1.5 list-disc pl-5 space-y-1">
          {items.map((item, idx) => (
            <li key={idx} className="leading-relaxed">
              {renderInline(item, inverted)}
            </li>
          ))}
        </ul>,
      );
      continue;
    }

    // 5. 有序列表
    if (/^\d+\.\s+/.test(trimmed)) {
      const items: string[] = [];
      while (i < lines.length && /^\d+\.\s+/.test(lines[i].trim())) {
        items.push(lines[i].trim().replace(/^\d+\.\s+/, ""));
        i += 1;
      }
      blocks.push(
        <ol key={blockKey++} className="my-1.5 list-decimal pl-5 space-y-1">
          {items.map((item, idx) => (
            <li key={idx} className="leading-relaxed">
              {renderInline(item, inverted)}
            </li>
          ))}
        </ol>,
      );
      continue;
    }

    // 6. 引用块 >
    if (trimmed.startsWith("> ")) {
      const quoteLines: string[] = [];
      while (i < lines.length && lines[i].trim().startsWith("> ")) {
        quoteLines.push(lines[i].trim().slice(2));
        i += 1;
      }
      blocks.push(
        <blockquote
          key={blockKey++}
          className={`my-2 border-l-2 pl-3 text-xs leading-relaxed ${
            inverted ? "border-white/50 text-white/90" : "border-blue-300 text-slate-600"
          }`}
        >
          {quoteLines.map((ql, idx) => (
            <div key={idx}>{renderInline(ql, inverted)}</div>
          ))}
        </blockquote>,
      );
      continue;
    }

    // 7. 普通段落（合并连续非空普通行）
    const paraLines: string[] = [line];
    i += 1;
    while (
      i < lines.length &&
      lines[i].trim() !== "" &&
      !lines[i].trim().startsWith("#") &&
      !lines[i].trim().startsWith("```") &&
      !lines[i].trim().startsWith("- ") &&
      !lines[i].trim().startsWith("* ") &&
      !lines[i].trim().startsWith("> ") &&
      !/^\d+\.\s+/.test(lines[i].trim()) &&
      !(lines[i].trim().includes("|") && i + 1 < lines.length && isTableSeparator(lines[i + 1]))
    ) {
      paraLines.push(lines[i]);
      i += 1;
    }
    blocks.push(
      <p key={blockKey++} className="my-1 leading-relaxed whitespace-pre-wrap break-words">
        {paraLines.map((pl, idx) => (
          <Fragment key={idx}>
            {idx > 0 && <br />}
            {renderInline(pl, inverted)}
          </Fragment>
        ))}
      </p>,
    );
  }

  return <div className="space-y-1 text-sm">{blocks}</div>;
}
