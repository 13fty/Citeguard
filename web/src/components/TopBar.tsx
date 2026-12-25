import React from "react";
import type { ServerConfigResponse, SseConnectionState } from "../types";

export type AppMode = "monitor" | "console";

interface TopBarProps {
  appMode: AppMode;
  desktopMode: boolean;
  serverConfig: ServerConfigResponse | null;
  token: string;
  sseState: SseConnectionState;
  showSubmitForm: boolean;
  onModeChange: (mode: AppMode) => void;
  onTokenChange: (value: string) => void;
  onRefresh: () => void;
  onToggleSubmitForm: () => void;
}

function sseLabel(state: SseConnectionState): { text: string; cls: string } {
  switch (state) {
    case "live":
      return { text: "SSE LIVE", cls: "badge badge-green" };
    case "connecting":
    case "reconnecting":
      return { text: `SSE ${state.toUpperCase()}`, cls: "badge badge-amber" };
    case "closed":
      return { text: "SSE SETTLED", cls: "badge badge-gray" };
    default:
      return { text: "SSE IDLE", cls: "badge badge-gray" };
  }
}

export function TopBar({
  appMode,
  desktopMode,
  serverConfig,
  token,
  sseState,
  showSubmitForm,
  onModeChange,
  onTokenChange,
  onRefresh,
  onToggleSubmitForm,
}: TopBarProps): React.JSX.Element {
  const sseBadge = sseLabel(sseState);
  return (
    <header className="topbar">
      <div className="topbar-title">
        <div style={{ display: "flex", alignItems: "center", gap: 10, flexWrap: "wrap" }}>
          <h1>RATM {desktopMode ? "Desktop" : "— 可验证长任务与实时监视台"}</h1>
          <div className="mode-switch" role="tablist" aria-label="工作模式">
            <button
              role="tab"
              aria-selected={appMode === "monitor"}
              className={`mode-btn ${appMode === "monitor" ? "active" : ""}`}
              onClick={() => onModeChange("monitor")}
            >
              🛰️ 实时监视
            </button>
            <button
              role="tab"
              aria-selected={appMode === "console"}
              className={`mode-btn ${appMode === "console" ? "active" : ""}`}
              onClick={() => onModeChange("console")}
            >
              📋 RATM 研究控制台
            </button>
          </div>
          {appMode === "console" && <span className={sseBadge.cls}>{sseBadge.text}</span>}
        </div>
        <div className="topbar-meta">
          {serverConfig && (
            <>
              <span>v{serverConfig.version}</span>
              <span>· Author: {serverConfig.llm_provider}</span>
              <span>
                · Critic L4:{" "}
                <strong>
                  {serverConfig.critic_provider === "none"
                    ? "OFF (deterministic audit ready)"
                    : `${serverConfig.critic_provider}${serverConfig.critic_model ? `/${serverConfig.critic_model}` : ""}`}
                </strong>
              </span>
              <span>
                · Worker:{" "}
                <strong>{serverConfig.embedded_worker_enabled ? "ON" : "OFF"}</strong>
              </span>
            </>
          )}
        </div>
      </div>

      <div className="topbar-controls">
        {desktopMode ? (
          <span className="badge badge-green" title="内嵌本机回环服务已自动通过会话随机 Bearer 鉴权">
            🔒 本地安全直连
          </span>
        ) : (
          <input
            type="password"
            value={token}
            onChange={(e) => onTokenChange(e.target.value)}
            placeholder="Bearer API Token"
            style={{ width: 185 }}
          />
        )}
        {appMode === "console" && (
          <>
            <button onClick={onRefresh}>刷新队列</button>
            <button className="btn-primary" onClick={onToggleSubmitForm}>
              {showSubmitForm ? "收起新建面板" : "+ 新建研究任务"}
            </button>
          </>
        )}
      </div>
    </header>
  );
}
