import React from "react";
import type { StatechartResponse, TaskStatus } from "../types";

interface StatechartPanelProps {
  statechart: StatechartResponse | null;
  currentStatus: TaskStatus;
  leaseEpoch: number;
  leaseOwner: string | null;
}

const NODE_POSITIONS: Record<TaskStatus, { x: number; y: number }> = {
  PENDING: { x: 110, y: 120 },
  RUNNING: { x: 350, y: 120 },
  COMPLETED: { x: 620, y: 45 },
  FAILED: { x: 620, y: 120 },
  CANCELLED: { x: 620, y: 195 },
};

export function StatechartPanel({
  statechart,
  currentStatus,
  leaseEpoch,
  leaseOwner,
}: StatechartPanelProps): React.JSX.Element {
  if (!statechart) {
    return <p style={{ color: "#64748b" }}>正在加载代码派生的状态机模型...</p>;
  }

  return (
    <div>
      <div className="plan-card">
        <div
          style={{
            display: "flex",
            justifyContent: "space-between",
            alignItems: "center",
            marginBottom: 10,
          }}
        >
          <strong>代码派生任务状态机 (`/api/v1/statechart`)</strong>
          <span className="badge badge-blue">
            当前节点: {currentStatus} · epoch={leaseEpoch} · owner={leaseOwner ?? "none"}
          </span>
        </div>

        <div className="statechart-canvas">
          <svg viewBox="0 0 740 245" width="100%" height="230" role="img" aria-label="Task Lifecycle Statechart">
            <defs>
              <marker
                id="arrow"
                viewBox="0 0 10 10"
                refX="9"
                refY="5"
                markerWidth="6"
                markerHeight="6"
                orient="auto-start-reverse"
              >
                <path d="M 0 0 L 10 5 L 0 10 z" fill="#64748b" />
              </marker>
            </defs>

            {/* Edges derived directly from backend ALLOWED_TRANSITIONS */}
            {statechart.transitions.map((edge, idx) => {
              const src = NODE_POSITIONS[edge.source];
              const dst = NODE_POSITIONS[edge.target];
              const isRetryBackEdge = edge.source === "RUNNING" && edge.target === "PENDING";
              const isPendingCancel = edge.source === "PENDING" && edge.target === "CANCELLED";
              const isActiveSource = edge.source === currentStatus;
              const stroke = isActiveSource ? "#2563eb" : "#94a3b8";

              if (isRetryBackEdge) {
                return (
                  <path
                    key={idx}
                    d={`M ${src.x - 10} ${src.y + 24} Q 230 185 ${dst.x + 15} ${dst.y + 24}`}
                    fill="none"
                    stroke={stroke}
                    strokeWidth={isActiveSource ? 2.4 : 1.5}
                    strokeDasharray="5 3"
                    markerEnd="url(#arrow)"
                  />
                );
              }
              if (isPendingCancel) {
                return (
                  <path
                    key={idx}
                    d={`M ${src.x} ${src.y + 24} Q 340 235 ${dst.x - 62} ${dst.y + 6}`}
                    fill="none"
                    stroke={stroke}
                    strokeWidth={isActiveSource ? 2.4 : 1.5}
                    markerEnd="url(#arrow)"
                  />
                );
              }
              return (
                <line
                  key={idx}
                  x1={src.x + 62}
                  y1={src.y}
                  x2={dst.x - 66}
                  y2={dst.y}
                  stroke={stroke}
                  strokeWidth={isActiveSource ? 2.4 : 1.5}
                  markerEnd="url(#arrow)"
                />
              );
            })}

            {/* State Nodes */}
            {statechart.nodes.map((node) => {
              const pos = NODE_POSITIONS[node.status];
              const active = node.status === currentStatus;
              const fill = active
                ? "#2563eb"
                : node.is_terminal
                  ? "#f8fafc"
                  : "#eff6ff";
              const stroke = active
                ? "#1d4ed8"
                : node.is_terminal
                  ? "#94a3b8"
                  : "#60a5fa";
              const textColor = active ? "#ffffff" : "#0f172a";

              return (
                <g key={node.status}>
                  <rect
                    x={pos.x - 62}
                    y={pos.y - 22}
                    width={124}
                    height={44}
                    rx={10}
                    fill={fill}
                    stroke={stroke}
                    strokeWidth={active ? 3 : 1.5}
                  />
                  {node.is_terminal && (
                    <rect
                      x={pos.x - 58}
                      y={pos.y - 18}
                      width={116}
                      height={36}
                      rx={7}
                      fill="none"
                      stroke={active ? "#93c5fd" : "#cbd5e1"}
                      strokeWidth={1}
                    />
                  )}
                  <text
                    x={pos.x}
                    y={pos.y + 5}
                    textAnchor="middle"
                    fill={textColor}
                    fontSize={12}
                    fontWeight={700}
                    fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
                  >
                    {node.status}
                  </text>
                </g>
              );
            })}
          </svg>
        </div>

        <table className="data-table" style={{ marginTop: 12 }}>
          <thead>
            <tr>
              <th>跃迁</th>
              <th>触发事件</th>
              <th>围栏守卫</th>
              <th>核心不变式</th>
            </tr>
          </thead>
          <tbody>
            {statechart.transitions.map((tr, idx) => (
              <tr key={idx}>
                <td>
                  <code>
                    {tr.source} → {tr.target}
                  </code>
                </td>
                <td>{tr.trigger}</td>
                <td>
                  <code>{tr.fencing_guard}</code>
                </td>
                <td>{tr.invariant}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}
