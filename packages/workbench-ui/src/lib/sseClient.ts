import type { PlatformAdapter } from "../platform/PlatformAdapter";
import type { ActiveStep, RunSummary } from "./types";

export interface ProgressFrame {
  id: string | null;
  run: RunSummary;
  active_steps: ActiveStep[];
}

export interface ProgressStreamHandlers {
  onConnected: () => void;
  onProgress: (frame: ProgressFrame) => void;
  onResyncRequired: (reason: string) => void;
  onAuthLost: () => void;
  onDisconnected: () => void;
}

/**
 * 基于 fetch + Authorization 请求头的 SSE 读取器（符合 OpenAPI 契约：严禁在 URL 传递令牌）。
 * 收到旧 projection_version 自动忽略；遇 resync_required 通知调用方重新拉取快照。
 */
export function subscribeRunProgressStream(
  adapter: PlatformAdapter,
  projectId: string,
  runId: string,
  cursor: string,
  handlers: ProgressStreamHandlers,
): () => void {
  const controller = new AbortController();

  void (async () => {
    try {
      const token = await adapter.auth.getAccessToken();
      const headers: Record<string, string> = {
        Accept: "text/event-stream",
        "X-Project-Id": projectId,
      };
      if (token) {
        headers.Authorization = `Bearer ${token}`;
      }
      if (cursor) {
        headers["Last-Event-ID"] = cursor;
      }

      const url = `${adapter.apiBaseUrl}/api/v1/test/runs/${encodeURIComponent(runId)}/progress-stream`;
      const resp = await fetch(url, {
        method: "GET",
        headers,
        credentials: "include",
        signal: controller.signal,
      });

      if (resp.status === 401 || resp.status === 403 || resp.status === 404) {
        handlers.onAuthLost();
        return;
      }
      if (!resp.ok || !resp.body) {
        handlers.onDisconnected();
        return;
      }

      handlers.onConnected();
      const reader = resp.body.getReader();
      const decoder = new TextDecoder();
      let buffer = "";

      while (!controller.signal.aborted) {
        const { value, done } = await reader.read();
        if (done) {
          break;
        }
        buffer += decoder.decode(value, { stream: true });
        const blocks = buffer.split("\n\n");
        buffer = blocks.pop() ?? "";

        for (const block of blocks) {
          const lines = block.split(/\r?\n/);
          let eventType = "message";
          let eventId: string | null = null;
          const dataLines: string[] = [];

          for (const line of lines) {
            if (line.startsWith(":")) {
              continue;
            }
            if (line.startsWith("event:")) {
              eventType = line.slice(6).trim();
            } else if (line.startsWith("id:")) {
              eventId = line.slice(3).trim();
            } else if (line.startsWith("data:")) {
              dataLines.push(line.slice(5).trim());
            }
          }

          if (dataLines.length === 0) {
            continue;
          }
          const payloadText = dataLines.join("\n");
          let parsed: unknown;
          try {
            parsed = JSON.parse(payloadText);
          } catch {
            continue;
          }

          if (eventType === "resync_required") {
            const reason =
              typeof parsed === "object" &&
              parsed !== null &&
              "reason" in parsed &&
              typeof (parsed as { reason: unknown }).reason === "string"
                ? (parsed as { reason: string }).reason
                : "cursor_expired";
            handlers.onResyncRequired(reason);
            return;
          }

          if (
            eventType === "progress" &&
            typeof parsed === "object" &&
            parsed !== null &&
            "run" in parsed &&
            "active_steps" in parsed
          ) {
            const frame = parsed as { run: RunSummary; active_steps: ActiveStep[] };
            handlers.onProgress({
              id: eventId,
              run: frame.run,
              active_steps: frame.active_steps,
            });
          }
        }
      }

      if (!controller.signal.aborted) {
        handlers.onDisconnected();
      }
    } catch {
      if (!controller.signal.aborted) {
        handlers.onDisconnected();
      }
    }
  })();

  return () => {
    controller.abort();
  };
}
