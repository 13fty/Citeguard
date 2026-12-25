//! Base contract for `READ_ONLY` corpus tools executed safely on blocking threads.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ratm_domain::errors::DomainError;
use ratm_domain::llm::ToolSpec;
use ratm_domain::models::EvidenceMeta;
use serde_json::Value;

use crate::sandbox::WorkspaceSandbox;

/// Standardized return envelope from a `ReadOnlyCorpusTool`.
#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub payload: Value,
    pub evidence: Option<EvidenceMeta>,
    pub pdf_snapshot_lines: Option<BTreeMap<String, Vec<String>>>,
}

impl ToolOutput {
    #[must_use]
    pub fn plain(payload: Value) -> Self {
        Self {
            payload,
            evidence: None,
            pdf_snapshot_lines: None,
        }
    }
}

/// Pure `READ_ONLY` corpus tool executed with `spawn_blocking` + timeout isolation.
pub trait ReadOnlyCorpusTool: Send + Sync {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn parameters_json_schema(&self) -> Value;

    fn to_spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().to_string(),
            description: self.description().to_string(),
            parameters_json_schema: self.parameters_json_schema(),
        }
    }

    fn execute_sync(
        &self,
        sandbox: &WorkspaceSandbox,
        raw_arguments_json: &str,
    ) -> Result<ToolOutput, DomainError>;
}

/// Execute a `ReadOnlyCorpusTool` on Tokio's blocking thread pool with strict timeout isolation.
pub async fn execute_tool_isolated(
    tool: Arc<dyn ReadOnlyCorpusTool>,
    sandbox: WorkspaceSandbox,
    raw_arguments_json: String,
    timeout_seconds: f64,
) -> Result<ToolOutput, DomainError> {
    let tool_name = tool.name();
    let timeout = Duration::from_secs_f64(timeout_seconds.max(0.1));
    let join_fut =
        tokio::task::spawn_blocking(move || tool.execute_sync(&sandbox, &raw_arguments_json));
    let join_res = tokio::time::timeout(timeout, join_fut).await.map_err(|_| {
        DomainError::ToolValidation(format!(
            "Tool '{tool_name}' timed out after {timeout_seconds:.1}s"
        ))
    })?;
    join_res.map_err(|e| {
        DomainError::ToolValidation(format!("Tool '{tool_name}' worker thread failed: {e}"))
    })?
}
