import { apiUrl } from "./base";
import type { AuditTraceEntry, SseConnectionState } from "../types";

export interface SseSubscriptionOptions {
  taskId: string;
  token: string;
  initialCursor: number;
  onEvent: (event: AuditTraceEntry) => void;
  onStatusChange: (state: SseConnectionState) => void;
  onError: (message: string) => void;
}

/**
 * Bearer-authenticated SSE stream consumer built on `fetch` + `ReadableStream`
 * with `Last-Event-ID` cursor resumption (avoids leaking tokens in query strings).
 */
export function subscribeTaskEvents(options: SseSubscriptionOptions): () => void {
  const controller = new AbortController();
  let lastEventId = options.initialCursor;
  let closed = false;

  async function pumpStream(): Promise<void> {
    let attempt = 0;
    while (!closed && !controller.signal.aborted) {
      options.onStatusChange(attempt === 0 ? "connecting" : "reconnecting");
      try {
        const headers: Record<string, string> = {
          Authorization: `Bearer ${options.token}`,
          Accept: "text/event-stream",
        };
        if (lastEventId > 0) {
          headers["Last-Event-ID"] = String(lastEventId);
        }
        const resp = await fetch(
          apiUrl(`/api/v1/tasks/${options.taskId}/events?after_id=${lastEventId}&follow=true`),
          {
            headers,
            signal: controller.signal,
          },
        );
        if (!resp.ok || !resp.body) {
          throw new Error(`SSE stream HTTP ${resp.status}`);
        }
        options.onStatusChange("live");
        attempt = 0;

        const reader = resp.body.getReader();
        const decoder = new TextDecoder();
        let buffer = "";

        while (!closed) {
          const { value, done } = await reader.read();
          if (done) {
            break;
          }
          buffer += decoder.decode(value, { stream: true });
          const frames = buffer.split("\n\n");
          buffer = frames.pop() ?? "";

          for (const frame of frames) {
            let frameId: number | null = null;
            const dataLines: string[] = [];
            for (const rawLine of frame.split("\n")) {
              const line = rawLine.trimEnd();
              if (line.startsWith("id:")) {
                const parsed = Number.parseInt(line.slice(3).trim(), 10);
                if (!Number.isNaN(parsed)) {
                  frameId = parsed;
                }
              } else if (line.startsWith("data:")) {
                dataLines.push(line.slice(5).trim());
              }
            }
            if (dataLines.length > 0) {
              const parsed = JSON.parse(dataLines.join("\n")) as AuditTraceEntry;
              lastEventId = Math.max(lastEventId, frameId ?? parsed.id);
              options.onEvent(parsed);
            }
          }
        }
        // Server closed stream cleanly (e.g., task reached terminal status)
        options.onStatusChange("closed");
        return;
      } catch (err) {
        if (closed || controller.signal.aborted) {
          return;
        }
        attempt += 1;
        options.onError(`SSE 连接中断 (${String(err)}), 正在自动续传...`);
        const backoffMs = Math.min(4000, 500 * attempt);
        await new Promise((resolve) => window.setTimeout(resolve, backoffMs));
      }
    }
  }

  void pumpStream();

  return () => {
    closed = true;
    controller.abort();
    options.onStatusChange("idle");
  };
}
