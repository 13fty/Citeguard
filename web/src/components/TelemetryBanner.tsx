import React from "react";
import type { TraceableReportBundle } from "../types";
import { criticBadgeClass, statusBadgeClass } from "./badges";

interface TelemetryBannerProps {
  bundle: TraceableReportBundle;
  auditing: boolean;
  onCancel: () => void;
  onRunAudit: () => void;
  onExport: (format: "markdown" | "json" | "decisions_tsv") => void;
}

export function TelemetryBanner({
  bundle,
  auditing,
  onCancel,
  onRunAudit,
  onExport,
}: TelemetryBannerProps): React.JSX.Element {
  const verdictPassed =
    bundle.verification !== null &&
    bundle.verification.schema_passed &&
    bundle.verification.provenance_passed &&
    bundle.verification.anchor_passed &&
    bundle.verification.violations.length === 0;

  return (
    <div className="telemetry-banner">
      <div>
        <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
          <span className={statusBadgeClass(bundle.task.status)}>{bundle.task.status}</span>
          <code style={{ fontSize: "0.9rem", fontWeight: 600 }}>{bundle.task.id}</code>
          {bundle.verification && (
            <span className={verdictPassed ? "badge badge-green" : "badge badge-red"}>
              {verdictPassed
                ? "3-Layer Citation Integrity: PASSED"
                : "3-Layer Citation Integrity: FAILED"}
            </span>
          )}
          {bundle.critic_verdict && (
            <span className={criticBadgeClass(bundle.critic_verdict.verdict)}>
              Layer-4 Audit: {bundle.critic_verdict.verdict}
            </span>
          )}
        </div>
        <div style={{ marginTop: 6, fontSize: "0.88rem", fontWeight: 500 }}>
          {bundle.task.goal_prompt}
        </div>
        <div style={{ marginTop: 4, fontSize: "0.78rem", color: "#64748b" }}>
          目录: <code>{bundle.task.workspace_root}</code> · 作者模型:{" "}
          <code>{bundle.task.model_name}</code>
          {bundle.task.critic_model_name && (
            <>
              {" "}
              · 裁判模型: <code>{bundle.task.critic_model_name}</code>
            </>
          )}
        </div>
        {bundle.task.last_error_code && (
          <div style={{ marginTop: 6, fontSize: "0.8rem", color: "#b91c1c" }}>
            错误 [{bundle.task.last_error_code}]: {bundle.task.last_error_message}
          </div>
        )}
        <div className="kpi-row">
          <div className="kpi-pill">
            步骤数: <strong>{bundle.steps.length}</strong> / {bundle.budget.max_steps}
          </div>
          <div className="kpi-pill">
            租约代数: <strong>epoch {bundle.task.lease_epoch}</strong>
          </div>
          <div className="kpi-pill">
            崩溃恢复: <strong>{bundle.task.resume_count}</strong> 次
          </div>
          <div className="kpi-pill">
            验证自愈: <strong>{bundle.task.validation_retry_count}</strong> 次
          </div>
          <div className="kpi-pill">
            决策条数: <strong>{bundle.decisions.length}</strong>
          </div>
          <div className="kpi-pill">
            已核验文件/页: <strong>{bundle.evidence_ledger.length}</strong>
          </div>
          <div className="kpi-pill">
            总 Token: <strong>{bundle.task.prompt_tokens + bundle.task.completion_tokens}</strong>
          </div>
        </div>
      </div>

      <div style={{ display: "flex", flexWrap: "wrap", gap: 8 }}>
        {(bundle.task.status === "PENDING" || bundle.task.status === "RUNNING") && (
          <button className="btn-danger" onClick={onCancel}>
            取消任务
          </button>
        )}
        {bundle.report && (
          <button className="btn-primary" disabled={auditing} onClick={onRunAudit}>
            {auditing ? "审计中..." : "执行跨厂/轨迹审计"}
          </button>
        )}
        <button onClick={() => onExport("markdown")}>下载 report.md</button>
        <button onClick={() => onExport("json")}>下载 trace_bundle.json</button>
        <button onClick={() => onExport("decisions_tsv")}>下载 decisions.tsv</button>
      </div>
    </div>
  );
}
