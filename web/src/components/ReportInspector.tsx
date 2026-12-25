import React from "react";
import type { CitationAnchor, SourceSnippetResponse, TraceableReportBundle } from "../types";

interface ReportInspectorProps {
  bundle: TraceableReportBundle;
  sourceSnippet: SourceSnippetResponse | null;
  onInspectCitation: (cit: CitationAnchor) => void;
}

export function ReportInspector({
  bundle,
  sourceSnippet,
  onInspectCitation,
}: ReportInspectorProps): React.JSX.Element {
  if (!bundle.report) {
    return (
      <p style={{ color: "#64748b" }}>
        {bundle.task.status === "RUNNING" || bundle.task.status === "PENDING"
          ? "任务正在执行中，SSE 实时流已接入，可切换至“自主规划与逐步执行轨迹”观察进展..."
          : "该任务未产出最终通过校验的研究报告。"}
      </p>
    );
  }

  return (
    <div className="report-split">
      <div>
        <h3 style={{ marginTop: 0 }}>核心结论摘要</h3>
        <p style={{ fontSize: "0.92rem" }}>{bundle.report.summary}</p>

        {bundle.report.detailed_analysis && (
          <>
            <h4>深度研究分析</h4>
            <div className="analysis-block">{bundle.report.detailed_analysis}</div>
          </>
        )}

        <h4>结构化发现与逐字文件证据 (点击任一证据核对真实源文件)</h4>
        {bundle.report.findings.map((f, fIdx) => (
          <div key={fIdx} className="finding-card">
            <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
              <span
                className={
                  f.severity === "high"
                    ? "badge badge-red"
                    : f.severity === "medium"
                      ? "badge badge-amber"
                      : "badge badge-blue"
                }
              >
                {f.severity.toUpperCase()}
              </span>
              <strong>{f.title}</strong>
            </div>
            <p style={{ fontSize: "0.88rem", margin: "8px 0" }}>{f.claim}</p>
            {f.citations.map((c, cIdx) => (
              <div
                key={cIdx}
                className="citation-box"
                onClick={() => onInspectCitation(c)}
              >
                <div
                  style={{
                    display: "flex",
                    justifyContent: "space-between",
                    fontSize: "0.78rem",
                  }}
                >
                  <strong>
                    {c.source_path}
                    {c.page ? ` (Page ${c.page})` : ""} · L{c.start_line}–L{c.end_line}
                  </strong>
                  <span style={{ color: "#2563eb" }}>点击对照源文件 →</span>
                </div>
                <pre>{c.quote_excerpt}</pre>
              </div>
            ))}
          </div>
        ))}

        {bundle.report.limitations.length > 0 && (
          <>
            <h4>研究局限与范围边界</h4>
            <ul style={{ fontSize: "0.86rem", color: "#475569" }}>
              {bundle.report.limitations.map((lim, idx) => (
                <li key={idx}>{lim}</li>
              ))}
            </ul>
          </>
        )}
      </div>

      <div className="source-inspector">
        {!sourceSnippet ? (
          <p style={{ color: "#94a3b8", fontSize: "0.85rem" }}>
            点击左侧任意证据引用卡片，在此实时读取并高亮核对本地源文件的真实行区间与磁盘 SHA-256
            一致性。
          </p>
        ) : (
          <>
            <div
              style={{
                display: "flex",
                justifyContent: "space-between",
                alignItems: "center",
                gap: 8,
                paddingBottom: 8,
                borderBottom: "1px solid #334155",
                marginBottom: 10,
              }}
            >
              <div>
                <strong style={{ fontSize: "0.86rem" }}>
                  {sourceSnippet.source_path}
                  {sourceSnippet.page ? ` (PDF Page ${sourceSnippet.page})` : ""}
                </strong>
                <div style={{ fontSize: "0.74rem", color: "#94a3b8" }}>
                  高亮引用区间: L{sourceSnippet.highlight_start}–L{sourceSnippet.highlight_end} (共{" "}
                  {sourceSnippet.total_lines} 行)
                </div>
              </div>
              <span
                className={
                  sourceSnippet.sha256_status === "verified_unchanged"
                    ? "badge badge-green"
                    : "badge badge-red"
                }
              >
                {sourceSnippet.sha256_status === "verified_unchanged"
                  ? "SHA-256 一致未篡改"
                  : sourceSnippet.sha256_status}
              </span>
            </div>
            <div
              style={{
                fontSize: "0.72rem",
                color: "#94a3b8",
                marginBottom: 8,
                fontFamily: "monospace",
              }}
            >
              Disk SHA-256: {sourceSnippet.current_sha256.slice(0, 24)}…
            </div>
            <div>
              {sourceSnippet.lines.map((ln) => (
                <div
                  key={ln.line_no}
                  className={`code-line ${ln.highlighted ? "highlighted" : ""}`}
                >
                  <span className="code-lineno">L{ln.line_no}</span>
                  <span style={{ whiteSpace: "pre-wrap" }}>{ln.text}</span>
                </div>
              ))}
            </div>
          </>
        )}
      </div>
    </div>
  );
}
