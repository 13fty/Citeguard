import { apiUrl } from "./base";
import type { SseConnectionState, WatchStreamMessage } from "../types";

export interface WatchSseOptions {
  token: string;
  onMessage: (msg: WatchStreamMessage) => void;
  onLagged: () => void;
  onStatusChange: (state: SseConnectionState) => void;
  onError: (message: string) => void;
}

/**
 * Bearer-authenticated SSE stream consumer for `/api/v1/watch/stream` using
 * `fetch` + `ReadableStream` with automatic exponential backoff reconnect.
 */
export function subscribeWatchStream(options: WatchSseOptions): () => void {
  const controller = new AbortController();
  let closed = false;

  async function pump(): Promise<void> {
    let attempt = 0;
    while (!closed && !controller.signal.aborted) {
      options.onStatusChange(attempt === 0 ? "connecting" : "reconnecting");
      try {
        const resp = await fetch(apiUrl("/api/v1/watch/stream"), {
          headers: {
            Authorization: `Bearer ${options.token}`,
            Accept: "text/event-stream",
          },
          signal: controller.signal,
        });
        if (!resp.ok || !resp.body) {
          throw new Error(`Watch SSE HTTP ${resp.status}`);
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
            let eventName = "message";
            const dataLines: string[] = [];
            for (const rawLine of frame.split("\n")) {
              const line = rawLine.trimEnd();
              if (line.startsWith("event:")) {
                eventName = line.slice(6).trim();
              } else if (line.startsWith("data:")) {
                dataLines.push(line.slice(5).trim());
              }
            }
            if (dataLines.length === 0) {
              continue;
            }
            if (eventName === "ready") {
              continue;
            }
            if (eventName === "lagged") {
              options.onLagged();
              continue;
            }
            try {
              const parsed = JSON.parse(dataLines.join("\n")) as WatchStreamMessage;
              options.onMessage(parsed);
            } catch {
              // Skip malformed frame
            }
          }
        }
      } catch (err) {
        if (closed || controller.signal.aborted) {
          return;
        }
        attempt += 1;
        options.onError(`实时监视流连接中断 (${String(err)}), 正在重连...`);
        const backoffMs = Math.min(4000, 400 * attempt);
        await new Promise((resolve) => window.setTimeout(resolve, backoffMs));
      }
    }
  }

  void pump();

  return () => {
    closed = true;
    controller.abort();
    options.onStatusChange("idle");
  };
}
