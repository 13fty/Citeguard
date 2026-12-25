import React, { useCallback, useEffect, useState } from "react";
import {
  pickFolderNative,
  revealInFinder,
  subscribeNativeFolderDrop,
} from "../../api/desktop";
import {
  fetchWatchEventDetail,
  fetchWatchFileView,
  fetchWatchState,
  revertWatchedFile,
  sendWatchActivityHook,
  startWatchingFolder,
  stopWatchingFolder,
} from "../../api/watchClient";
import { subscribeWatchStream } from "../../api/watchSse";
import type {
  RevertConflict,
  RevertTarget,
  ServerConfigResponse,
  SseConnectionState,
  WatchEventDetail,
  WatchFileViewResponse,
  WatchStateResponse,
  WatchStreamMessage,
} from "../../types";
import { EventTimelineDvr, type TimelineFilter } from "./EventTimelineDvr";
import { FileTreeHeatmap } from "./FileTreeHeatmap";
import { HookSetupModal } from "./HookSetupModal";
import { MissionControlBar } from "./MissionControlBar";
import { RevertConfirmModal } from "./RevertConfirmModal";
import { SpotlightViewport, type SpotlightViewMode } from "./SpotlightViewport";

interface LiveMonitorViewProps {
  token: string;
  desktopMode: boolean;
  serverConfig: ServerConfigResponse | null;
  initialFolder: string | null;
  onLaunchRatmResearch: (rootPath: string) => void;
  onError: (msg: string | null) => void;
}

interface PendingRevert {
  relPath: string;
  target: RevertTarget;
  eventId?: number;
  expectedSha?: string | null;
}

const EMPTY_WATCH_STATE: WatchStateResponse = {
  active: false,
  root_path: null,
  root_name: null,
  started_at: null,
  stats: {
    files_indexed: 0,
    truncated_index: false,
    total_events: 0,
    alert_count: 0,
    modified_files_count: 0,
  },
  detected_agents: [],
  files: [],
  recent_events: [],
  latest_event_detail: null,
};

export function LiveMonitorView({
  token,
  desktopMode,
  serverConfig,
  initialFolder,
  onLaunchRatmResearch,
  onError,
}: LiveMonitorViewProps): React.JSX.Element {
  const [watchState, setWatchState] = useState<WatchStateResponse>(EMPTY_WATCH_STATE);
  const [watchSseState, setWatchSseState] = useState<SseConnectionState>("idle");
  const [autoFollow, setAutoFollow] = useState<boolean>(true);
  const [viewMode, setViewMode] = useState<SpotlightViewMode>("diff");
  const [activeEvent, setActiveEvent] = useState<WatchEventDetail | null>(null);
  const [pinnedFileView, setPinnedFileView] = useState<WatchFileViewResponse | null>(null);
  const [livePulsePath, setLivePulsePath] = useState<string | null>(null);
  const [timelineFilter, setTimelineFilter] = useState<TimelineFilter>("all");
  const [manualFolderInput, setManualFolderInput] = useState<string>("");
  const [startingFolder, setStartingFolder] = useState<boolean>(false);
  const [dragHovering, setDragHovering] = useState<boolean>(false);
  const [showHookModal, setShowHookModal] = useState<boolean>(false);
  const [pendingRevert, setPendingRevert] = useState<PendingRevert | null>(null);
  const [revertConflict, setRevertConflict] = useState<RevertConflict | null>(null);
  const [reverting, setReverting] = useState<boolean>(false);

  const loadWatchState = useCallback(async (): Promise<void> => {
    try {
      const st = await fetchWatchState(token);
      setWatchState(st);
      if (st.latest_event_detail) {
        setActiveEvent(st.latest_event_detail);
      } else {
        setActiveEvent(null);
      }
      setPinnedFileView(null);
    } catch (err) {
      onError(String(err));
    }
  }, [onError, token]);

  const openFolderToWatch = useCallback(
    async (folderPath: string): Promise<void> => {
      const cleaned = folderPath.trim();
      if (!cleaned) return;
      setStartingFolder(true);
      try {
        const st = await startWatchingFolder(token, cleaned);
        setWatchState(st);
        setActiveEvent(st.latest_event_detail);
        setPinnedFileView(null);
        setAutoFollow(true);
        setTimelineFilter("all");
        setLivePulsePath(null);
        onError(null);
      } catch (err) {
        onError(String(err));
      } finally {
        setStartingFolder(false);
      }
    },
    [onError, token],
  );

  // Initial sync & optional CLI-provided desktop initial folder
  useEffect(() => {
    let active = true;
    void (async () => {
      try {
        const st = await fetchWatchState(token);
        if (!active) return;
        if (st.active) {
          setWatchState(st);
          setActiveEvent(st.latest_event_detail);
        } else if (initialFolder) {
          await openFolderToWatch(initialFolder);
        }
      } catch (err) {
        if (active) onError(String(err));
      }
    })();
    return () => {
      active = false;
    };
  }, [initialFolder, onError, openFolderToWatch, token]);

  // Native Tauri macOS Finder folder drag-and-drop listener
  useEffect(() => {
    return subscribeNativeFolderDrop(
      (droppedPath) => {
        void openFolderToWatch(droppedPath);
      },
      (hovering) => {
        setDragHovering(hovering);
      },
    );
  }, [openFolderToWatch]);

  // Real-time SSE stream subscription for WatchEvents + Agent Radar
  useEffect(() => {
    if (!watchState.active) {
      setWatchSseState("idle");
      return;
    }

    return subscribeWatchStream({
      token,
      onStatusChange: setWatchSseState,
      onError: (msg) => onError(msg),
      onLagged: () => {
        void loadWatchState();
      },
      onMessage: (msg: WatchStreamMessage) => {
        if (msg.type === "agents_update") {
          setWatchState((prev) => ({
            ...prev,
            detected_agents: msg.detected_agents,
          }));
          return;
        }
        if (msg.type === "session_reset") {
          void loadWatchState();
          return;
        }
        if (msg.type === "watch_event") {
          const ev = msg.event;
          setWatchState((prev) => {
            let nextFiles = prev.files;
            if (msg.file_entry) {
              const idx = prev.files.findIndex((f) => f.rel_path === msg.file_entry!.rel_path);
              if (idx >= 0) {
                nextFiles = [...prev.files];
                nextFiles[idx] = msg.file_entry;
              } else {
                nextFiles = [...prev.files, msg.file_entry].sort((a, b) =>
                  a.rel_path.localeCompare(b.rel_path),
                );
              }
            }
            const dedupedEvents = [
              ev,
              ...prev.recent_events.filter((existing) => existing.id !== ev.id),
            ].slice(0, 500);
            return {
              ...prev,
              stats: msg.stats,
              files: nextFiles,
              recent_events: dedupedEvents,
              latest_event_detail: ev,
            };
          });

          if (ev.rel_path && ev.rel_path !== ".") {
            setLivePulsePath(ev.rel_path);
            window.setTimeout(() => {
              setLivePulsePath((cur) => (cur === ev.rel_path ? null : cur));
            }, 2600);
          }

          setAutoFollow((currentlyFollowing) => {
            if (currentlyFollowing) {
              setPinnedFileView(null);
              setActiveEvent(ev);
              setViewMode(ev.hunks.length > 0 ? "diff" : "source");
            }
            return currentlyFollowing;
          });
        }
      },
    });
  }, [loadWatchState, onError, token, watchState.active]);

  async function handlePickFolder(): Promise<void> {
    if (desktopMode) {
      const picked = await pickFolderNative();
      if (picked) {
        await openFolderToWatch(picked);
      }
      return;
    }
    const fallback = window.prompt(
      "请输入要监视的本地文件夹绝对路径（需在允许根目录内）：",
      watchState.root_path ?? serverConfig?.allowed_workspace_roots[0] ?? "",
    );
    if (fallback && fallback.trim()) {
      await openFolderToWatch(fallback.trim());
    }
  }

  async function handleStopWatch(): Promise<void> {
    try {
      const st = await stopWatchingFolder(token);
      setWatchState(st);
      setActiveEvent(null);
      setPinnedFileView(null);
      setLivePulsePath(null);
      onError(null);
    } catch (err) {
      onError(String(err));
    }
  }

  async function handleSelectFile(relPath: string): Promise<void> {
    setAutoFollow(false);
    try {
      const view = await fetchWatchFileView(token, relPath);
      setPinnedFileView(view);
      setViewMode(view.baseline_diff_hunks.length > 0 ? "diff" : "source");
      onError(null);
    } catch (err) {
      onError(String(err));
    }
  }

  async function handleSelectEvent(eventId: number): Promise<void> {
    const isLatest = watchState.recent_events[0]?.id === eventId;
    setAutoFollow(isLatest);
    setPinnedFileView(null);
    try {
      const detail = await fetchWatchEventDetail(token, eventId);
      setActiveEvent(detail);
      setViewMode(detail.hunks.length > 0 ? "diff" : "source");
      onError(null);
    } catch (err) {
      onError(String(err));
    }
  }

  function handleReturnToLive(): void {
    setAutoFollow(true);
    setPinnedFileView(null);
    if (watchState.latest_event_detail) {
      setActiveEvent(watchState.latest_event_detail);
      setViewMode(watchState.latest_event_detail.hunks.length > 0 ? "diff" : "source");
    }
  }

  function handleRequestRevert(relPath: string, target: RevertTarget, eventId?: number): void {
    const tracked = watchState.files.find((f) => f.rel_path === relPath);
    setRevertConflict(null);
    setPendingRevert({
      relPath,
      target,
      eventId,
      expectedSha: tracked?.current_sha256 ?? null,
    });
  }

  async function handleConfirmRevert(force: boolean): Promise<void> {
    if (!pendingRevert) return;
    setReverting(true);
    try {
      const outcome = await revertWatchedFile(token, {
        rel_path: pendingRevert.relPath,
        target: pendingRevert.target,
        event_id: pendingRevert.eventId,
        expected_current_sha256: pendingRevert.expectedSha,
        force,
      });
      if (!outcome.ok) {
        setRevertConflict(outcome.conflict);
        return;
      }
      setPendingRevert(null);
      setRevertConflict(null);
      setPinnedFileView(null);
      setActiveEvent(outcome.data.event);
      setViewMode("diff");
      onError(null);
    } catch (err) {
      onError(String(err));
    } finally {
      setReverting(false);
    }
  }

  async function handleSendTestHook(): Promise<void> {
    const sample =
      watchState.files.find((f) => !f.is_binary && !f.deleted)?.rel_path ?? "README.md";
    try {
      await sendWatchActivityHook(token, {
        agent_name: "Claude Code (Hook Test)",
        action: "read",
        file_path: sample,
        start_line: 1,
        end_line: 25,
        tool_name: "Read",
        summary: `Hook 测试：实时读取 ${sample} L1-L25`,
      });
      setShowHookModal(false);
      setAutoFollow(true);
      onError(null);
    } catch (err) {
      onError(String(err));
    }
  }

  const latestEventId = watchState.recent_events[0]?.id ?? null;
  const isHistoricalDvr =
    !pinnedFileView &&
    activeEvent !== null &&
    latestEventId !== null &&
    activeEvent.id !== latestEventId;

  const activeFilePath = pinnedFileView?.rel_path ?? activeEvent?.rel_path ?? null;

  return (
    <div className="monitor-root">
      {dragHovering && (
        <div className="drop-overlay">
          <div className="drop-overlay-card">
            <span className="drop-overlay-icon">📂</span>
            <h2>松开鼠标，立即实时监视此文件夹</h2>
            <p>将切换为新的单文件夹内存会话，自动追踪外部 Agent 的每一行改动</p>
          </div>
        </div>
      )}

      {!watchState.active ? (
        <div className="dropzone-hero">
          <div className="dropzone-card">
            <div className="dropzone-badge">COMPUTER-USE LIVE AGENT MONITOR</div>
            <div className="dropzone-icon">🛰️</div>
            <h2>把文件夹拖入这里，实时看见任何 Agent 正在改哪一行</h2>
            <p className="dropzone-desc">
              无论是 <strong>Claude Code、Cursor、Codex、Antigravity、Aider</strong> 还是
              RATM 自身引擎，只要它在操作这个文件夹，你就能以类 Computer Use
              聚光灯视口毫秒级追踪文件改动、精确行号 Diff、活跃 Agent 进程，并支持 DVR
              历史回放与一键安全回滚。
            </p>

            <div className="dropzone-actions">
              <button
                className="btn-primary btn-lg"
                disabled={startingFolder}
                onClick={() => void handlePickFolder()}
              >
                {startingFolder
                  ? "正在建立初始基线..."
                  : desktopMode
                    ? "📁 选择本地文件夹（或直接从 Finder 拖入）"
                    : "📁 选择要监视的文件夹"}
              </button>
            </div>

            {!desktopMode && (
              <form
                className="browser-folder-form"
                onSubmit={(e) => {
                  e.preventDefault();
                  void openFolderToWatch(manualFolderInput);
                }}
              >
                <input
                  value={manualFolderInput}
                  onChange={(e) => setManualFolderInput(e.target.value)}
                  placeholder={
                    serverConfig?.allowed_workspace_roots[0] ?? "/path/to/your/folder"
                  }
                />
                <button type="submit" disabled={startingFolder || !manualFolderInput.trim()}>
                  开始监视
                </button>
              </form>
            )}

            {serverConfig && serverConfig.allowed_workspace_roots.length > 0 && (
              <div className="quick-roots">
                <span>快速打开：</span>
                {serverConfig.allowed_workspace_roots.map((root) => (
                  <button
                    key={root}
                    className="quick-root-chip"
                    onClick={() => void openFolderToWatch(root)}
                  >
                    📁 {root}
                  </button>
                ))}
              </div>
            )}

            <div className="feature-trio">
              <div className="feature-item">
                <strong>Layer 1 · 零配置行级 Diff</strong>
                <span>macOS FSEvents 毫秒捕获创建/修改/原子替换/删除，精确聚焦改动行</span>
              </div>
              <div className="feature-item">
                <strong>Layer 2 · 活跃 Agent 雷达</strong>
                <span>自动识别在当前目录运行的外部 Agent 进程，标注是谁在操控</span>
              </div>
              <div className="feature-item">
                <strong>Layer 3 · Hook 与安全护栏</strong>
                <span>可选接入 Claude Code Hook 透视读取行；敏感改动告警 + 一键回滚</span>
              </div>
            </div>
          </div>
        </div>
      ) : (
        <>
          <MissionControlBar
            watchState={watchState}
            watchSseState={watchSseState}
            desktopMode={desktopMode}
            autoFollow={autoFollow}
            onToggleAutoFollow={() => {
              if (autoFollow) {
                setAutoFollow(false);
              } else {
                handleReturnToLive();
              }
            }}
            onPickFolder={() => void handlePickFolder()}
            onStopWatch={() => void handleStopWatch()}
            onRevealFolder={() => {
              if (watchState.root_path) {
                void revealInFinder(watchState.root_path);
              }
            }}
            onOpenHookModal={() => setShowHookModal(true)}
            onLaunchRatmResearch={onLaunchRatmResearch}
            onFocusAlerts={() => setTimelineFilter("alerts")}
          />

          <div className="watch-studio-grid">
            <FileTreeHeatmap
              files={watchState.files}
              activeFilePath={activeFilePath}
              livePulsePath={livePulsePath}
              truncatedIndex={watchState.stats.truncated_index}
              onSelectFile={(rel) => void handleSelectFile(rel)}
            />

            <SpotlightViewport
              activeEvent={activeEvent}
              pinnedFileView={pinnedFileView}
              isHistoricalDvr={isHistoricalDvr}
              autoFollow={autoFollow}
              viewMode={viewMode}
              desktopMode={desktopMode}
              rootPath={watchState.root_path ?? ""}
              onChangeViewMode={setViewMode}
              onReturnToLive={handleReturnToLive}
              onRequestRevert={handleRequestRevert}
              onRevealFile={(absPath) => void revealInFinder(absPath)}
              onOpenHookModal={() => setShowHookModal(true)}
            />

            <EventTimelineDvr
              events={watchState.recent_events}
              selectedEventId={pinnedFileView ? null : (activeEvent?.id ?? null)}
              filter={timelineFilter}
              onFilterChange={setTimelineFilter}
              onSelectEvent={(id) => void handleSelectEvent(id)}
            />
          </div>
        </>
      )}

      {showHookModal && watchState.root_path && (
        <HookSetupModal
          token={token}
          watchedRoot={watchState.root_path}
          sampleFilePath={
            watchState.files.find((f) => !f.is_binary && !f.deleted)?.rel_path ?? null
          }
          onSendTestEvent={handleSendTestHook}
          onClose={() => setShowHookModal(false)}
        />
      )}

      {pendingRevert && (
        <RevertConfirmModal
          relPath={pendingRevert.relPath}
          target={pendingRevert.target}
          eventId={pendingRevert.eventId}
          submitting={reverting}
          conflict={revertConflict}
          onCancel={() => {
            setPendingRevert(null);
            setRevertConflict(null);
          }}
          onConfirm={(force) => void handleConfirmRevert(force)}
        />
      )}
    </div>
  );
}
