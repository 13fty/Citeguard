//! Stdio MCP server exposing `verify_citations(markdown)` via the official `rmcp` SDK.
//!
//! Because MCP processes do not receive Claude Code's `session_id`, Layer-2 provenance
//! resolves against the most recently modified `.citeguard/evidence/<session>.jsonl` file
//! and degrades gracefully to a warning note if no session evidence exists yet.

use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::Utc;
use citeguard_core::{
    CitationVerifier, ValidationVerdict, VerifyPolicy, WorkspaceSandbox,
    find_latest_session_evidence, load_session_evidence,
};
use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{Implementation, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
    transport::stdio,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ledger::{LedgerEntry, append_ledger_entry, collect_violation_codes};

/// Arguments for the MCP `verify_citations` tool.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct VerifyCitationsRequest {
    /// Markdown report text containing inline `[[path#Lstart(-Lend)? | "verbatim quote"]]` citations.
    pub markdown: String,
    /// Optional override to treat Layer-2 provenance misses as blocking errors when session evidence exists.
    #[serde(default)]
    pub enforce_provenance: Option<bool>,
}

/// Structured response returned by `verify_citations`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyCitationsResponse {
    pub passed: bool,
    pub session_evidence_used: Option<String>,
    pub layer2_note: String,
    pub verdict: ValidationVerdict,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repair_feedback: Option<String>,
}

/// Pure deterministic core behind the MCP `verify_citations` tool (shared with selftest & tests).
pub fn execute_verify_citations(
    root: &Path,
    markdown: &str,
    enforce_provenance: bool,
) -> Result<VerifyCitationsResponse, String> {
    let sandbox = WorkspaceSandbox::new(root).map_err(|e| e.to_string())?;
    let latest = find_latest_session_evidence(sandbox.root());

    let (session_used, evidence_records, layer2_note) = match latest {
        Some((sess_id, ev_path)) => {
            let loaded = load_session_evidence(&ev_path).map_err(|e| e.to_string())?;
            let count = loaded.records.len();
            (
                Some(sess_id.clone()),
                loaded.records,
                format!(
                    "Loaded {count} evidence record(s) from most recently modified session '{sess_id}'."
                ),
            )
        }
        None => (
            None,
            Vec::new(),
            "No `.citeguard/evidence/*.jsonl` session file found; Layer-2 provenance skipped (warning only)."
                .to_string(),
        ),
    };

    let policy = VerifyPolicy {
        enforce_provenance,
        ..VerifyPolicy::default()
    };
    let verdict = CitationVerifier.verify_markdown(markdown, &evidence_records, &sandbox, policy);
    let passed = verdict.passed();
    let repair_feedback = if passed {
        None
    } else {
        Some(CitationVerifier::format_repair_feedback(&verdict))
    };

    let outcome = if !passed {
        "block"
    } else if verdict.warning_count() > 0 {
        "warn"
    } else {
        "pass"
    };
    let entry = LedgerEntry {
        ts: Utc::now().to_rfc3339(),
        session: session_used
            .clone()
            .unwrap_or_else(|| "mcp-no-session".to_string()),
        source: "mcp".to_string(),
        total: verdict.total_citations + verdict.malformed_citations,
        passed: verdict.passed_citations,
        codes: collect_violation_codes(&verdict),
        outcome: outcome.to_string(),
        retry: 0,
    };
    let _ = append_ledger_entry(sandbox.root(), &entry);

    Ok(VerifyCitationsResponse {
        passed,
        session_evidence_used: session_used,
        layer2_note,
        verdict,
        repair_feedback,
    })
}

/// MCP Server implementing `verify_citations` over stdio.
#[derive(Debug, Clone)]
pub struct CiteguardMcpServer {
    root: PathBuf,
    default_enforce_provenance: bool,
    tool_router: ToolRouter<Self>,
}

impl CiteguardMcpServer {
    #[must_use]
    pub fn new(root: PathBuf, default_enforce_provenance: bool) -> Self {
        Self {
            root,
            default_enforce_provenance,
            tool_router: Self::tool_router(),
        }
    }
}

#[tool_router(router = tool_router)]
impl CiteguardMcpServer {
    /// Verify inline `[[path#Lstart(-Lend)? | "verbatim quote"]]` citations in a Markdown report against files on disk and session Read/Grep evidence.
    #[tool(
        name = "verify_citations",
        description = "Deterministically verify all inline [[path#Lstart(-Lend)? | \"quote\"]] citations in Markdown text (zero LLM, millisecond check). Call before sending final code-review or audit reports."
    )]
    pub async fn verify_citations(&self, params: Parameters<VerifyCitationsRequest>) -> String {
        let req = params.0;
        let enforce = req
            .enforce_provenance
            .unwrap_or(self.default_enforce_provenance);
        match execute_verify_citations(&self.root, &req.markdown, enforce) {
            Ok(resp) => serde_json::to_string_pretty(&resp)
                .unwrap_or_else(|e| format!("{{\"passed\":false,\"error\":\"{e}\"}}")),
            Err(err) => serde_json::json!({
                "passed": false,
                "error": err
            })
            .to_string(),
        }
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for CiteguardMcpServer {
    fn get_info(&self) -> ServerConfig {
        let mut config = ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_instructions(
                "Deterministic 3-layer citation integrity verifier. Call `verify_citations` on your Markdown report before replying so forged quotes, wrong line numbers, and stale file anchors are caught immediately.",
            );
        config.server_info = Implementation::new("citeguard", env!("CARGO_PKG_VERSION"));
        config
    }
}

/// Run the stdio MCP server until the client closes stdin.
pub fn serve_stdio_blocking(root: PathBuf, default_enforce_provenance: bool) -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let server = CiteguardMcpServer::new(root, default_enforce_provenance);
        let service = server.serve(stdio()).await?;
        service.waiting().await?;
        Ok::<(), anyhow::Error>(())
    })
}
