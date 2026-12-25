import React, { useState } from "react";
import { getApiBaseUrl } from "../../api/base";

interface HookSetupModalProps {
  token: string;
  watchedRoot: string;
  sampleFilePath: string | null;
  onSendTestEvent: () => Promise<void>;
  onClose: () => void;
}

export function HookSetupModal({
  token,
  watchedRoot,
  sampleFilePath,
  onSendTestEvent,
  onClose,
}: HookSetupModalProps): React.JSX.Element {
  const [copied, setCopied] = useState<string | null>(null);
  const [testing, setTesting] = useState<boolean>(false);

  const origin =
    getApiBaseUrl() || (typeof window !== "undefined" ? window.location.origin : "http://127.0.0.1:18420");
  const endpoint = `${origin}/api/v1/watch/activity`;

  const claudeHookCommand = `curl -sS -X POST '${endpoint}' -H 'Authorization: Bearer ${token}' -H 'Content-Type: application/json' --data-binary @- >/dev/null 2>&1 || true`;

  const claudeSettingsJson = JSON.stringify(
    {
      hooks: {
        PreToolUse: [
          {
            matcher: "Read|Grep|Glob|Edit|Write|MultiEdit|Bash",
            hooks: [
              {
                type: "command",
                command: claudeHookCommand,
              },
            ],
          },
        ],
        PostToolUse: [
          {
            matcher: "Read|Grep|Glob|Edit|Write|MultiEdit",
            hooks: [
              {
                type: "command",
                command: claudeHookCommand,
              },
            ],
          },
        ],
      },
    },
    null,
    2,
  );

  const sampleTarget = sampleFilePath ?? "README.md";
  const curlExample = `curl -X POST '${endpoint}' \\
  -H 'Authorization: Bearer ${token}' \\
  -H 'Content-Type: application/json' \\
  -d '${JSON.stringify({
    agent_name: "External Agent",
    action: "read",
    file_path: sampleTarget,
    start_line: 1,
    end_line: 30,
    summary: `Inspecting ${sampleTarget} L1-L30`,
  })}'`;

  async function copyText(key: string, text: string): Promise<void> {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(key);
      window.setTimeout(() => setCopied((cur) => (cur === key ? null : cur)), 2000);
    } catch {
      // Fallback ignored
    }
  }

  async function handleTest(): Promise<void> {
    setTesting(true);
    try {
      await onSendTestEvent();
    } finally {
      setTesting(false);
    }
  }

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal-card modal-wide" onClick={(e) => e.stopPropagation()}>
        <div className="modal-header">
          <h3>🔌 接入外部 Agent Hook（Layer-3 透视读取与搜索）</h3>
          <button className="btn-micro" onClick={onClose}>
            ✕
          </button>
        </div>

        <div className="modal-body">
          <p className="modal-note">
            <strong>文件写入/修改/删除默认零配置自动监听</strong>（无需任何 Hook）。
            如果你希望连外部 Agent <strong>正在读取哪几行、正在 Grep 搜索什么</strong>也像 Computer Use 一样实时投屏到聚光灯视口，
            只需将下方配置放入目标文件夹 <code>{watchedRoot}/.claude/settings.local.json</code>：
          </p>

          <div className="hook-section">
            <div className="hook-section-head">
              <strong>1. Claude Code 原生 Hook（直接复制可用）</strong>
              <button
                className="btn-micro"
                onClick={() => void copyText("claude", claudeSettingsJson)}
              >
                {copied === "claude" ? "已复制 ✓" : "复制 JSON"}
              </button>
            </div>
            <pre className="hook-code">{claudeSettingsJson}</pre>
          </div>

          <div className="hook-section">
            <div className="hook-section-head">
              <strong>2. 通用外部 Agent / 自定义脚本 HTTP 推送示例</strong>
              <button className="btn-micro" onClick={() => void copyText("curl", curlExample)}>
                {copied === "curl" ? "已复制 ✓" : "复制 curl"}
              </button>
            </div>
            <pre className="hook-code">{curlExample}</pre>
          </div>
        </div>

        <div className="modal-footer">
          <button className="btn-accent" disabled={testing} onClick={() => void handleTest()}>
            {testing ? "正在发送..." : "⚡ 发送一条模拟读取事件测试聚光灯"}
          </button>
          <button className="btn-primary" onClick={onClose}>
            完成
          </button>
        </div>
      </div>
    </div>
  );
}
