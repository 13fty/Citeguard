//! Code-derived statechart specification and Mermaid generator for `TaskStatus` lifecycle.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::enums::TaskStatus;
use crate::state_machine::all_allowed_edges;

/// Metadata for a single canonical `TaskStatus` state node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateNodeSpec {
    pub status: TaskStatus,
    pub is_terminal: bool,
    pub summary: String,
}

/// Documented transition edge grounded in `allowed_targets`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateTransitionSpec {
    pub source: TaskStatus,
    pub target: TaskStatus,
    pub trigger: String,
    pub fencing_guard: String,
    pub invariant: String,
}

/// Canonical task lifecycle nodes.
#[must_use]
pub fn state_nodes() -> Vec<StateNodeSpec> {
    vec![
        StateNodeSpec {
            status: TaskStatus::Pending,
            is_terminal: false,
            summary: "Durable queue entry awaiting lease acquisition (`available_at <= now`)."
                .to_string(),
        },
        StateNodeSpec {
            status: TaskStatus::Running,
            is_terminal: false,
            summary:
                "Leased exclusively to `(lease_owner, lease_epoch)` with active heartbeat renewal."
                    .to_string(),
        },
        StateNodeSpec {
            status: TaskStatus::Completed,
            is_terminal: true,
            summary: "Terminal state after Layer 1-3 Citation Integrity (+ optional Layer 4) pass."
                .to_string(),
        },
        StateNodeSpec {
            status: TaskStatus::Failed,
            is_terminal: true,
            summary:
                "Terminal state after fatal error, budget exhaustion, or validation retry limit."
                    .to_string(),
        },
        StateNodeSpec {
            status: TaskStatus::Cancelled,
            is_terminal: true,
            summary:
                "Terminal state via immediate PENDING cancel, cooperative worker exit, or reaper."
                    .to_string(),
        },
    ]
}

/// Canonical lifecycle transitions paired with fencing guards and invariants.
#[must_use]
pub fn state_transitions() -> Vec<StateTransitionSpec> {
    vec![
        StateTransitionSpec {
            source: TaskStatus::Pending,
            target: TaskStatus::Running,
            trigger: "acquire_next_lease / acquire_lease_for_task".to_string(),
            fencing_guard: "BEGIN IMMEDIATE + lease_epoch = lease_epoch + 1".to_string(),
            invariant: "At most one active `(lease_owner, lease_epoch)` owns a RUNNING task."
                .to_string(),
        },
        StateTransitionSpec {
            source: TaskStatus::Pending,
            target: TaskStatus::Cancelled,
            trigger: "request_cancel while PENDING".to_string(),
            fencing_guard: "BEGIN IMMEDIATE status == PENDING".to_string(),
            invariant: "Terminal immediately; sets `finished_at` and `cancel_requested = true`."
                .to_string(),
        },
        StateTransitionSpec {
            source: TaskStatus::Running,
            target: TaskStatus::Completed,
            trigger: "submit_report passes Layer 1-3 (+ optional Layer 4)".to_string(),
            fencing_guard: "fenced_task_update(worker_id, expected_epoch)".to_string(),
            invariant: "Atomic W6 commit clears lease and persists `final_output_json`."
                .to_string(),
        },
        StateTransitionSpec {
            source: TaskStatus::Running,
            target: TaskStatus::Failed,
            trigger: "fatal error / budget or validation retries exhausted".to_string(),
            fencing_guard: "fenced_task_update(worker_id, expected_epoch)".to_string(),
            invariant: "Terminal; records redacted `last_error_code` and clears lease.".to_string(),
        },
        StateTransitionSpec {
            source: TaskStatus::Running,
            target: TaskStatus::Cancelled,
            trigger: "cooperative worker exit OR reaper sees expired lease + cancel_requested"
                .to_string(),
            fencing_guard: "fenced_task_update OR reaper lease_expires_at < now".to_string(),
            invariant: "Expired cancelled task never re-enters PENDING.".to_string(),
        },
        StateTransitionSpec {
            source: TaskStatus::Running,
            target: TaskStatus::Pending,
            trigger: "schedule_retry (transient backoff) OR reaper recovers expired lease"
                .to_string(),
            fencing_guard: "fenced_task_update OR reaper lease_expires_at < now".to_string(),
            invariant: "Clears stale lease; bumps `attempt_count` or `resume_count`.".to_string(),
        },
    ]
}

/// Crash recovery windows W1-W7 documented in `docs/STATECHART.md`.
pub const CRASH_WINDOWS: &[(&str, &str, &str)] = &[
    (
        "W1",
        "before_llm_mark",
        "Prior step committed; resume starts next step_seq cleanly.",
    ),
    (
        "W2",
        "in_flight_llm_before_cp1",
        "Step in PLANNING_LLM; increments uncertain_llm_calls.",
    ),
    (
        "W3",
        "after_cp1_before_tool_start",
        "Reuses saved llm_response_json; skips duplicate LLM.",
    ),
    (
        "W4",
        "during_tool_1_before_cp2",
        "Re-runs READ_ONLY Tool_1 (`attempt_count + 1`).",
    ),
    (
        "W5",
        "after_tool_1_cp2_before_tool_2",
        "Skips SUCCEEDED Tool_1; resumes directly at Tool_2.",
    ),
    (
        "W6",
        "during_submit_verify_before_commit",
        "Re-runs deterministic verifier; commits once.",
    ),
    (
        "W7",
        "zombie_pause_sigstop_before_write",
        "Stale epoch hits rowcount=0 -> fenced.",
    ),
];

/// Assert `state_transitions()` covers the exact edge set of `all_allowed_edges()`.
pub fn verify_statechart_matches_transitions() -> Result<(), String> {
    let expected: BTreeSet<(TaskStatus, TaskStatus)> = all_allowed_edges().into_iter().collect();
    let declared: BTreeSet<(TaskStatus, TaskStatus)> = state_transitions()
        .into_iter()
        .map(|edge| (edge.source, edge.target))
        .collect();
    if expected != declared {
        let missing: Vec<_> = expected.difference(&declared).collect();
        let extra: Vec<_> = declared.difference(&expected).collect();
        return Err(format!(
            "Statechart drift detected! missing={missing:?}, extra={extra:?}"
        ));
    }
    Ok(())
}

/// Render a deterministic Mermaid `stateDiagram-v2` directly from code.
#[must_use]
pub fn render_mermaid_statechart() -> String {
    verify_statechart_matches_transitions().expect("statechart edges must match state machine");
    let mut lines = vec![
        "stateDiagram-v2".to_string(),
        "    [*] --> PENDING : create_task (Idempotency-Key)".to_string(),
    ];
    for edge in state_transitions() {
        lines.push(format!(
            "    {} --> {} : {}",
            edge.source.as_str(),
            edge.target.as_str(),
            edge.trigger
        ));
    }
    for node in state_nodes() {
        if node.is_terminal {
            lines.push(format!("    {} --> [*]", node.status.as_str()));
        }
    }
    lines.join("\n")
}

/// Render the full drift-checked `docs/STATECHART.md` document from code.
#[must_use]
pub fn render_statechart_markdown() -> String {
    let mermaid = render_mermaid_statechart();
    let mut lines = vec![
        "# RATM Task Lifecycle Statechart & Concurrency Invariants".to_string(),
        String::new(),
        "> **Auto-generated from `crates/ratm-domain/src/statechart.rs` and `state_machine.rs`.**"
            .to_string(),
        "> Do not hand-edit. Refresh via `make statechart`; verified by `cargo test --workspace`."
            .to_string(),
        String::new(),
        "## 1. Canonical Lifecycle State Diagram".to_string(),
        String::new(),
        "```mermaid".to_string(),
        mermaid,
        "```".to_string(),
        String::new(),
        "## 2. Transition & Fencing Invariant Table".to_string(),
        String::new(),
        "| Source | Target | Trigger | Fencing Guard | Guaranteed Invariant |".to_string(),
        "| :--- | :--- | :--- | :--- | :--- |".to_string(),
    ];

    for edge in state_transitions() {
        lines.push(format!(
            "| `{}` | `{}` | {} | `{}` | {} |",
            edge.source.as_str(),
            edge.target.as_str(),
            edge.trigger,
            edge.fencing_guard,
            edge.invariant
        ));
    }

    lines.extend([
        String::new(),
        "## 3. Crash-Window Recovery Boundaries (`W1`-`W7`)".to_string(),
        String::new(),
        "| Window | Fault Hook | Recovery Guarantee |".to_string(),
        "| :---: | :--- | :--- |".to_string(),
    ]);
    for (win, hook, guarantee) in CRASH_WINDOWS {
        lines.push(format!("| **{win}** | `{hook}` | {guarantee} |"));
    }
    lines.push(String::new());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statechart_matches_state_machine_edges() {
        assert!(verify_statechart_matches_transitions().is_ok());
        let md = render_statechart_markdown();
        assert!(md.contains("stateDiagram-v2"));
        assert!(md.contains("W7"));
    }
}
