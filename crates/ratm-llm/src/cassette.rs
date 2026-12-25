//! Record/Replay `CassetteLlmProvider` for deterministic zero-cost CI replay of real LLM runs.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use ratm_domain::errors::DomainError;
use ratm_domain::llm::{ChatMessage, LlmProvider, LlmResponse, ToolSpec};
use ratm_domain::redaction::redact_json_value;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CassetteMode {
    Record,
    Replay,
}

#[derive(Debug, Serialize, Deserialize)]
struct CassetteEntry {
    digest: String,
    model_name: String,
    recorded_at: String,
    request_message_count: usize,
    tool_count: usize,
    response: LlmResponse,
}

/// Compute a stable SHA-256 digest over canonicalized request inputs.
#[must_use]
pub fn compute_request_digest(
    model_name: &str,
    messages: &[ChatMessage],
    tools: &[ToolSpec],
) -> String {
    let canonical = json!({
        "model_name": model_name,
        "messages": messages,
        "tools": tools,
    });
    let encoded = serde_json::to_string(&canonical).unwrap_or_default();
    hex::encode(Sha256::digest(encoded.as_bytes()))
}

/// Deterministic cassette wrapper around an upstream live `LlmProvider`.
pub struct CassetteLlmProvider {
    cassette_dir: PathBuf,
    mode: CassetteMode,
    upstream: Option<Arc<dyn LlmProvider>>,
}

impl CassetteLlmProvider {
    #[must_use]
    pub fn new(
        cassette_dir: PathBuf,
        mode: CassetteMode,
        upstream: Option<Arc<dyn LlmProvider>>,
    ) -> Self {
        Self {
            cassette_dir,
            mode,
            upstream,
        }
    }
}

#[async_trait]
impl LlmProvider for CassetteLlmProvider {
    async fn complete(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        model_name: &str,
    ) -> Result<LlmResponse, DomainError> {
        let digest = compute_request_digest(model_name, messages, tools);
        let cassette_file = self.cassette_dir.join(format!("{digest}.json"));

        if self.mode == CassetteMode::Replay {
            if !cassette_file.is_file() {
                return Err(DomainError::fatal(
                    "CASSETTE_MISS",
                    format!(
                        "Cassette cache miss for digest={digest} under '{}'",
                        self.cassette_dir.display()
                    ),
                ));
            }
            let raw = std::fs::read_to_string(&cassette_file).map_err(|e| {
                DomainError::fatal("CASSETTE_IO_ERROR", format!("Failed reading cassette: {e}"))
            })?;
            let entry: CassetteEntry = serde_json::from_str(&raw).map_err(|e| {
                DomainError::fatal(
                    "CASSETTE_PARSE_ERROR",
                    format!("Invalid cassette JSON: {e}"),
                )
            })?;
            return Ok(entry.response);
        }

        let Some(ref upstream) = self.upstream else {
            return Err(DomainError::fatal(
                "CASSETTE_NO_UPSTREAM",
                "CassetteLlmProvider in 'record' mode requires an upstream LLM",
            ));
        };

        let response = upstream.complete(messages, tools, model_name).await?;
        std::fs::create_dir_all(&self.cassette_dir).map_err(|e| {
            DomainError::fatal(
                "CASSETTE_IO_ERROR",
                format!("Failed creating cassette directory: {e}"),
            )
        })?;
        let raw_entry = serde_json::to_value(CassetteEntry {
            digest: digest.clone(),
            model_name: model_name.to_string(),
            recorded_at: Utc::now().to_rfc3339(),
            request_message_count: messages.len(),
            tool_count: tools.len(),
            response: response.clone(),
        })
        .unwrap_or_else(|_| json!({}));
        let redacted = redact_json_value(&raw_entry);
        let pretty = serde_json::to_string_pretty(&redacted).unwrap_or_default();
        std::fs::write(&cassette_file, pretty).map_err(|e| {
            DomainError::fatal("CASSETTE_IO_ERROR", format!("Failed writing cassette: {e}"))
        })?;
        Ok(response)
    }
}
