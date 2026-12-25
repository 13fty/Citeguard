import { apiUrl } from "./base";
import type {
  CitationAnchor,
  CriticVerdict,
  ServerConfigResponse,
  SourceSnippetResponse,
  StatechartResponse,
  TaskProfile,
  TaskSummary,
  TraceableReportBundle,
} from "../types";

function bearerHeaders(token: string): Record<string, string> {
  return { Authorization: `Bearer ${token}` };
}

export async function fetchServerConfig(token: string): Promise<ServerConfigResponse> {
  const resp = await fetch(apiUrl("/api/v1/config"), { headers: bearerHeaders(token) });
  if (!resp.ok) {
    throw new Error(`HTTP ${resp.status}: ${await resp.text()}`);
  }
  return (await resp.json()) as ServerConfigResponse;
}

export async function fetchTasks(token: string): Promise<TaskSummary[]> {
  const resp = await fetch(apiUrl("/api/v1/tasks"), { headers: bearerHeaders(token) });
  if (!resp.ok) {
    throw new Error(`HTTP ${resp.status}: ${await resp.text()}`);
  }
  return (await resp.json()) as TaskSummary[];
}

export async function fetchStatechart(token: string): Promise<StatechartResponse> {
  const resp = await fetch(apiUrl("/api/v1/statechart"), { headers: bearerHeaders(token) });
  if (!resp.ok) {
    throw new Error(`HTTP ${resp.status}: ${await resp.text()}`);
  }
  return (await resp.json()) as StatechartResponse;
}

export async function fetchTaskTrace(
  token: string,
  taskId: string,
): Promise<TraceableReportBundle> {
  const resp = await fetch(apiUrl(`/api/v1/tasks/${taskId}/trace`), {
    headers: bearerHeaders(token),
  });
  if (!resp.ok) {
    throw new Error(`HTTP ${resp.status}: ${await resp.text()}`);
  }
  return (await resp.json()) as TraceableReportBundle;
}

export async function fetchSourceSnippet(
  token: string,
  taskId: string,
  cit: CitationAnchor,
): Promise<SourceSnippetResponse> {
  const params = new URLSearchParams({
    path: cit.source_path,
    start_line: String(cit.start_line),
    end_line: String(cit.end_line),
  });
  if (cit.page !== null) {
    params.set("page", String(cit.page));
  }
  const resp = await fetch(apiUrl(`/api/v1/tasks/${taskId}/source?${params.toString()}`), {
    headers: bearerHeaders(token),
  });
  if (!resp.ok) {
    throw new Error(`Unable to inspect '${cit.source_path}': HTTP ${resp.status}`);
  }
  return (await resp.json()) as SourceSnippetResponse;
}

export interface SubmitTaskInput {
  goalPrompt: string;
  workspaceRoot: string;
  profile: TaskProfile;
  modelName: string;
  enableCritic: boolean;
  criticModelName?: string;
}

export async function submitTask(token: string, input: SubmitTaskInput): Promise<TaskSummary> {
  const resp = await fetch(apiUrl(`/api/v1/tasks?profile=${input.profile}`), {
    method: "POST",
    headers: {
      ...bearerHeaders(token),
      "Content-Type": "application/json",
    },
    body: JSON.stringify({
      goal_prompt: input.goalPrompt.trim(),
      workspace_root: input.workspaceRoot.trim(),
      model_name: input.modelName.trim(),
      enable_critic: input.enableCritic,
      critic_model_name: input.criticModelName?.trim() || null,
    }),
  });
  if (!resp.ok) {
    throw new Error(`提交失败 (HTTP ${resp.status}): ${await resp.text()}`);
  }
  return (await resp.json()) as TaskSummary;
}

export async function cancelTask(token: string, taskId: string): Promise<TaskSummary> {
  const resp = await fetch(apiUrl(`/api/v1/tasks/${taskId}/cancel`), {
    method: "POST",
    headers: bearerHeaders(token),
  });
  if (!resp.ok) {
    throw new Error(`取消失败: HTTP ${resp.status}`);
  }
  return (await resp.json()) as TaskSummary;
}

export async function triggerTaskAudit(
  token: string,
  taskId: string,
  deterministicOnly: boolean,
): Promise<CriticVerdict> {
  const resp = await fetch(apiUrl(`/api/v1/tasks/${taskId}/audit`), {
    method: "POST",
    headers: {
      ...bearerHeaders(token),
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ deterministic_only: deterministicOnly }),
  });
  if (!resp.ok) {
    throw new Error(`审计失败 (HTTP ${resp.status}): ${await resp.text()}`);
  }
  return (await resp.json()) as CriticVerdict;
}

export async function downloadTaskExport(
  token: string,
  taskId: string,
  format: "markdown" | "json" | "decisions_tsv",
): Promise<void> {
  const resp = await fetch(apiUrl(`/api/v1/tasks/${taskId}/export?format=${format}`), {
    headers: bearerHeaders(token),
  });
  if (!resp.ok) {
    throw new Error(`导出失败: HTTP ${resp.status}`);
  }
  const blob = await resp.blob();
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download =
    format === "markdown"
      ? `ratm-${taskId}-report.md`
      : format === "decisions_tsv"
        ? `ratm-${taskId}-decisions.tsv`
        : `ratm-${taskId}-trace_bundle.json`;
  document.body.appendChild(anchor);
  anchor.click();
  anchor.remove();
  URL.revokeObjectURL(url);
}
