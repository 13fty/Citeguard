//! PostToolUse hook handler recording Read/Grep evidence and Edit/Write mutations.
//!
//! Strictly fail-open: internal errors or panics are recorded into the ledger as
//! `HOOK_INTERNAL_ERROR` and exit cleanly without blocking Claude Code.

use std::collections::BTreeMap;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use chrono::Utc;
use citeguard_core::{
    EvidenceKind, EvidenceRecord, WorkspaceSandbox, append_evidence, coalesce_intervals,
    session_evidence_path, sha256_hex, split_lines,
};
use serde_json::Value;

use crate::hook::payload::{PostToolUsePayload, extract_grep_hits, i64_field, str_field};
use crate::ledger::{LedgerEntry, append_ledger_entry};

const DEFAULT_READ_LIMIT: i64 = 2000;

/// Run `hook post-read` fail-open over raw JSON input.
/// Returns `Ok(records_written)` on normal handling, or records `HOOK_INTERNAL_ERROR`
/// best-effort and still allows the caller to exit 0.
pub fn handle_post_read_fail_open(raw_stdin: &str, root_override: Option<&Path>) -> usize {
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        process_post_read(raw_stdin, root_override)
    }));

    match outcome {
        Ok(Ok(count)) => count,
        Ok(Err(err_msg)) => {
            record_hook_internal_error(root_override, raw_stdin, &err_msg);
            0
        }
        Err(_) => {
            record_hook_internal_error(root_override, raw_stdin, "panic in post-read hook");
            0
        }
    }
}

fn process_post_read(raw_stdin: &str, root_override: Option<&Path>) -> Result<usize, String> {
    let payload: PostToolUsePayload =
        serde_json::from_str(raw_stdin).map_err(|e| format!("invalid PostToolUse JSON: {e}"))?;

    let root = resolve_project_root(root_override, payload.cwd.as_deref())?;
    let sandbox = WorkspaceSandbox::new(&root).map_err(|e| e.to_string())?;
    let session_id = if payload.session_id.trim().is_empty() {
        "default".to_string()
    } else {
        payload.session_id.clone()
    };

    let tool_lower = payload.tool_name.trim().to_ascii_lowercase();
    let now = Utc::now().to_rfc3339();
    let mut records = Vec::new();

    match tool_lower.as_str() {
        "read" | "read_file" | "view_file" => {
            if let Some(rec) = build_read_record(&payload, &sandbox, &now)? {
                records.push(rec);
            }
        }
        "grep" | "search_files" | "grep_search" => {
            records.extend(build_grep_records(&payload, &sandbox, &now));
        }
        "edit" | "write" | "multiedit" | "notebookedit" => {
            if let Some(rec) = build_mutate_record(&payload, &sandbox, &now) {
                records.push(rec);
            }
        }
        _ => return Ok(0),
    }

    if records.is_empty() {
        return Ok(0);
    }

    let ev_path = session_evidence_path(sandbox.root(), &session_id);
    append_evidence(&ev_path, &records).map_err(|e| e.to_string())?;
    Ok(records.len())
}

fn build_read_record(
    payload: &PostToolUsePayload,
    sandbox: &WorkspaceSandbox,
    ts: &str,
) -> Result<Option<EvidenceRecord>, String> {
    let input_obj = payload.tool_input.as_object();
    let resp_file = payload
        .tool_response
        .as_object()
        .and_then(|o| o.get("file"))
        .and_then(Value::as_object);

    let raw_path = resp_file
        .and_then(|f| str_field(f, &["filePath", "file_path", "path"]))
        .or_else(|| input_obj.and_then(|m| str_field(m, &["file_path", "path", "target_file"])));

    let Some(raw_path) = raw_path else {
        return Ok(None);
    };

    // Files outside the workspace (e.g. ~/.claude/..., /tmp/...) are ignored rather than failing.
    let Ok((abs_path, rel_posix)) = sandbox.resolve_hook_path(&raw_path) else {
        return Ok(None);
    };
    if !abs_path.is_file() {
        return Ok(None);
    }

    let raw_bytes =
        fs::read(&abs_path).map_err(|e| format!("read '{}': {e}", abs_path.display()))?;
    let sha = sha256_hex(&raw_bytes);
    let line_count = split_lines(&String::from_utf8_lossy(&raw_bytes)).len() as i64;
    if line_count == 0 {
        return Ok(None);
    }

    // Prefer exact returned slice metadata from tool_response.file if available.
    let (start_line, end_line) = if let Some(rf) = resp_file
        && let Some(start) = i64_field(rf, &["startLine", "start_line"])
        && let Some(num_lines) = i64_field(rf, &["numLines", "num_lines"])
    {
        let s = start.max(1).min(line_count);
        let e = s.saturating_add(num_lines.max(1) - 1).min(line_count);
        (s, e)
    } else {
        let offset = input_obj
            .and_then(|m| i64_field(m, &["offset", "start_line"]))
            .unwrap_or(1)
            .max(1);
        let limit = input_obj
            .and_then(|m| i64_field(m, &["limit"]))
            .unwrap_or(DEFAULT_READ_LIMIT)
            .max(1);
        let s = offset.min(line_count);
        let e = s.saturating_add(limit - 1).min(line_count);
        (s, e)
    };

    Ok(Some(EvidenceRecord {
        ts: ts.to_string(),
        tool: payload.tool_name.clone(),
        kind: EvidenceKind::Read,
        source_path: rel_posix,
        start_line,
        end_line,
        file_sha256: sha,
    }))
}

fn build_grep_records(
    payload: &PostToolUsePayload,
    sandbox: &WorkspaceSandbox,
    ts: &str,
) -> Vec<EvidenceRecord> {
    let hits = extract_grep_hits(&payload.tool_input, &payload.tool_response);
    if hits.is_empty() {
        return Vec::new();
    }

    let search_dir = payload
        .tool_input
        .as_object()
        .and_then(|m| str_field(m, &["path", "dir"]))
        .and_then(|raw_dir| sandbox.resolve_hook_path(&raw_dir).ok())
        .filter(|(abs, _)| abs.is_dir())
        .map(|(abs, _)| abs);

    let mut lines_by_rel: BTreeMap<String, (PathBuf, Vec<(i64, i64)>)> = BTreeMap::new();
    for (raw_path, line_no) in hits {
        let resolved = sandbox.resolve_hook_path(&raw_path).ok().or_else(|| {
            let base = search_dir.as_ref()?;
            let joined = base.join(&raw_path);
            sandbox.resolve_hook_path(&joined.to_string_lossy()).ok()
        });
        let Some((abs_path, rel_posix)) = resolved else {
            continue;
        };
        if !abs_path.is_file() {
            continue;
        }
        lines_by_rel
            .entry(rel_posix)
            .or_insert_with(|| (abs_path, Vec::new()))
            .1
            .push((line_no, line_no));
    }

    let mut records = Vec::new();
    for (rel_posix, (abs_path, spans)) in lines_by_rel {
        let Ok(raw_bytes) = fs::read(&abs_path) else {
            continue;
        };
        let sha = sha256_hex(&raw_bytes);
        let line_count = split_lines(&String::from_utf8_lossy(&raw_bytes)).len() as i64;
        if line_count == 0 {
            continue;
        }
        for (s, e) in coalesce_intervals(&spans) {
            let clamped_s = s.max(1).min(line_count);
            let clamped_e = e.max(clamped_s).min(line_count);
            records.push(EvidenceRecord {
                ts: ts.to_string(),
                tool: payload.tool_name.clone(),
                kind: EvidenceKind::Read,
                source_path: rel_posix.clone(),
                start_line: clamped_s,
                end_line: clamped_e,
                file_sha256: sha.clone(),
            });
        }
    }
    records
}

fn build_mutate_record(
    payload: &PostToolUsePayload,
    sandbox: &WorkspaceSandbox,
    ts: &str,
) -> Option<EvidenceRecord> {
    let raw_path = payload
        .tool_input
        .as_object()
        .and_then(|m| str_field(m, &["file_path", "path", "notebook_path", "target_file"]))?;
    let (abs_path, rel_posix) = sandbox.resolve_hook_path(&raw_path).ok()?;
    let sha = fs::read(&abs_path)
        .map(|b| sha256_hex(&b))
        .unwrap_or_default();
    Some(EvidenceRecord {
        ts: ts.to_string(),
        tool: payload.tool_name.clone(),
        kind: EvidenceKind::Mutate,
        source_path: rel_posix,
        start_line: 1,
        end_line: 1,
        file_sha256: sha,
    })
}

pub(crate) fn resolve_project_root(
    root_override: Option<&Path>,
    payload_cwd: Option<&str>,
) -> Result<PathBuf, String> {
    if let Some(r) = root_override {
        return Ok(r.to_path_buf());
    }
    if let Ok(env_dir) = std::env::var("CLAUDE_PROJECT_DIR")
        && !env_dir.trim().is_empty()
    {
        return Ok(PathBuf::from(env_dir));
    }
    if let Some(cwd) = payload_cwd
        && !cwd.trim().is_empty()
    {
        return Ok(PathBuf::from(cwd));
    }
    std::env::current_dir().map_err(|e| format!("resolve current dir: {e}"))
}

pub(crate) fn record_hook_internal_error(
    root_override: Option<&Path>,
    raw_stdin: &str,
    _reason: &str,
) {
    let session = serde_json::from_str::<Value>(raw_stdin)
        .ok()
        .and_then(|v| {
            v.get("session_id")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| "unknown".to_string());
    let cwd = serde_json::from_str::<Value>(raw_stdin).ok().and_then(|v| {
        v.get("cwd")
            .and_then(Value::as_str)
            .map(ToString::to_string)
    });

    if let Ok(root) = resolve_project_root(root_override, cwd.as_deref()) {
        let entry = LedgerEntry {
            ts: Utc::now().to_rfc3339(),
            session,
            source: "hook".to_string(),
            total: 0,
            passed: 0,
            codes: vec!["HOOK_INTERNAL_ERROR".to_string()],
            outcome: "warn".to_string(),
            retry: 0,
        };
        let _ = append_ledger_entry(&root, &entry);
    }
}
