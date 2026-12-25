import React, { useMemo } from "react";
import type { WatchEventKind, WatchEventSummary } from "../../types";

export type TimelineFilter = "all" | "mutations" | "reads" | "alerts";

interface EventTimelineDvrProps {
  events: WatchEventSummary[];
  selectedEventId: number | null;
  filter: TimelineFilter;
  onFilterChange: (filter: TimelineFilter) => void;
  onSelectEvent: (eventId: number) => void;
}

function formatMsTime(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  const ss = String(d.getSeconds()).padStart(2, "0");
  const ms = String(d.getMilliseconds()).padStart(3, "0");
  return `${hh}:${mm}:${ss}.${ms}`;
}

function isMutation(kind: WatchEventKind): boolean {
  return kind === "create" || kind === "modify" || kind === "delete" || kind === "revert";
}

function kindBadge(kind: WatchEventKind): { text: string; cls: string } {
  switch (kind) {
    case "create":
      return { text: "CREATE", cls: "badge-emerald" };
    case "modify":
      return { text: "MODIFY", cls: "badge-amber" };
    case "delete":
      return { text: "DELETE", cls: "badge-rose" };
    case "read":
      return { text: "READ", cls: "badge-cyan" };
    case "search":
      return { text: "SEARCH", cls: "badge-cyan" };
    case "list":
      return { text: "LIST", cls: "badge-cyan" };
    case "revert":
      return { text: "REVERT", cls: "badge-purple" };
    default:
      return { text: "TOOL", cls: "badge-blue" };
  }
}

export function EventTimelineDvr({
  events,
  selectedEventId,
  filter,
  onFilterChange,
  onSelectEvent,
}: EventTimelineDvrProps): React.JSX.Element {
  const alertEvents = useMemo(() => events.filter((e) => e.alert !== null), [events]);

  const filtered = useMemo(() => {
    return events.filter((ev) => {
      if (filter === "mutations") return isMutation(ev.kind);
      if (filter === "reads") return !isMutation(ev.kind);
      if (filter === "alerts") return ev.alert !== null;
      return true;
    });
  }, [events, filter]);

  return (
    <aside className="watch-pane watch-timeline-pane">
      <div className="pane-header">
        <div>
          <strong>实时操作流 · DVR 回放</strong>
          <span className="pane-sub">{events.length} 条记录</span>
        </div>
      </div>

      <div className="timeline-filters">
        <button
          className={`filter-pill ${filter === "all" ? "active" : ""}`}
          onClick={() => onFilterChange("all")}
        >
          全部
        </button>
        <button
          className={`filter-pill ${filter === "mutations" ? "active" : ""}`}
          onClick={() => onFilterChange("mutations")}
        >
          写入
        </button>
        <button
          className={`filter-pill ${filter === "reads" ? "active" : ""}`}
          onClick={() => onFilterChange("reads")}
        >
          读取/工具
        </button>
        <button
          className={`filter-pill ${filter === "alerts" ? "active" : ""} ${alertEvents.length > 0 ? "has-alerts" : ""}`}
          onClick={() => onFilterChange("alerts")}
        >
          ⚠️ 告警 ({alertEvents.length})
        </button>
      </div>

      {alertEvents.length > 0 && filter !== "alerts" && (
        <div
          className="timeline-alert-strip"
          onClick={() => onSelectEvent(alertEvents[0].id)}
          title="点击立即查看最新敏感告警详情"
        >
          <span>
            ⚠️ 最新告警：<strong>{alertEvents[0].rel_path}</strong>（
            {alertEvents[0].alert?.reason}）
          </span>
        </div>
      )}

      <div className="timeline-scroll">
        {filtered.length === 0 ? (
          <div className="pane-empty">
            {filter === "all"
              ? "暂无操作记录。外部 Agent 修改文件或推送 Hook 后将毫秒级显示在这里。"
              : "当前筛选条件下暂无事件。"}
          </div>
        ) : (
          filtered.map((ev) => {
            const badge = kindBadge(ev.kind);
            const active = selectedEventId === ev.id;
            const span =
              ev.focus_start_line === ev.focus_end_line
                ? `L${ev.focus_start_line}`
                : `L${ev.focus_start_line}-${ev.focus_end_line}`;
            return (
              <div
                key={ev.id}
                className={`timeline-card ${active ? "active" : ""} ${ev.alert ? `alert-${ev.alert.severity}` : ""}`}
                onClick={() => onSelectEvent(ev.id)}
              >
                <div className="timeline-card-top">
                  <span className={`event-badge ${badge.cls}`}>{badge.text}</span>
                  <span className="timeline-time">{formatMsTime(ev.timestamp)}</span>
                  <span className="timeline-id">#{ev.id}</span>
                </div>

                <div className="timeline-card-path">
                  <code title={ev.rel_path}>{ev.rel_path}</code>
                  <span className="timeline-line-span">{span}</span>
                </div>

                <div className="timeline-card-meta">
                  <span className="timeline-agent">{ev.agent_name}</span>
                  {(ev.lines_added > 0 || ev.lines_removed > 0) && (
                    <span>
                      <span className="delta-add">+{ev.lines_added}</span>{" "}
                      <span className="delta-del">-{ev.lines_removed}</span>
                    </span>
                  )}
                </div>

                {ev.alert && (
                  <div className="timeline-alert-tag">⚠️ {ev.alert.reason}</div>
                )}

                {ev.preview_line && (
                  <div className="timeline-preview">{ev.preview_line}</div>
                )}
              </div>
            );
          })
        )}
      </div>
    </aside>
  );
}
