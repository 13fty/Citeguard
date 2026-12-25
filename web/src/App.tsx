import React, { useCallback, useEffect, useState } from "react";
import { setApiBaseUrl } from "./api/base";
import {
  cancelTask,
  downloadTaskExport,
  fetchServerConfig,
  fetchSourceSnippet,
  fetchStatechart,
  fetchTasks,
  fetchTaskTrace,
  submitTask,
  triggerTaskAudit,
  type SubmitTaskInput,
} from "./api/client";
import { getDesktopBootstrap, isTauriRuntime } from "./api/desktop";
import { subscribeTaskEvents } from "./api/sse";
import { AuditDecisionsTab } from "./components/AuditDecisionsTab";
import { ReportInspector } from "./components/ReportInspector";
import { StatechartPanel } from "./components/StatechartPanel";
import { SubmitDrawer } from "./components/SubmitDrawer";
import { TaskSidebar } from "./components/TaskSidebar";
import { TelemetryBanner } from "./components/TelemetryBanner";
import { TopBar, type AppMode } from "./components/TopBar";
import { TraceTimeline } from "./components/TraceTimeline";
import { LiveMonitorView } from "./components/watch/LiveMonitorView";
import type {
  CitationAnchor,
  ServerConfigResponse,
  SourceSnippetResponse,
  SseConnectionState,
  StatechartResponse,
  TaskSummary,
  TraceableReportBundle,
} from "./types";

type ActiveTab = "report" | "trace" | "audit" | "statechart";

export function App(): React.JSX.Element {
  const [bootstrapped, setBootstrapped] = useState<boolean>(false);
  const [desktopMode, setDesktopMode] = useState<boolean>(isTauriRuntime());
  const [initialFolder, setInitialFolder] = useState<string | null>(null);
  const [appMode, setAppMode] = useState<AppMode>("monitor");
  const [token, setToken] = useState<string>("change-me-local-dev-token");
  const [serverConfig, setServerConfig] = useState<ServerConfigResponse | null>(null);
  const [statechart, setStatechart] = useState<StatechartResponse | null>(null);
  const [tasks, setTasks] = useState<TaskSummary[]>([]);
  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(null);
  const [bundle, setBundle] = useState<TraceableReportBundle | null>(null);
  const [sourceSnippet, setSourceSnippet] = useState<SourceSnippetResponse | null>(null);
  const [activeTab, setActiveTab] = useState<ActiveTab>("report");
  const [showSubmitForm, setShowSubmitForm] = useState<boolean>(false);
  const [preferredWorkspace, setPreferredWorkspace] = useState<string>("");
  const [submitting, setSubmitting] = useState<boolean>(false);
  const [auditing, setAuditing] = useState<boolean>(false);
  const [sseState, setSseState] = useState<SseConnectionState>("idle");
  const [error, setError] = useState<string | null>(null);

  // Bootstrap Tauri desktop embedded server credentials (or run directly in browser mode)
  useEffect(() => {
    let active = true;
    void (async () => {
      try {
        const boot = await getDesktopBootstrap();
        if (!active) return;
        if (boot.api_base_url) {
          setApiBaseUrl(boot.api_base_url);
        }
        if (boot.api_token) {
          setToken(boot.api_token);
        }
        setDesktopMode(boot.desktop_mode);
        setInitialFolder(boot.initial_folder);
      } catch (err) {
        if (active) setError(`桌面端初始化失败: ${String(err)}`);
      } finally {
        if (active) setBootstrapped(true);
      }
    })();
    return () => {
      active = false;
    };
  }, []);

  const inspectCitation = useCallback(
    async (taskId: string, cit: CitationAnchor): Promise<void> => {
      try {
        const snippet = await fetchSourceSnippet(token, taskId, cit);
        setSourceSnippet(snippet);
      } catch (err) {
        setError(String(err));
      }
    },
    [token],
  );

  const loadTaskTrace = useCallback(
    async (taskId: string, clearSource = true): Promise<void> => {
      setSelectedTaskId(taskId);
      if (clearSource) {
        setSourceSnippet(null);
      }
      try {
        const loaded = await fetchTaskTrace(token, taskId);
        setBundle(loaded);
        if (
          clearSource &&
          loaded.report &&
          loaded.report.findings.length > 0 &&
          loaded.report.findings[0].citations.length > 0
        ) {
          await inspectCitation(taskId, loaded.report.findings[0].citations[0]);
        }
        setError(null);
      } catch (err) {
        setError(String(err));
      }
    },
    [inspectCitation, token],
  );

  const loadWorkspaceData = useCallback(async (): Promise<void> => {
    if (!bootstrapped) return;
    try {
      const [cfg, list, sc] = await Promise.all([
        fetchServerConfig(token),
        fetchTasks(token),
        fetchStatechart(token),
      ]);
      setServerConfig(cfg);
      setTasks(list);
      setStatechart(sc);
      if (!selectedTaskId && list.length > 0) {
        await loadTaskTrace(list[0].id);
      }
      setError(null);
    } catch (err) {
      setError(String(err));
    }
  }, [bootstrapped, loadTaskTrace, selectedTaskId, token]);

  useEffect(() => {
    void loadWorkspaceData();
  }, [loadWorkspaceData]);

  // Real Bearer-authenticated SSE subscription replacing legacy 1.5s setInterval polling
  const liveTaskId =
    bundle && (bundle.task.status === "PENDING" || bundle.task.status === "RUNNING")
      ? bundle.task.id
      : null;
  const latestEventCursor =
    bundle && bundle.audit_events.length > 0
      ? bundle.audit_events[bundle.audit_events.length - 1].id
      : 0;

  useEffect(() => {
    if (!bootstrapped || !liveTaskId) {
      setSseState(bundle ? "closed" : "idle");
      return;
    }
    return subscribeTaskEvents({
      taskId: liveTaskId,
      token,
      initialCursor: latestEventCursor,
      onStatusChange: setSseState,
      onError: setError,
      onEvent: () => {
        void loadWorkspaceData();
        void loadTaskTrace(liveTaskId, false);
      },
    });
  }, [bootstrapped, liveTaskId, token]);

  async function handleSubmit(input: SubmitTaskInput): Promise<void> {
    if (input.goalPrompt.trim().length < 10) {
      setError("研究问题描述至少需要 10 个字符。");
      return;
    }
    setSubmitting(true);
    try {
      const created = await submitTask(token, input);
      setShowSubmitForm(false);
      await loadWorkspaceData();
      setActiveTab("trace");
      await loadTaskTrace(created.id);
    } catch (err) {
      setError(String(err));
    } finally {
      setSubmitting(false);
    }
  }

  async function handleCancel(): Promise<void> {
    if (!bundle) return;
    try {
      await cancelTask(token, bundle.task.id);
      await loadWorkspaceData();
      await loadTaskTrace(bundle.task.id, false);
    } catch (err) {
      setError(String(err));
    }
  }

  async function handleAudit(deterministicOnly: boolean): Promise<void> {
    if (!bundle) return;
    setAuditing(true);
    try {
      await triggerTaskAudit(token, bundle.task.id, deterministicOnly);
      await loadWorkspaceData();
      await loadTaskTrace(bundle.task.id, false);
      setActiveTab("audit");
    } catch (err) {
      setError(String(err));
    } finally {
      setAuditing(false);
    }
  }

  async function handleExport(format: "markdown" | "json" | "decisions_tsv"): Promise<void> {
    if (!bundle) return;
    try {
      await downloadTaskExport(token, bundle.task.id, format);
    } catch (err) {
      setError(String(err));
    }
  }

  function handleLaunchRatmFromMonitor(rootPath: string): void {
    setPreferredWorkspace(rootPath);
    setAppMode("console");
    setShowSubmitForm(true);
  }

  if (!bootstrapped) {
    return (
      <div className="app-shell">
        <div className="boot-loading">正在启动 RATM 本地安全服务与实时监视引擎...</div>
      </div>
    );
  }

  return (
    <div className={`app-shell ${appMode === "monitor" ? "app-shell-wide" : ""}`}>
      <TopBar
        appMode={appMode}
        desktopMode={desktopMode}
        serverConfig={serverConfig}
        token={token}
        sseState={sseState}
        showSubmitForm={showSubmitForm}
        onModeChange={setAppMode}
        onTokenChange={setToken}
        onRefresh={() => void loadWorkspaceData()}
        onToggleSubmitForm={() => setShowSubmitForm((prev) => !prev)}
      />

      {error && (
        <div className="error-banner">
          <span>{error}</span>
          <button className="btn-micro" onClick={() => setError(null)}>
            关闭
          </button>
        </div>
      )}

      {appMode === "monitor" ? (
        <LiveMonitorView
          token={token}
          desktopMode={desktopMode}
          serverConfig={serverConfig}
          initialFolder={initialFolder}
          onLaunchRatmResearch={handleLaunchRatmFromMonitor}
          onError={setError}
        />
      ) : (
        <>
          {showSubmitForm && (
            <SubmitDrawer
              serverConfig={serverConfig}
              defaultWorkspace={
                preferredWorkspace || serverConfig?.allowed_workspace_roots[0] || ""
              }
              defaultModel={serverConfig?.default_model ?? "gpt-4o-mini"}
              submitting={submitting}
              onCancel={() => setShowSubmitForm(false)}
              onSubmit={handleSubmit}
            />
          )}

          <div className="workspace-grid">
            <TaskSidebar
              tasks={tasks}
              selectedTaskId={selectedTaskId}
              onSelectTask={(taskId) => void loadTaskTrace(taskId)}
            />

            <main className="main-card">
              {!bundle ? (
                <p style={{ color: "#64748b" }}>
                  请从左侧选择一个任务，查看其可验证研究报告、源文件逐行证据、决策台账与状态机轨迹。
                </p>
              ) : (
                <>
                  <TelemetryBanner
                    bundle={bundle}
                    auditing={auditing}
                    onCancel={() => void handleCancel()}
                    onRunAudit={() => void handleAudit(false)}
                    onExport={(fmt) => void handleExport(fmt)}
                  />

                  <div className="tabs-bar">
                    <button
                      className={`tab-btn ${activeTab === "report" ? "active" : ""}`}
                      onClick={() => setActiveTab("report")}
                    >
                      1. 研究报告与源码对照 ({bundle.report?.findings.length ?? 0})
                    </button>
                    <button
                      className={`tab-btn ${activeTab === "trace" ? "active" : ""}`}
                      onClick={() => setActiveTab("trace")}
                    >
                      2. 自主规划与执行轨迹 ({bundle.steps.length} 步)
                    </button>
                    <button
                      className={`tab-btn ${activeTab === "audit" ? "active" : ""}`}
                      onClick={() => setActiveTab("audit")}
                    >
                      3. 决策台账与跨厂审计 ({bundle.decisions.length} /{" "}
                      {bundle.attention_items.length} 警示)
                    </button>
                    <button
                      className={`tab-btn ${activeTab === "statechart" ? "active" : ""}`}
                      onClick={() => setActiveTab("statechart")}
                    >
                      4. 实时状态机视图
                    </button>
                  </div>

                  {activeTab === "report" && (
                    <ReportInspector
                      bundle={bundle}
                      sourceSnippet={sourceSnippet}
                      onInspectCitation={(cit) => void inspectCitation(bundle.task.id, cit)}
                    />
                  )}

                  {activeTab === "trace" && <TraceTimeline bundle={bundle} />}

                  {activeTab === "audit" && (
                    <AuditDecisionsTab
                      bundle={bundle}
                      auditing={auditing}
                      onRunAudit={(det) => void handleAudit(det)}
                      onInspectIssueSpan={(cit) => {
                        setActiveTab("report");
                        void inspectCitation(bundle.task.id, cit);
                      }}
                    />
                  )}

                  {activeTab === "statechart" && (
                    <StatechartPanel
                      statechart={statechart}
                      currentStatus={bundle.task.status}
                      leaseEpoch={bundle.task.lease_epoch}
                      leaseOwner={bundle.task.lease_owner}
                    />
                  )}
                </>
              )}
            </main>
          </div>
        </>
      )}
    </div>
  );
}
