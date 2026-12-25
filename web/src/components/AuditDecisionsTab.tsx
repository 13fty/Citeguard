import React from "react";
import type { CitationAnchor, TraceableReportBundle } from "../types";
import { criticBadgeClass } from "./badges";

interface AuditDecisionsTabProps {
  bundle: TraceableReportBundle;
  auditing: boolean;
  onRunAudit: (deterministicOnly: boolean) => void;
  onInspectIssueSpan: (cit: CitationAnchor) => void;
}

export function AuditDecisionsTab({
  bundle,
  auditing,
  onRunAudit,
  onInspectIssueSpan,
}: AuditDecisionsTabProps): React.JSX.Element {
  return (
    <div>
      {bundle.attention_items.length > 0 && (
        <div className="attention-box">
          <strong>Attention — 晨间轨迹与风险警示 ({bundle.attention_items.length})</strong>
          <ul style={{ margin: "6px 0 0", paddingLeft: 18 }}>
            {bundle.attention_items.map((item, idx) => (
              <li key={idx}>{item}</li>
            ))}
          </ul>
        </div>
      )}

      <div className="plan-card">
        <div
          style={{
            display: "flex",
            flexWrap: "wrap",
            justifyContent: "space-between",
            alignItems: "center",
            gap: 8,
          }}
        >
          <strong>Layer-4 跨模型写审分离审计 (Adversarial Critic)</strong>
          <div style={{ display: "flex", gap: 8 }}>
            <button
              disabled={!bundle.report || auditing}
              onClick={() => onRunAudit(true)}
            >
              零 Token 确定性轨迹审计
            </button>
            <button
              className="btn-primary"
              disabled={!bundle.report || auditing}
              onClick={() => onRunAudit(false)}
            >
              {auditing ? "正在审讯..." : "运行跨模型实证审计"}
            </button>
          </div>
        </div>

        {!bundle.critic_verdict ? (
          <p style={{ fontSize: "0.84rem", color: "#64748b", marginBottom: 0 }}>
            尚未对本任务运行 Layer-4 跨模型审计。点击右上角按钮即可按 `/interrogate`
            实证规则复核结论与 `decisions.tsv`。
          </p>
        ) : (
          <div style={{ marginTop: 10 }}>
            <div style={{ display: "flex", flexWrap: "wrap", gap: 8, alignItems: "center" }}>
              <span className={criticBadgeClass(bundle.critic_verdict.verdict)}>
                {bundle.critic_verdict.verdict}
              </span>
              <span style={{ fontSize: "0.82rem", color: "#334155" }}>
                Author: <code>{bundle.critic_verdict.author_model}</code> → Judge:{" "}
                <code>{bundle.critic_verdict.critic_model}</code>
              </span>
              {(bundle.critic_verdict.steps_used ?? 0) > 0 && (
                <span className="badge badge-blue">
                  {bundle.critic_verdict.steps_used} steps ·{" "}
                  {(bundle.critic_verdict.prompt_tokens ?? 0) +
                    (bundle.critic_verdict.completion_tokens ?? 0)}{" "}
                  tokens
                </span>
              )}
              {bundle.critic_verdict.discarded_unverified_issues > 0 && (
                <span className="badge badge-amber">
                  已过滤 {bundle.critic_verdict.discarded_unverified_issues} 条无实证挑刺
                </span>
              )}
              {bundle.critic_verdict.same_model_warning && (
                <span className="badge badge-red">同模型警告</span>
              )}
            </div>
            <p style={{ fontSize: "0.86rem", margin: "8px 0" }}>{bundle.critic_verdict.summary}</p>
            {bundle.critic_verdict.issues.length > 0 && (
              <div>
                {bundle.critic_verdict.issues.map((issue, idx) => (
                  <div
                    key={idx}
                    className="citation-box"
                    onClick={() =>
                      onInspectIssueSpan({
                        source_path: issue.source_path,
                        page: issue.page,
                        start_line: issue.start_line,
                        end_line: issue.end_line,
                        quote_excerpt: issue.counter_evidence_quote,
                      })
                    }
                  >
                    <div style={{ display: "flex", justifyContent: "space-between", fontSize: "0.8rem" }}>
                      <strong>
                        [{issue.severity.toUpperCase()}::{issue.category}] {issue.source_path}
                        {issue.page ? ` (Page ${issue.page})` : ""} L{issue.start_line}–L
                        {issue.end_line}
                      </strong>
                      <span style={{ color: "#2563eb" }}>查看反证源文件 →</span>
                    </div>
                    <p style={{ margin: "4px 0", fontSize: "0.82rem" }}>{issue.explanation}</p>
                    <pre>{issue.counter_evidence_quote}</pre>
                  </div>
                ))}
              </div>
            )}
          </div>
        )}
      </div>

      <h4>只追加决策因果台账 (`decisions.tsv` · {bundle.decisions.length} 条)</h4>
      {bundle.decisions.length === 0 ? (
        <p style={{ fontSize: "0.84rem", color: "#64748b" }}>暂无决策条目。</p>
      ) : (
        <table className="data-table">
          <thead>
            <tr>
              <th>Step</th>
              <th>Epoch</th>
              <th>Phase</th>
              <th>Decision</th>
              <th>Evidence</th>
              <th>Outcome</th>
            </tr>
          </thead>
          <tbody>
            {bundle.decisions.map((d, idx) => (
              <tr key={`${d.id}-${idx}`}>
                <td>{d.step_seq}</td>
                <td>{d.lease_epoch}</td>
                <td>
                  <code>{d.phase}</code>
                </td>
                <td>
                  <div>{d.decision}</div>
                  {d.rationale && (
                    <small style={{ color: "#64748b" }}>{d.rationale}</small>
                  )}
                </td>
                <td>
                  <code>{d.evidence_pointer || "-"}</code>
                </td>
                <td>
                  <span className="badge badge-blue">{d.outcome}</span>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}

      <h4 style={{ marginTop: 18 }}>SHA-256 读取证据台账 ({bundle.evidence_ledger.length})</h4>
      <table className="data-table">
        <thead>
          <tr>
            <th>文件</th>
            <th>页码</th>
            <th>合并已读行区间</th>
            <th>读取次数</th>
            <th>SHA-256</th>
          </tr>
        </thead>
        <tbody>
          {bundle.evidence_ledger.map((item, idx) => (
            <tr key={idx}>
              <td>
                <code>{item.source_path}</code>
              </td>
              <td>{item.page ?? "-"}</td>
              <td>
                <code>
                  {item.coalesced_spans
                    .map((sp) => `L${sp.start_line}-L${sp.end_line}`)
                    .join(", ")}
                </code>
              </td>
              <td>{item.read_count}</td>
              <td>
                <code>{item.file_sha256.slice(0, 20)}…</code>
              </td>
            </tr>
          ))}
        </tbody>
      </table>

      <h4 style={{ marginTop: 18 }}>持久化 SSE 生命周期审计流 ({bundle.audit_events.length})</h4>
      <table className="data-table">
        <thead>
          <tr>
            <th>#</th>
            <th>时间 (UTC)</th>
            <th>Epoch</th>
            <th>事件类型</th>
            <th>Actor</th>
            <th>Payload</th>
          </tr>
        </thead>
        <tbody>
          {bundle.audit_events.map((ev) => (
            <tr key={ev.id}>
              <td>#{ev.id}</td>
              <td>
                <small>{ev.created_at}</small>
              </td>
              <td>{ev.lease_epoch}</td>
              <td>
                <code>{ev.event_type}</code>
              </td>
              <td>
                <code>{ev.actor}</code>
              </td>
              <td>
                <code style={{ fontSize: "0.75rem", wordBreak: "break-all" }}>
                  {JSON.stringify(ev.payload)}
                </code>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
