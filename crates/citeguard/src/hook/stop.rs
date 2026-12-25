//! Stop hook handler: verifies inline citations in the final assistant reply.
//!
//! Supports both observe-only mode (Phase 1 baseline measurement) and blocking
//! enforcement mode (Phase 2) with bounded retries and strict fail-open semantics.

use std::collections::BTreeMap;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use chrono::Utc;
use citeguard_core::{
    CitationVerifier, VerifyPolicy, WorkspaceSandbox, load_session_evidence, sanitize_session_id,
    session_evidence_path,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::hook::payload::{StopPayload, read_transcript_snapshot};
use crate::hook::post_read::{record_hook_internal_error, resolve_project_root};
use crate::ledger::{LedgerEntry, append_ledger_entry, collect_violation_codes};

#[derive(Debug, Clone, Copy)]
pub struct StopHookOptions {
    pub observe_only: bool,
    pub enforce_provenance: bool,
    pub max_retries: u32,
}

impl Default for StopHookOptions {
    fn default() -> Self {
        Self {
            observe_only: true,
            enforce_provenance: false,
            max_retries: 3,
        }
    }
}

/// Optional JSON stdout emitted to Claude Code when blocking a Stop event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopDecision {
    Allow,
    Block { reason: String },
}

impl StopDecision {
    /// Render the exact JSON string expected by Claude Code on stdout (or `None` to allow).
    #[must_use]
    pub fn to_stdout_json(&self) -> Option<String> {
        match self {
            Self::Allow => None,
            Self::Block { reason } => Some(
                json!({
                    "decision": "block",
                    "reason": reason
                })
                .to_string(),
            ),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RetryState {
    #[serde(default)]
    consecutive_retries: u32,
    #[serde(default)]
    retries_by_turn: BTreeMap<String, u32>,
}

/// Run `hook stop` fail-open. Any internal error or panic returns `StopDecision::Allow`
/// after recording `HOOK_INTERNAL_ERROR` in the ledger.
pub fn handle_stop_fail_open(
    raw_stdin: &str,
    root_override: Option<&Path>,
    opts: StopHookOptions,
) -> StopDecision {
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        process_stop(raw_stdin, root_override, opts)
    }));

    match outcome {
        Ok(Ok(decision)) => decision,
        Ok(Err(err_msg)) => {
            record_hook_internal_error(root_override, raw_stdin, &err_msg);
            StopDecision::Allow
        }
        Err(_) => {
            record_hook_internal_error(root_override, raw_stdin, "panic in stop hook");
            StopDecision::Allow
        }
    }
}

fn process_stop(
    raw_stdin: &str,
    root_override: Option<&Path>,
    opts: StopHookOptions,
) -> Result<StopDecision, String> {
    let payload: StopPayload =
        serde_json::from_str(raw_stdin).map_err(|e| format!("invalid Stop JSON: {e}"))?;

    let root = resolve_project_root(root_override, payload.cwd.as_deref())?;
    let sandbox = WorkspaceSandbox::new(&root).map_err(|e| e.to_string())?;
    let session_id = if payload.session_id.trim().is_empty() {
        "default".to_string()
    } else {
        payload.session_id.clone()
    };

    // Extract last assistant message (prefer direct payload field, fall back to transcript JSONL)
    let (assistant_text, turn_key) = extract_assistant_and_turn(&payload)?;
    let Some(markdown) = assistant_text else {
        return Ok(StopDecision::Allow);
    };

    let parsed = citeguard_core::parse_markdown(&markdown);
    if parsed.citations.is_empty() && parsed.malformed.is_empty() && parsed.plain_refs.is_empty() {
        return Ok(StopDecision::Allow);
    }

    let ev_path = session_evidence_path(sandbox.root(), &session_id);
    let loaded = load_session_evidence(&ev_path).map_err(|e| e.to_string())?;

    let policy = VerifyPolicy {
        enforce_provenance: opts.enforce_provenance,
        ..VerifyPolicy::default()
    };
    let verdict = CitationVerifier.verify_parsed(&parsed, &loaded.records, &sandbox, policy);
    let codes = collect_violation_codes(&verdict);

    // If there are only plain_refs (no `[[...]]` citations or malformed tags), record warnings if any and allow.
    if verdict.total_citations == 0 && verdict.malformed_citations == 0 {
        if !codes.is_empty() {
            let entry = LedgerEntry {
                ts: Utc::now().to_rfc3339(),
                session: session_id,
                source: "stop".to_string(),
                total: 0,
                passed: 0,
                codes,
                outcome: "warn".to_string(),
                retry: 0,
            };
            let _ = append_ledger_entry(sandbox.root(), &entry);
        }
        return Ok(StopDecision::Allow);
    }

    if verdict.passed() {
        let state_path = retry_state_path(sandbox.root(), &session_id);
        reset_consecutive_retries(&state_path);
        let outcome = if verdict.warning_count() > 0 {
            "warn"
        } else {
            "pass"
        };
        let entry = LedgerEntry {
            ts: Utc::now().to_rfc3339(),
            session: session_id,
            source: "stop".to_string(),
            total: verdict.total_citations + verdict.malformed_citations,
            passed: verdict.passed_citations,
            codes,
            outcome: outcome.to_string(),
            retry: 0,
        };
        let _ = append_ledger_entry(sandbox.root(), &entry);
        return Ok(StopDecision::Allow);
    }

    // Verification failed with blocking errors
    if opts.observe_only {
        let entry = LedgerEntry {
            ts: Utc::now().to_rfc3339(),
            session: session_id,
            source: "stop".to_string(),
            total: verdict.total_citations + verdict.malformed_citations,
            passed: verdict.passed_citations,
            codes,
            outcome: "warn".to_string(),
            retry: 0,
        };
        let _ = append_ledger_entry(sandbox.root(), &entry);
        return Ok(StopDecision::Allow);
    }

    // Enforced mode: check & persist bounded per-turn + consecutive retry counter.
    // Using `stop_hook_active` alongside `turn_key` guarantees retry termination even if
    // the host appends synthetic user messages during Stop-hook feedback loops.
    let state_path = retry_state_path(sandbox.root(), &session_id);
    let mut state = load_retry_state(&state_path);
    let turn_retries = state.retries_by_turn.get(&turn_key).copied().unwrap_or(0);
    let current_retries = if payload.stop_hook_active {
        state.consecutive_retries.max(turn_retries)
    } else {
        turn_retries
    };

    if current_retries >= opts.max_retries {
        state.consecutive_retries = 0;
        save_retry_state(&state_path, &state);
        let entry = LedgerEntry {
            ts: Utc::now().to_rfc3339(),
            session: session_id,
            source: "stop".to_string(),
            total: verdict.total_citations + verdict.malformed_citations,
            passed: verdict.passed_citations,
            codes,
            outcome: "release".to_string(),
            retry: current_retries,
        };
        let _ = append_ledger_entry(sandbox.root(), &entry);
        return Ok(StopDecision::Allow);
    }

    let next_retry = current_retries + 1;
    state.consecutive_retries = next_retry;
    state.retries_by_turn.insert(turn_key, next_retry);
    save_retry_state(&state_path, &state);

    let entry = LedgerEntry {
        ts: Utc::now().to_rfc3339(),
        session: session_id,
        source: "stop".to_string(),
        total: verdict.total_citations + verdict.malformed_citations,
        passed: verdict.passed_citations,
        codes,
        outcome: "block".to_string(),
        retry: next_retry,
    };
    let _ = append_ledger_entry(sandbox.root(), &entry);

    let reason = format!(
        "{}\n\n(Attempt {next_retry}/{})",
        CitationVerifier::format_repair_feedback(&verdict),
        opts.max_retries
    );
    Ok(StopDecision::Block { reason })
}

fn extract_assistant_and_turn(payload: &StopPayload) -> Result<(Option<String>, String), String> {
    let snapshot = if let Some(ref tp) = payload.transcript_path
        && !tp.trim().is_empty()
        && Path::new(tp).is_file()
    {
        Some(read_transcript_snapshot(Path::new(tp))?)
    } else {
        None
    };

    let direct_msg = payload
        .last_assistant_message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let text = direct_msg.or_else(|| {
        snapshot
            .as_ref()
            .and_then(|s| s.last_assistant_text.clone())
    });
    let turn_key = snapshot
        .map(|s| s.turn_key)
        .unwrap_or_else(|| "turn-0".to_string());

    Ok((text, turn_key))
}

fn retry_state_path(root: &Path, session_id: &str) -> PathBuf {
    let safe = sanitize_session_id(session_id);
    root.join(".citeguard")
        .join("state")
        .join(format!("{safe}.json"))
}

fn load_retry_state(path: &Path) -> RetryState {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_retry_state(path: &Path, state: &RetryState) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(state) {
        let _ = fs::write(path, text);
    }
}

fn reset_consecutive_retries(path: &Path) {
    if !path.is_file() {
        return;
    }
    let mut state = load_retry_state(path);
    if state.consecutive_retries != 0 {
        state.consecutive_retries = 0;
        save_retry_state(path, &state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_hook_active_caps_retries_even_when_transcript_user_uuid_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join("a.rs"), "pub fn real_function_name() {}\n").unwrap();

        let opts = StopHookOptions {
            observe_only: false,
            enforce_provenance: false,
            max_retries: 2,
        };

        // Simulate Claude Code appending a new user frame UUID on each Stop-hook retry
        let t1 = root.join("t1.jsonl");
        let t2 = root.join("t2.jsonl");
        let t3 = root.join("t3.jsonl");
        fs::write(
            &t1,
            "{\"type\":\"user\",\"uuid\":\"u-1\",\"message\":{\"role\":\"user\",\"content\":\"Check a.rs\"}}\n",
        )
        .unwrap();
        fs::write(
            &t2,
            "{\"type\":\"user\",\"uuid\":\"u-2\",\"message\":{\"role\":\"user\",\"content\":\"Stop hook retry 1\"}}\n",
        )
        .unwrap();
        fs::write(
            &t3,
            "{\"type\":\"user\",\"uuid\":\"u-3\",\"message\":{\"role\":\"user\",\"content\":\"Stop hook retry 2\"}}\n",
        )
        .unwrap();

        let mk = |tp: &Path, active: bool| {
            json!({
                "session_id": "s-cap",
                "cwd": root.to_string_lossy(),
                "transcript_path": tp.to_string_lossy(),
                "last_assistant_message": "Bad [[a.rs#L1 | \"forged text not in a.rs at all\"]]",
                "stop_hook_active": active
            })
            .to_string()
        };

        assert!(matches!(
            handle_stop_fail_open(&mk(&t1, false), Some(root), opts),
            StopDecision::Block { .. }
        ));
        assert!(matches!(
            handle_stop_fail_open(&mk(&t2, true), Some(root), opts),
            StopDecision::Block { .. }
        ));
        assert_eq!(
            handle_stop_fail_open(&mk(&t3, true), Some(root), opts),
            StopDecision::Allow
        );
    }
}
