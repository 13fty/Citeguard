import React, { useEffect, useState } from "react";
import type { ServerConfigResponse, TaskProfile } from "../types";
import type { SubmitTaskInput } from "../api/client";

interface SubmitDrawerProps {
  serverConfig: ServerConfigResponse | null;
  defaultWorkspace: string;
  defaultModel: string;
  submitting: boolean;
  onCancel: () => void;
  onSubmit: (input: SubmitTaskInput) => Promise<void>;
}

export function SubmitDrawer({
  serverConfig,
  defaultWorkspace,
  defaultModel,
  submitting,
  onCancel,
  onSubmit,
}: SubmitDrawerProps): React.JSX.Element {
  const [goalPrompt, setGoalPrompt] = useState<string>("");
  const [workspaceRoot, setWorkspaceRoot] = useState<string>(defaultWorkspace);
  const [profile, setProfile] = useState<TaskProfile>("standard");
  const [modelName, setModelName] = useState<string>(defaultModel);
  const [enableCritic, setEnableCritic] = useState<boolean>(false);
  const [criticModelName, setCriticModelName] = useState<string>(
    serverConfig?.critic_model ?? "",
  );

  useEffect(() => {
    if (defaultWorkspace) {
      setWorkspaceRoot(defaultWorkspace);
    }
  }, [defaultWorkspace]);

  async function handleFormSubmit(e: React.FormEvent): Promise<void> {
    e.preventDefault();
    await onSubmit({
      goalPrompt,
      workspaceRoot,
      profile,
      modelName: modelName || serverConfig?.default_model || "gpt-4o-mini",
      enableCritic,
      criticModelName,
    });
    setGoalPrompt("");
  }

  return (
    <form className="submit-drawer" onSubmit={(e) => void handleFormSubmit(e)}>
      <strong>提交新的本地代码/文档研究任务</strong>
      <div style={{ marginTop: 10 }}>
        <textarea
          rows={3}
          style={{ width: "100%" }}
          placeholder="五要素提示建议：目标 / 可判定完成标准 / 预期证据 / 已知线索 / 硬约束"
          value={goalPrompt}
          onChange={(e) => setGoalPrompt(e.target.value)}
          required
        />
      </div>
      <div className="form-grid">
        <div>
          <label style={{ fontSize: "0.78rem", color: "#475569" }}>
            本地项目目录 (需在服务端允许白名单内)
          </label>
          <input
            style={{ width: "100%", marginTop: 4 }}
            value={workspaceRoot}
            onChange={(e) => setWorkspaceRoot(e.target.value)}
            placeholder="/Users/seth/your-project"
            required
          />
          {serverConfig && serverConfig.allowed_workspace_roots.length > 0 && (
            <div style={{ marginTop: 4, fontSize: "0.74rem", color: "#64748b" }}>
              允许根目录:{" "}
              {serverConfig.allowed_workspace_roots.map((root) => (
                <code
                  key={root}
                  onClick={() => setWorkspaceRoot(root)}
                  style={{
                    marginRight: 8,
                    cursor: "pointer",
                    textDecoration: "underline",
                  }}
                >
                  {root}
                </code>
              ))}
            </div>
          )}
        </div>
        <div>
          <label style={{ fontSize: "0.78rem", color: "#475569" }}>预算档位</label>
          <select
            style={{ width: "100%", marginTop: 4 }}
            value={profile}
            onChange={(e) => setProfile(e.target.value as TaskProfile)}
          >
            <option value="standard">standard (35 步)</option>
            <option value="deep">deep (70 步长程研究)</option>
          </select>
        </div>
        <div>
          <label style={{ fontSize: "0.78rem", color: "#475569" }}>作者模型名称</label>
          <input
            style={{ width: "100%", marginTop: 4 }}
            value={modelName}
            onChange={(e) => setModelName(e.target.value)}
            placeholder="gpt-4o-mini / deepseek-chat"
          />
        </div>
      </div>
      <div
        style={{
          marginTop: 12,
          display: "flex",
          flexWrap: "wrap",
          justifyContent: "space-between",
          alignItems: "center",
          gap: 10,
        }}
      >
        <div style={{ display: "flex", alignItems: "center", gap: 10, fontSize: "0.84rem" }}>
          <label style={{ display: "flex", alignItems: "center", gap: 6, cursor: "pointer" }}>
            <input
              type="checkbox"
              checked={enableCritic}
              onChange={(e) => setEnableCritic(e.target.checked)}
            />
            启用 Layer-4 跨模型对抗审查 (Critic)
          </label>
          {enableCritic && (
            <input
              value={criticModelName}
              onChange={(e) => setCriticModelName(e.target.value)}
              placeholder="可选覆盖 Critic 模型名"
              style={{ width: 210 }}
            />
          )}
        </div>
        <div style={{ display: "flex", gap: 8 }}>
          <button type="button" onClick={onCancel}>
            取消
          </button>
          <button type="submit" className="btn-primary" disabled={submitting}>
            {submitting ? "正在入队..." : "提交并开始研究"}
          </button>
        </div>
      </div>
    </form>
  );
}
