import { apiUrl } from "./base";
import type {
  RevertConflict,
  RevertRequest,
  RevertResponse,
  WatchEventDetail,
  WatchFileViewResponse,
  WatchStateResponse,
} from "../types";

function bearerHeaders(token: string): Record<string, string> {
  return { Authorization: `Bearer ${token}` };
}

export async function fetchWatchState(token: string): Promise<WatchStateResponse> {
  const resp = await fetch(apiUrl("/api/v1/watch/state"), {
    headers: bearerHeaders(token),
  });
  if (!resp.ok) {
    throw new Error(`获取监视状态失败 (HTTP ${resp.status}): ${await resp.text()}`);
  }
  return (await resp.json()) as WatchStateResponse;
}

export async function startWatchingFolder(
  token: string,
  rootPath: string,
): Promise<WatchStateResponse> {
  const resp = await fetch(apiUrl("/api/v1/watch/start"), {
    method: "POST",
    headers: {
      ...bearerHeaders(token),
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ root_path: rootPath.trim() }),
  });
  if (!resp.ok) {
    throw new Error(`开启文件夹监视失败 (HTTP ${resp.status}): ${await resp.text()}`);
  }
  return (await resp.json()) as WatchStateResponse;
}

export async function stopWatchingFolder(token: string): Promise<WatchStateResponse> {
  const resp = await fetch(apiUrl("/api/v1/watch/stop"), {
    method: "POST",
    headers: bearerHeaders(token),
  });
  if (!resp.ok) {
    throw new Error(`停止监视失败 (HTTP ${resp.status}): ${await resp.text()}`);
  }
  return (await resp.json()) as WatchStateResponse;
}

export async function fetchWatchFileView(
  token: string,
  relPath: string,
): Promise<WatchFileViewResponse> {
  const params = new URLSearchParams({ path: relPath });
  const resp = await fetch(apiUrl(`/api/v1/watch/file?${params.toString()}`), {
    headers: bearerHeaders(token),
  });
  if (!resp.ok) {
    throw new Error(`读取文件失败 (HTTP ${resp.status}): ${await resp.text()}`);
  }
  return (await resp.json()) as WatchFileViewResponse;
}

export async function fetchWatchEventDetail(
  token: string,
  eventId: number,
): Promise<WatchEventDetail> {
  const resp = await fetch(apiUrl(`/api/v1/watch/events/${eventId}`), {
    headers: bearerHeaders(token),
  });
  if (!resp.ok) {
    throw new Error(`读取事件详情失败 (HTTP ${resp.status}): ${await resp.text()}`);
  }
  return (await resp.json()) as WatchEventDetail;
}

export async function sendWatchActivityHook(
  token: string,
  payload: Record<string, unknown>,
): Promise<{ accepted: boolean; event?: WatchEventDetail; reason?: string }> {
  const resp = await fetch(apiUrl("/api/v1/watch/activity"), {
    method: "POST",
    headers: {
      ...bearerHeaders(token),
      "Content-Type": "application/json",
    },
    body: JSON.stringify(payload),
  });
  if (!resp.ok) {
    throw new Error(`推送 Hook 活动失败 (HTTP ${resp.status}): ${await resp.text()}`);
  }
  return (await resp.json()) as {
    accepted: boolean;
    event?: WatchEventDetail;
    reason?: string;
  };
}

export type RevertOutcome =
  | { ok: true; data: RevertResponse }
  | { ok: false; conflict: RevertConflict };

export async function revertWatchedFile(
  token: string,
  req: RevertRequest,
): Promise<RevertOutcome> {
  const resp = await fetch(apiUrl("/api/v1/watch/revert"), {
    method: "POST",
    headers: {
      ...bearerHeaders(token),
      "Content-Type": "application/json",
    },
    body: JSON.stringify(req),
  });
  if (resp.status === 409) {
    const conflict = (await resp.json()) as RevertConflict;
    return { ok: false, conflict };
  }
  if (!resp.ok) {
    throw new Error(`回滚失败 (HTTP ${resp.status}): ${await resp.text()}`);
  }
  const data = (await resp.json()) as RevertResponse;
  return { ok: true, data };
}
