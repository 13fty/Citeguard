//! End-to-end deterministic self-test (`citeguard selftest --json`).
//!
//! Exercises the full `PostToolUse -> evidence -> verify -> Stop hook -> ledger -> audit`
//! pipeline in an isolated temporary workspace with zero network or LLM calls.

use std::fs;

use citeguard_core::{
    CitationVerifier, VerifyPolicy, ViolationCode, WorkspaceSandbox, load_session_evidence,
    session_evidence_path,
};
use serde::Serialize;
use serde_json::json;

use crate::hook::post_read::handle_post_read_fail_open;
use crate::hook::stop::{StopDecision, StopHookOptions, handle_stop_fail_open};
use crate::install::{InstallMode, InstallOptions, apply_install};
use crate::ledger::{AttentionCode, compute_audit};
use crate::mcp::execute_verify_citations;

#[derive(Debug, Serialize)]
pub struct SelftestCheck {
    pub name: &'static str,
    pub passed: bool,
    pub detail: String,
}

#[derive(Debug, Serialize)]
pub struct SelftestReport {
    pub verdict: &'static str,
    pub checks: Vec<SelftestCheck>,
}

pub fn run_selftest() -> SelftestReport {
    let mut checks = Vec::new();

    let Ok(tmp) = tempfile::tempdir() else {
        return SelftestReport {
            verdict: "FAILED",
            checks: vec![SelftestCheck {
                name: "tempdir",
                passed: false,
                detail: "failed to create temp directory".to_string(),
            }],
        };
    };
    let root = tmp.path();

    // 1. Seed fixture files (including CRLF + UTF-8 BOM)
    let src_dir = root.join("src");
    let _ = fs::create_dir_all(&src_dir);
    let auth_path = src_dir.join("auth.rs");
    let config_path = src_dir.join("config.rs");
    let unread_path = src_dir.join("unread.rs");

    let auth_text = "\u{feff}pub fn verify_token(token: &str) -> bool {\r\n    token == \"expected-secret-token\"\r\n}\r\n";
    let config_text =
        "pub const MAX_RETRIES: u32 = 3;\npub const DEFAULT_TIMEOUT_MS: u64 = 5000;\n";
    let unread_text = "pub fn hidden_helper_function() -> i32 { 42 }\n";

    let _ = fs::write(&auth_path, auth_text);
    let _ = fs::write(&config_path, config_text);
    let _ = fs::write(&unread_path, unread_text);

    // 2. PostToolUse Read + Grep hooks record canonical evidence
    let read_payload = json!({
        "session_id": "selftest-sess",
        "cwd": root.to_string_lossy(),
        "hook_event_name": "PostToolUse",
        "tool_name": "Read",
        "tool_input": {
            "file_path": auth_path.to_string_lossy(),
            "offset": 1,
            "limit": 100
        },
        "tool_response": {}
    })
    .to_string();
    let read_written = handle_post_read_fail_open(&read_payload, Some(root));

    let grep_payload = json!({
        "session_id": "selftest-sess",
        "cwd": root.to_string_lossy(),
        "hook_event_name": "PostToolUse",
        "tool_name": "Grep",
        "tool_input": { "pattern": "MAX_RETRIES", "output_mode": "content" },
        "tool_response": { "content": "src/config.rs:1:pub const MAX_RETRIES: u32 = 3;" }
    })
    .to_string();
    let grep_written = handle_post_read_fail_open(&grep_payload, Some(root));

    let ev_path = session_evidence_path(root, "selftest-sess");
    let loaded = load_session_evidence(&ev_path).unwrap_or_default();
    checks.push(SelftestCheck {
        name: "post_read_and_grep_evidence",
        passed: read_written == 1 && grep_written == 1 && loaded.records.len() == 2,
        detail: format!(
            "read_written={read_written}, grep_written={grep_written}, total_records={}",
            loaded.records.len()
        ),
    });

    // 3. Valid report passes via Stop hook and appends ledger entry
    let valid_stop = json!({
        "session_id": "selftest-sess",
        "cwd": root.to_string_lossy(),
        "last_assistant_message": "Found auth check at [[src/auth.rs#L1-L2 | \"pub fn verify_token(token: &str) -> bool { token == \\\"expected-secret-token\\\"\"]] and retry cap at [[src/config.rs#L1 | \"pub const MAX_RETRIES: u32 = 3;\"]].",
        "stop_hook_active": false
    })
    .to_string();
    let stop_ok = handle_stop_fail_open(
        &valid_stop,
        Some(root),
        StopHookOptions {
            observe_only: false,
            enforce_provenance: true,
            max_retries: 3,
        },
    );
    checks.push(SelftestCheck {
        name: "valid_report_stop_allow",
        passed: stop_ok == StopDecision::Allow,
        detail: format!("decision={stop_ok:?}"),
    });

    // 4. Forged quote + ellipsis + unread file caught; Stop hook blocks up to cap then releases
    let bad_stop = json!({
        "session_id": "selftest-sess",
        "cwd": root.to_string_lossy(),
        "last_assistant_message": "Forged [[src/auth.rs#L1-L2 | \"this text does not exist in auth.rs\"]] and unread [[src/unread.rs#L1 | \"pub fn hidden_helper_function() -> i32 { 42 }\"]]",
        "stop_hook_active": false
    })
    .to_string();
    let enforce_opts = StopHookOptions {
        observe_only: false,
        enforce_provenance: false,
        max_retries: 2,
    };
    let b1 = handle_stop_fail_open(&bad_stop, Some(root), enforce_opts);
    let b2 = handle_stop_fail_open(&bad_stop, Some(root), enforce_opts);
    let b3 = handle_stop_fail_open(&bad_stop, Some(root), enforce_opts);
    checks.push(SelftestCheck {
        name: "forged_citation_block_and_retry_cap",
        passed: matches!(b1, StopDecision::Block { .. })
            && matches!(b2, StopDecision::Block { .. })
            && b3 == StopDecision::Allow,
        detail: format!(
            "attempt1={:?}, attempt2={:?}, attempt3={:?}",
            matches!(b1, StopDecision::Block { .. }),
            matches!(b2, StopDecision::Block { .. }),
            b3 == StopDecision::Allow
        ),
    });

    // 5. SHA-256 mutation after read detected after Edit hook
    let _ = fs::write(
        &auth_path,
        "pub fn verify_token(_: &str) -> bool { false }\n",
    );
    let edit_payload = json!({
        "session_id": "selftest-sess",
        "cwd": root.to_string_lossy(),
        "tool_name": "Edit",
        "tool_input": { "file_path": auth_path.to_string_lossy() },
        "tool_response": {}
    })
    .to_string();
    let _ = handle_post_read_fail_open(&edit_payload, Some(root));
    let loaded_after_edit = load_session_evidence(&ev_path).unwrap_or_default();
    let sandbox = WorkspaceSandbox::new(root).expect("sandbox");
    let drift_verdict = CitationVerifier.verify_markdown(
        "[[src/auth.rs#L1 | \"pub fn verify_token(_: &str) -> bool { false }\"]]",
        &loaded_after_edit.records,
        &sandbox,
        VerifyPolicy::default(),
    );
    let drift_detected = drift_verdict
        .violations
        .iter()
        .any(|v| v.code == ViolationCode::SourceFileMutatedSinceRead);
    checks.push(SelftestCheck {
        name: "sha256_mutation_drift_detection",
        passed: !drift_verdict.passed() && drift_detected,
        detail: format!("drift_detected={drift_detected}"),
    });

    // 6. MCP verify_citations resolves latest session evidence & records `source=mcp`
    let mcp_ok = execute_verify_citations(
        root,
        "[[src/config.rs#L1 | \"pub const MAX_RETRIES: u32 = 3;\"]]",
        true,
    );
    let mcp_passed = mcp_ok
        .as_ref()
        .is_ok_and(|r| r.passed && r.session_evidence_used.as_deref() == Some("selftest-sess"));
    checks.push(SelftestCheck {
        name: "mcp_verify_citations_latest_evidence",
        passed: mcp_passed,
        detail: match mcp_ok {
            Ok(r) => format!("passed={}, session={:?}", r.passed, r.session_evidence_used),
            Err(e) => format!("error={e}"),
        },
    });

    // 7. Fail-open on corrupt hook JSON + ledger Attention audit
    let corrupt_post = handle_post_read_fail_open("{not-valid-json", Some(root));
    let corrupt_stop = handle_stop_fail_open("{not-valid-json", Some(root), enforce_opts);
    let audit = compute_audit(root, None).unwrap_or_default();
    let has_retry_cap = audit
        .attention_items
        .iter()
        .any(|i| i.code == AttentionCode::RetryCapReleased);
    let has_unread = audit
        .attention_items
        .iter()
        .any(|i| i.code == AttentionCode::CitedUnreadFile);
    let has_hook_err = audit
        .attention_items
        .iter()
        .any(|i| i.code == AttentionCode::HookInternalError);
    let suppressed_no_self_check = !audit
        .attention_items
        .iter()
        .any(|i| i.session == "selftest-sess" && i.code == AttentionCode::NoSelfCheck);
    checks.push(SelftestCheck {
        name: "fail_open_and_attention_audit",
        passed: corrupt_post == 0
            && corrupt_stop == StopDecision::Allow
            && has_retry_cap
            && has_unread
            && has_hook_err
            && suppressed_no_self_check,
        detail: format!(
            "entries={}, retry_cap={has_retry_cap}, unread={has_unread}, hook_err={has_hook_err}, mcp_suppressed_no_self_check={suppressed_no_self_check}",
            audit.entries_scanned
        ),
    });

    // 8. Install & Uninstall idempotency (`.claude/settings.json`, `.mcp.json`, `CLAUDE.md`)
    let install_opts = InstallOptions {
        mode: InstallMode::Enforce,
        bin_command: "citeguard".to_string(),
        install_mcp: true,
        update_claude_md: true,
        uninstall: false,
    };
    let i1 = apply_install(root, &install_opts).is_ok();
    let s1 = fs::read_to_string(root.join(".claude/settings.json")).unwrap_or_default();
    let m1 = fs::read_to_string(root.join(".mcp.json")).unwrap_or_default();
    let i2 = apply_install(root, &install_opts).is_ok();
    let s2 = fs::read_to_string(root.join(".claude/settings.json")).unwrap_or_default();
    let m2 = fs::read_to_string(root.join(".mcp.json")).unwrap_or_default();
    let u1 = apply_install(
        root,
        &InstallOptions {
            uninstall: true,
            ..install_opts
        },
    )
    .is_ok();
    let s3 = fs::read_to_string(root.join(".claude/settings.json")).unwrap_or_default();
    let m3 = fs::read_to_string(root.join(".mcp.json")).unwrap_or_default();
    checks.push(SelftestCheck {
        name: "install_uninstall_idempotency",
        passed: i1
            && i2
            && u1
            && s1 == s2
            && m1 == m2
            && m1.contains("\"citeguard\"")
            && !s3.contains("citeguard hook ")
            && !m3.contains("\"citeguard\""),
        detail: format!("hooks_idempotent={}, mcp_idempotent={}", s1 == s2, m1 == m2),
    });

    let all_ok = checks.iter().all(|c| c.passed);
    SelftestReport {
        verdict: if all_ok { "VERIFIED" } else { "FAILED" },
        checks,
    }
}
