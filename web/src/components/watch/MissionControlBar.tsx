import React from "react";
import type { DetectedAgent, SseConnectionState, WatchStateResponse } from "../../types";

interface MissionControlBarProps {
  watchState: WatchStateResponse;
  watchSseState: SseConnectionState;
  desktopMode: boolean;
  autoFollow: boolean;
  onToggleAutoFollow: () => void;
  onPickFolder: () => void;
  onStopWatch: () => void;
  onRevealFolder: () => void;
  onOpenHookModal: () => void;
  onLaunchRatmResearch: (rootPath: string) => void;
  onFocusAlerts: () => void;
}

function agentBadgeLabel(agent: DetectedAgent): string {
  return `${agent.name} · PID ${agent.pid}`;
}

export function MissionControlBar({
  watchState,
  watchSseState,
  desktopMode,
  autoFollow,
  onToggleAutoFollow,
  onPickFolder,
  onStopWatch,
  onRevealFolder,
  onOpenHookModal,
  onLaunchRatmResearch,
  onFocusAlerts,
}: MissionControlBarProps): React.JSX.Element {
  const rootPath = watchState.root_path ?? "";
  const rootName = watchState.root_name ?? "未选择文件夹";
  const agents = watchState.detected_agents;
  const alerts = watchState.stats.alert_count;

  return (
    <div className="mission-bar">
      <div className="mission-left">
        <div className="folder-pill" title={rootPath}>
          <span className="folder-icon" aria-hidden="true">
            📁
          </span>
          <div className="folder-pill-text">
            <strong>{rootName}</strong>
            <span className="folder-pill-path">{rootPath}</span>
          </div>
        </div>
        <button className="btn-compact" onClick={onPickFolder}>
          切换文件夹
        </button>
        {desktopMode && (
          <button className="btn-compact" onClick={onRevealFolder} title="在 Finder 中打开">
            Finder
          </button>
        )}
        {rootPath && (
          <button
            className="btn-compact btn-accent"
            onClick={() => onLaunchRatmResearch(rootPath)}
            title="使用 RATM 研究引擎分析此文件夹，其读取轨迹将实时投屏到此视口"
          >
            🔬 用 RATM 研究此文件夹
          </button>
        )}
      </div>

      <div className="mission-center">
        <div className="agent-radar">
          <span className="radar-label">活跃 Agent 雷达</span>
          {agents.length > 0 ? (
            <div className="radar-pills">
              {agents.slice(0, 3).map((agent) => (
                <span
                  key={`${agent.kind}-${agent.pid}`}
                  className={`agent-pill ${agent.confidence === "high" ? "high" : "medium"}`}
                  title={agent.cwd ? `cwd: ${agent.cwd}\n${agent.args_preview}` : agent.args_preview}
                >
                  <span className="pulse-dot green" />
                  {agentBadgeLabel(agent)}
                </span>
              ))}
            </div>
          ) : (
            <span className="agent-pill idle">
              <span
                className={`pulse-dot ${watchSseState === "live" ? "blue" : "amber"}`}
              />
              {watchSseState === "live" ? "实时监听中 · 等待外部 Agent 操作" : "正在连接监视流..."}
            </span>
          )}
        </div>
      </div>

      <div className="mission-right">
        {alerts > 0 && (
          <button className="btn-compact btn-alert-pill" onClick={onFocusAlerts}>
            ⚠️ {alerts} 敏感告警
          </button>
        )}
        <button
          className={`btn-compact ${autoFollow ? "btn-live-on" : "btn-live-paused"}`}
          onClick={onToggleAutoFollow}
          title={
            autoFollow
              ? "聚光灯摄像机正在自动跟随 Agent 的每次文件/行变动，点击暂停锁定当前视图"
              : "视口已锁定，点击恢复实时自动跟随"
          }
        >
          <span className={`pulse-dot ${autoFollow ? "green" : "amber"}`} />
          {autoFollow ? "自动跟随 LIVE" : "视口已暂停"}
        </button>
        <button
          className="btn-compact"
          onClick={onOpenHookModal}
          title="接入 Claude Code 或通用外部 Agent Hook，透视实时读取与搜索动作"
        >
          🔌 接入 Hook
        </button>
        <button className="btn-compact btn-ghost" onClick={onStopWatch} title="关闭当前监视会话">
          退出监视
        </button>
      </div>
    </div>
  );
}
