import React from "react";
import type { RevertConflict, RevertTarget } from "../../types";

interface RevertConfirmModalProps {
  relPath: string;
  target: RevertTarget;
  eventId?: number;
  submitting: boolean;
  conflict: RevertConflict | null;
  onCancel: () => void;
  onConfirm: (force: boolean) => void;
}

export function RevertConfirmModal({
  relPath,
  target,
  eventId,
  submitting,
  conflict,
  onCancel,
  onConfirm,
}: RevertConfirmModalProps): React.JSX.Element {
  const targetLabel =
    target === "before_event"
      ? `事件 #${eventId ?? "最新"} 发生前的快照`
      : "本次打开文件夹时的初始基线";

  return (
    <div className="modal-backdrop" onClick={onCancel}>
      <div className="modal-card" onClick={(e) => e.stopPropagation()}>
        <div className="modal-header">
          <h3>↩ 确认手动回滚文件</h3>
          <button className="btn-micro" onClick={onCancel}>
            ✕
          </button>
        </div>

        <div className="modal-body">
          <p>
            即将把磁盘上的文件 <code>{relPath}</code> 恢复到 <strong>{targetLabel}</strong>。
          </p>
          <p className="modal-note">
            说明：若该文件是在监视开始后新建的，回滚到初始基线或创建前快照将会删除该新建文件；
            回滚操作本身也会记录到右侧 DVR 时间轴中（仍可再次撤销）。
          </p>

          {conflict && (
            <div className="modal-conflict-box">
              <strong>⚠️ 检测到磁盘并发冲突（SHA-256 已漂移）</strong>
              <p>{conflict.message}</p>
              <div className="conflict-shas">
                <div>预期快照 SHA-256: <code>{conflict.expected_sha256?.slice(0, 16) ?? "无"}</code></div>
                <div>当前磁盘 SHA-256: <code>{conflict.current_sha256?.slice(0, 16) ?? "文件已不存在"}</code></div>
              </div>
            </div>
          )}
        </div>

        <div className="modal-footer">
          <button onClick={onCancel} disabled={submitting}>
            取消
          </button>
          {conflict ? (
            <button
              className="btn-danger"
              disabled={submitting}
              onClick={() => onConfirm(true)}
            >
              {submitting ? "强制覆盖中..." : "确认强制覆盖回滚"}
            </button>
          ) : (
            <button
              className="btn-primary"
              disabled={submitting}
              onClick={() => onConfirm(false)}
            >
              {submitting ? "正在回滚..." : "确认执行回滚"}
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
