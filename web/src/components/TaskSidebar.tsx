import React from "react";
import type { TaskSummary } from "../types";
import { criticBadgeClass, statusBadgeClass } from "./badges";

interface TaskSidebarProps {
  tasks: TaskSummary[];
  selectedTaskId: string | null;
  onSelectTask: (taskId: string) => void;
}

export function TaskSidebar({
  tasks,
  selectedTaskId,
  onSelectTask,
}: TaskSidebarProps): React.JSX.Element {
  return (
    <aside className="sidebar-card">
      <div
        style={{
          display: "flex",
          justifyContent: "space-between",
          alignItems: "center",
          marginBottom: 10,
        }}
      >
        <strong>持久化任务队列 ({tasks.length})</strong>
      </div>
      {tasks.length === 0 ? (
        <p style={{ fontSize: "0.85rem", color: "#64748b" }}>
          暂无任务。可运行 <code>uv run ratm demo</code> 或点击右上角新建研究任务。
        </p>
      ) : (
        tasks.map((t) => (
          <div
            key={t.id}
            className={`task-item ${selectedTaskId === t.id ? "active" : ""}`}
            onClick={() => onSelectTask(t.id)}
          >
            <div
              style={{
                display: "flex",
                justifyContent: "space-between",
                alignItems: "center",
                gap: 6,
              }}
            >
              <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                <span className={statusBadgeClass(t.status)}>{t.status}</span>
                {t.critic_verdict && (
                  <span className={criticBadgeClass(t.critic_verdict.verdict)}>
                    L4:{t.critic_verdict.verdict}
                  </span>
                )}
              </div>
              <small style={{ color: "#64748b" }}>
                epoch {t.lease_epoch}
                {t.resume_count > 0 ? ` · 恢复×${t.resume_count}` : ""}
              </small>
            </div>
            <div className="task-goal-preview">{t.goal_prompt}</div>
            <small style={{ color: "#64748b", fontFamily: "monospace" }}>
              {t.id.slice(0, 14)}… · {t.prompt_tokens + t.completion_tokens} tok
            </small>
          </div>
        ))
      )}
    </aside>
  );
}
