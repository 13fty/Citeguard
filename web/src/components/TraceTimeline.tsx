import React from "react";
import type { TraceableReportBundle } from "../types";

interface TraceTimelineProps {
  bundle: TraceableReportBundle;
}

export function TraceTimeline({ bundle }: TraceTimelineProps): React.JSX.Element {
  return (
    <div>
      {bundle.research_plan && (
        <div className="plan-card">
          <div
            style={{
              display: "flex",
              justifyContent: "space-between",
              alignItems: "center",
            }}
          >
            <strong>
              持久化自主研究计划 (最新更新于 Step {bundle.research_plan.updated_at_step})
            </strong>
            <span className="badge badge-blue">
              已验证{" "}
              {bundle.research_plan.sub_questions.filter((q) => q.status === "verified").length} /{" "}
              {bundle.research_plan.sub_questions.length}
            </span>
          </div>
          <p style={{ fontSize: "0.88rem", margin: "8px 0" }}>
            <strong>总目标:</strong> {bundle.research_plan.objective}
          </p>
          <table className="data-table">
            <thead>
              <tr>
                <th>ID</th>
                <th>子问题</th>
                <th>状态</th>
                <th>假设与已确认文件证据锚点</th>
              </tr>
            </thead>
            <tbody>
              {bundle.research_plan.sub_questions.map((sq) => (
                <tr key={sq.id}>
                  <td>
                    <code>{sq.id}</code>
                  </td>
                  <td>{sq.question}</td>
                  <td>
                    <span
                      className={
                        sq.status === "verified"
                          ? "badge badge-green"
                          : sq.status === "investigating"
                            ? "badge badge-blue"
                            : "badge badge-gray"
                      }
                    >
                      {sq.status}
                    </span>
                  </td>
                  <td>{[sq.hypothesis, sq.evidence_notes].filter(Boolean).join(" — ") || "-"}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}

      <h4>逐步推理、工具检索与故障恢复轨迹</h4>
      {bundle.steps.map((st) => (
        <div key={st.id} className="step-card">
          <div
            style={{
              display: "flex",
              justifyContent: "space-between",
              alignItems: "center",
            }}
          >
            <strong>
              Step #{st.step_seq} · <code>{st.phase}</code>
            </strong>
            <small style={{ color: "#64748b" }}>
              {st.model_name || "-"} · tokens {st.prompt_tokens}/{st.completion_tokens}
              {st.latency_ms !== null ? ` · ${st.latency_ms}ms` : ""}
            </small>
          </div>
          {st.assistant_thought && (
            <p style={{ fontSize: "0.84rem", color: "#334155", margin: "6px 0 8px" }}>
              {st.assistant_thought}
            </p>
          )}
          {st.tools.map((tr) => (
            <div
              key={tr.id}
              style={{
                marginTop: 8,
                padding: "8px 10px",
                background: "#f8fafc",
                border: "1px solid #e2e8f0",
                borderRadius: 6,
                fontSize: "0.81rem",
              }}
            >
              <div
                style={{
                  display: "flex",
                  justifyContent: "space-between",
                  alignItems: "center",
                }}
              >
                <span>
                  <code>{tr.tool_name}</code>{" "}
                  <span
                    className={
                      tr.status === "SUCCEEDED"
                        ? "badge badge-green"
                        : tr.status === "FAILED"
                          ? "badge badge-red"
                          : "badge badge-amber"
                    }
                  >
                    {tr.status}
                  </span>
                  {tr.attempt_count > 1 && (
                    <span style={{ marginLeft: 6, color: "#b45309" }}>
                      (attempt #{tr.attempt_count})
                    </span>
                  )}
                </span>
                <small style={{ color: "#64748b" }}>
                  {tr.duration_ms !== null ? `${tr.duration_ms}ms` : ""}
                </small>
              </div>
              <div style={{ marginTop: 4, color: "#475569", fontFamily: "monospace" }}>
                {tr.result_preview}
              </div>
              {tr.error_message && (
                <div style={{ marginTop: 4, color: "#b91c1c", whiteSpace: "pre-wrap" }}>
                  {tr.error_message}
                </div>
              )}
            </div>
          ))}
        </div>
      ))}

      {bundle.validations.length > 0 && (
        <>
          <h4>三层引用完整性校验历史 ({bundle.validations.length})</h4>
          {bundle.validations.map((val, idx) => {
            const ok =
              val.schema_passed &&
              val.provenance_passed &&
              val.anchor_passed &&
              val.violations.length === 0;
            return (
              <div key={val.id} className="step-card">
                <div style={{ display: "flex", justifyContent: "space-between" }}>
                  <strong>
                    Validation #{idx + 1} (retry_seq={val.retry_seq})
                  </strong>
                  <span className={ok ? "badge badge-green" : "badge badge-red"}>
                    {ok ? "PASSED" : "REJECTED -> SELF-REPAIR"}
                  </span>
                </div>
                <div style={{ marginTop: 4, fontSize: "0.8rem", color: "#475569" }}>
                  Schema: {String(val.schema_passed)} · Provenance: {String(val.provenance_passed)}{" "}
                  · Anchor: {String(val.anchor_passed)}
                </div>
                {val.violations.length > 0 && (
                  <ul style={{ margin: "6px 0 0", fontSize: "0.8rem", color: "#b91c1c" }}>
                    {val.violations.map((v, vIdx) => (
                      <li key={vIdx}>
                        <code>
                          [{v.layer.toUpperCase()}::{v.code}]
                        </code>{" "}
                        {v.message}
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            );
          })}
        </>
      )}
    </div>
  );
}
