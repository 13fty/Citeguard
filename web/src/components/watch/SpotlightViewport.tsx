import React, { useEffect, useRef } from "react";
import type {
  DiffHunk,
  RevertTarget,
  WatchEventDetail,
  WatchEventKind,
  WatchFileViewResponse,
} from "../../types";
import { highlightCodeLine } from "../../utils/syntaxHighlight";

export type SpotlightViewMode = "diff" | "source";

interface SpotlightViewportProps {
  activeEvent: WatchEventDetail | null;
  pinnedFileView: WatchFileViewResponse | null;
  isHistoricalDvr: boolean;
  autoFollow: boolean;
  viewMode: SpotlightViewMode;
  desktopMode: boolean;
  rootPath: string;
  onChangeViewMode: (mode: SpotlightViewMode) => void;
  onReturnToLive: () => void;
  onRequestRevert: (relPath: string, target: RevertTarget, eventId?: number) => void;
  onRevealFile: (absPath: string) => void;
  onOpenHookModal: () => void;
}

function kindMeta(kind: WatchEventKind): { label: string; cls: string; icon: string } {
  switch (kind) {
    case "create":
      return { label: "CREATE", cls: "badge-emerald", icon: "✨" };
    case "modify":
      return { label: "MODIFY", cls: "badge-amber", icon: "✏️" };
    case "delete":
      return { label: "DELETE", cls: "badge-rose", icon: "🗑️" };
    case "read":
      return { label: "READ", cls: "badge-cyan", icon: "👁️" };
    case "search":
      return { label: "SEARCH", cls: "badge-cyan", icon: "🔍" };
    case "list":
      return { label: "LIST", cls: "badge-cyan", icon: "📂" };
    case "revert":
      return { label: "REVERT", cls: "badge-purple", icon: "↩️" };
    default:
      return { label: "TOOL", cls: "badge-blue", icon: "⚡" };
  }
}

function formatLineRange(start: number, end: number): string {
  if (start <= 0) return "L1";
  return start === end ? `L${start}` : `L${start}–L${end}`;
}

export function SpotlightViewport({
  activeEvent,
  pinnedFileView,
  isHistoricalDvr,
  autoFollow,
  viewMode,
  desktopMode,
  rootPath,
  onChangeViewMode,
  onReturnToLive,
  onRequestRevert,
  onRevealFile,
  onOpenHookModal,
}: SpotlightViewportProps): React.JSX.Element {
  const focusAnchorRef = useRef<HTMLDivElement | null>(null);

  const displayPath = pinnedFileView?.rel_path ?? activeEvent?.rel_path ?? null;
  const focusStart = pinnedFileView ? 1 : (activeEvent?.focus_start_line ?? 1);
  const focusEnd = pinnedFileView ? 1 : (activeEvent?.focus_end_line ?? focusStart);
  const eventIdKey = pinnedFileView ? `file:${pinnedFileView.rel_path}` : `ev:${activeEvent?.id ?? 0}`;

  useEffect(() => {
    if (focusAnchorRef.current) {
      focusAnchorRef.current.scrollIntoView({
        behavior: "smooth",
        block: "center",
      });
    }
  }, [eventIdKey, viewMode]);

  if (!activeEvent && !pinnedFileView) {
    return (
      <section className="watch-pane spotlight-pane">
        <div className="spotlight-idle">
          <div className="radar-ring">
            <div className="radar-sweep" />
            <span className="radar-core">👁️</span>
          </div>
          <h3>实时聚光灯监视已就绪</h3>
          <p>
            只要其他 Agent（Claude Code、Cursor、Codex、Antigravity、Aider 等）或本地脚本修改此文件夹内的任何文件，
            视口将自动跳转到对应文件并高亮精确改动行号。
          </p>
          <div className="spotlight-idle-actions">
            <button className="btn-primary" onClick={onOpenHookModal}>
              🔌 接入 Hook（连读取与搜索也实时透视）
            </button>
          </div>
          <div className="spotlight-idle-tip">
            提示：也可以直接点击左侧文件树中的任意文件预览当前源码。
          </div>
        </div>
      </section>
    );
  }

  const hunks: DiffHunk[] = pinnedFileView
    ? pinnedFileView.baseline_diff_hunks
    : (activeEvent?.hunks ?? []);
  const sourceLines: string[] = pinnedFileView
    ? pinnedFileView.lines
    : (activeEvent?.after_lines ?? activeEvent?.before_lines ?? []);
  const effectiveMode: SpotlightViewMode =
    viewMode === "diff" && hunks.length === 0 && sourceLines.length > 0 ? "source" : viewMode;

  const meta = activeEvent && !pinnedFileView ? kindMeta(activeEvent.kind) : null;
  const isReadOrSearch =
    !pinnedFileView &&
    activeEvent !== null &&
    (activeEvent.kind === "read" || activeEvent.kind === "search" || activeEvent.kind === "list");

  const canRevertBeforeEvent =
    !pinnedFileView && activeEvent !== null && activeEvent.can_revert;
  const canRevertBaseline = pinnedFileView
    ? pinnedFileView.modified_from_baseline
    : activeEvent !== null && activeEvent.can_revert;

  const fullAbsPath =
    displayPath && displayPath !== "." && rootPath
      ? `${rootPath.replace(/\/+$/, "")}/${displayPath}`
      : rootPath;

  return (
    <section className="watch-pane spotlight-pane">
      {/* DVR Historical Playback or Pinned File Notice Banner */}
      {isHistoricalDvr && activeEvent && (
        <div className="dvr-banner">
          <span>
            ⏪ 正在回放历史事件 <strong>#{activeEvent.id}</strong>（
            {new Date(activeEvent.timestamp).toLocaleTimeString()} · {activeEvent.rel_path}:
            {formatLineRange(activeEvent.focus_start_line, activeEvent.focus_end_line)}）
          </span>
          <button className="btn-micro btn-return-live" onClick={onReturnToLive}>
            回到实时 LIVE ▸
          </button>
        </div>
      )}

      {pinnedFileView && (
        <div className="dvr-banner pinned">
          <span>
            📌 正在自由查看文件 <strong>{pinnedFileView.rel_path}</strong>
            {pinnedFileView.modified_from_baseline ? "（相对打开前已有改动）" : "（未改动）"}
          </span>
          <button className="btn-micro btn-return-live" onClick={onReturnToLive}>
            恢复自动跟随 LIVE ▸
          </button>
        </div>
      )}

      {/* Sensitive Alert Banner inside Spotlight */}
      {!pinnedFileView && activeEvent?.alert && (
        <div className={`spotlight-alert ${activeEvent.alert.severity}`}>
          <strong>
            ⚠️ {activeEvent.alert.severity === "high" ? "高危变更告警" : "核心配置变更提示"}：
          </strong>
          <span>{activeEvent.alert.reason}</span>
          <code className="alert-rule-tag">{activeEvent.alert.rule}</code>
        </div>
      )}

      {/* Floating Computer-Use Agent Cursor & File Header */}
      <div className="spotlight-header">
        <div className="spotlight-file-info">
          <div className="spotlight-breadcrumb">
            {meta && <span className={`event-badge ${meta.cls}`}>{meta.label}</span>}
            <code className="spotlight-path">{displayPath}</code>
            {!pinnedFileView && activeEvent && (
              <span className="spotlight-lines-pill">
                {formatLineRange(activeEvent.focus_start_line, activeEvent.focus_end_line)}
              </span>
            )}
            {!pinnedFileView && activeEvent && (activeEvent.lines_added > 0 || activeEvent.lines_removed > 0) && (
              <span className="spotlight-delta">
                <span className="delta-add">+{activeEvent.lines_added}</span>
                <span className="delta-del">-{activeEvent.lines_removed}</span>
              </span>
            )}
          </div>

          {!pinnedFileView && activeEvent && (
            <div className="agent-cursor-bar">
              <span className={`agent-cursor-pill ${isReadOrSearch ? "scan" : "edit"}`}>
                <span className={`pulse-dot ${autoFollow && !isHistoricalDvr ? "emerald" : "blue"}`} />
                <span>
                  {meta?.icon} <strong>{activeEvent.agent_name}</strong>
                  {activeEvent.agent_pid ? ` (PID ${activeEvent.agent_pid})` : ""}
                </span>
                <span className="cursor-sep">·</span>
                <span>{activeEvent.summary}</span>
              </span>
            </div>
          )}
        </div>

        <div className="spotlight-actions">
          <div className="segmented-control">
            <button
              className={effectiveMode === "diff" ? "active" : ""}
              disabled={hunks.length === 0}
              onClick={() => onChangeViewMode("diff")}
            >
              行级 Diff {hunks.length > 0 ? `(${hunks.length})` : ""}
            </button>
            <button
              className={effectiveMode === "source" ? "active" : ""}
              disabled={sourceLines.length === 0}
              onClick={() => onChangeViewMode("source")}
            >
              完整源码 ({sourceLines.length})
            </button>
          </div>

          {displayPath && displayPath !== "." && canRevertBeforeEvent && activeEvent && (
            <button
              className="btn-compact btn-revert"
              onClick={() => onRequestRevert(displayPath, "before_event", activeEvent.id)}
              title="将此文件恢复到该次变更之前的内容"
            >
              ↩ 回滚此变更
            </button>
          )}
          {displayPath && displayPath !== "." && canRevertBaseline && (
            <button
              className="btn-compact btn-revert-subtle"
              onClick={() => onRequestRevert(displayPath, "session_baseline")}
              title="将此文件彻底恢复到打开文件夹时的初始状态"
            >
              还原到打开前
            </button>
          )}
          {desktopMode && fullAbsPath && (
            <button
              className="btn-compact btn-dark-ghost"
              onClick={() => onRevealFile(fullAbsPath)}
              title="在 Finder 中显示该文件"
            >
              Finder
            </button>
          )}
        </div>
      </div>

      {/* Main Dark Code / Diff Canvas */}
      <div className="spotlight-canvas">
        {effectiveMode === "diff" && hunks.length > 0 ? (
          <div className="diff-container">
            {hunks.map((hunk, hunkIdx) => {
              let anchoredInThisHunk = false;
              return (
                <div key={`${hunk.old_start}-${hunk.new_start}-${hunkIdx}`} className="diff-hunk">
                  <div className="diff-hunk-header">
                    @@ -{hunk.old_start},{hunk.old_lines} +{hunk.new_start},{hunk.new_lines} @@
                  </div>
                  {hunk.lines.map((line, lineIdx) => {
                    const isFirstChange =
                      hunkIdx === 0 &&
                      !anchoredInThisHunk &&
                      (line.kind === "added" || line.kind === "removed");
                    if (isFirstChange) {
                      anchoredInThisHunk = true;
                    }
                    const marker =
                      line.kind === "added" ? "+" : line.kind === "removed" ? "-" : " ";
                    return (
                      <div
                        key={lineIdx}
                        ref={isFirstChange ? focusAnchorRef : undefined}
                        className={`diff-row diff-${line.kind} ${isFirstChange ? "focus-pulse" : ""}`}
                      >
                        <span className="gutter-ln old">{line.old_line_no ?? ""}</span>
                        <span className="gutter-ln new">{line.new_line_no ?? ""}</span>
                        <span className="gutter-sign">{marker}</span>
                        <span className="code-text">
                          {highlightCodeLine(line.text, displayPath ?? undefined)}
                        </span>
                      </div>
                    );
                  })}
                </div>
              );
            })}
            {!pinnedFileView && activeEvent?.truncated && (
              <div className="diff-truncated-note">
                变更行数超过单次展示上限（1,500 行），已截断显示；可切换「完整源码」查看。
              </div>
            )}
          </div>
        ) : sourceLines.length > 0 ? (
          <div className="source-container">
            {sourceLines.map((text, idx) => {
              const ln = idx + 1;
              const isHighlighted =
                !pinnedFileView && activeEvent !== null && ln >= focusStart && ln <= focusEnd;
              const isAnchor = !pinnedFileView && activeEvent !== null && ln === focusStart;
              return (
                <div
                  key={ln}
                  ref={isAnchor ? focusAnchorRef : undefined}
                  className={`src-row ${
                    isHighlighted
                      ? isReadOrSearch
                        ? "spotlight-scan"
                        : "spotlight-edit"
                      : ""
                  }`}
                >
                  <span className="gutter-ln single">{ln}</span>
                  <span className="code-text">
                    {highlightCodeLine(text, displayPath ?? undefined)}
                  </span>
                </div>
              );
            })}
          </div>
        ) : (
          <div className="spotlight-empty-file">
            {!pinnedFileView && activeEvent?.kind === "delete"
              ? "文件已从磁盘删除（可点击右上角「↩ 回滚此变更」一键找回）。"
              : !pinnedFileView && activeEvent?.query
                ? `检索关键词：${activeEvent.query}`
                : "暂无可展示的文本行（可能是二进制文件、目录扫描或空文件）。"}
          </div>
        )}
      </div>
    </section>
  );
}
