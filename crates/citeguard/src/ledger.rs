use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::Utc;
use citeguard_core::{
    EvidenceKind, ValidationVerdict, ViolationCode, load_session_evidence, sanitize_session_id,
    session_evidence_path,
};
use serde::{Deserialize, Serialize};

const LEDGER_HEADER: &str = "ts\tsession\tsource\ttotal\tpassed\tcodes\toutcome\tretry\n";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub ts: String,
    pub session: String,
    pub source: String,
    pub total: usize,
    pub passed: usize,
    pub codes: Vec<String>,
    pub outcome: String,
    pub retry: u32,
}

impl LedgerEntry {
    #[must_use]
    pub fn from_verdict(
        session: String,
        source: &str,
        verdict: &ValidationVerdict,
        outcome: &str,
        retry: u32,
    ) -> Self {
        Self {
            ts: Utc::now().to_rfc3339(),
            session,
            source: source.to_string(),
            total: verdict.total_citations + verdict.malformed_citations,
            passed: verdict.passed_citations,
            codes: collect_violation_codes(verdict),
            outcome: outcome.to_string(),
            retry,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AttentionCode {
    RetryCapReleased,
    CitedUnreadFile,
    SelfMutatedAfterRead,
    NoSelfCheck,
    HookInternalError,
}

impl AttentionCode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RetryCapReleased => "RETRY_CAP_RELEASED",
            Self::CitedUnreadFile => "CITED_UNREAD_FILE",
            Self::SelfMutatedAfterRead => "SELF_MUTATED_AFTER_READ",
            Self::NoSelfCheck => "NO_SELF_CHECK",
            Self::HookInternalError => "HOOK_INTERNAL_ERROR",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttentionItem {
    pub session: String,
    pub code: AttentionCode,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditReport {
    pub entries_scanned: usize,
    pub sessions_scanned: usize,
    pub attention_items: Vec<AttentionItem>,
}

#[must_use]
pub fn ledger_path(root: &Path) -> PathBuf {
    root.join(".citeguard").join("decisions.tsv")
}

#[must_use]
pub fn collect_violation_codes(verdict: &ValidationVerdict) -> Vec<String> {
    let mut set = BTreeSet::new();
    for v in &verdict.violations {
        set.insert(v.code.as_str().to_string());
    }
    set.into_iter().collect()
}

pub fn append_ledger_entry(root: &Path, entry: &LedgerEntry) -> Result<(), String> {
    let path = ledger_path(root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create ledger dir '{}': {e}", parent.display()))?;
    }
    let needs_header = !path.exists() || fs::metadata(&path).map(|m| m.len() == 0).unwrap_or(true);

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("open ledger '{}': {e}", path.display()))?;

    if needs_header {
        file.write_all(LEDGER_HEADER.as_bytes())
            .map_err(|e| format!("write ledger header: {e}"))?;
    }

    let codes_col = if entry.codes.is_empty() {
        "-".to_string()
    } else {
        entry.codes.join(",")
    };
    let clean = |s: &str| s.replace(['\t', '\r', '\n'], " ");
    let line = format!(
        "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
        clean(&entry.ts),
        clean(&entry.session),
        clean(&entry.source),
        entry.total,
        entry.passed,
        clean(&codes_col),
        clean(&entry.outcome),
        entry.retry
    );
    file.write_all(line.as_bytes())
        .map_err(|e| format!("write ledger row: {e}"))?;
    Ok(())
}

pub fn read_ledger_entries(root: &Path) -> Result<Vec<LedgerEntry>, String> {
    let path = ledger_path(root);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let raw =
        fs::read_to_string(&path).map_err(|e| format!("read ledger '{}': {e}", path.display()))?;
    let mut entries = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || (idx == 0 && trimmed.starts_with("ts\t")) {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 8 {
            continue;
        }
        let codes = if cols[5] == "-" || cols[5].is_empty() {
            Vec::new()
        } else {
            cols[5].split(',').map(ToString::to_string).collect()
        };
        entries.push(LedgerEntry {
            ts: cols[0].to_string(),
            session: cols[1].to_string(),
            source: cols[2].to_string(),
            total: cols[3].parse().unwrap_or(0),
            passed: cols[4].parse().unwrap_or(0),
            codes,
            outcome: cols[6].to_string(),
            retry: cols[7].parse().unwrap_or(0),
        });
    }
    Ok(entries)
}

pub fn compute_audit(root: &Path, session_filter: Option<&str>) -> Result<AuditReport, String> {
    let all_entries = read_ledger_entries(root)?;
    let filter_safe = session_filter.map(sanitize_session_id);

    let mut by_session: BTreeMap<String, Vec<&LedgerEntry>> = BTreeMap::new();
    for entry in &all_entries {
        if let Some(ref wanted) = filter_safe
            && sanitize_session_id(&entry.session) != *wanted
            && entry.session != session_filter.unwrap_or_default()
        {
            continue;
        }
        by_session
            .entry(entry.session.clone())
            .or_default()
            .push(entry);
    }

    let mut attention_items = Vec::new();
    let mut entries_scanned = 0usize;

    for (session, rows) in &by_session {
        entries_scanned += rows.len();

        let mut saw_mcp = false;
        let mut saw_citations = false;
        let mut saw_release = false;
        let mut saw_unread = false;
        let mut saw_mutated = false;
        let mut saw_hook_err = false;

        for row in rows {
            if row.source == "mcp" {
                saw_mcp = true;
            }
            if row.total > 0 {
                saw_citations = true;
            }
            if row.outcome == "release" {
                saw_release = true;
            }
            for code in &row.codes {
                if code == ViolationCode::UnreadFile.as_str() {
                    saw_unread = true;
                }
                if code == ViolationCode::SourceFileMutatedSinceRead.as_str() {
                    saw_mutated = true;
                }
                if code == AttentionCode::HookInternalError.as_str() {
                    saw_hook_err = true;
                }
            }
        }

        if saw_release {
            attention_items.push(AttentionItem {
                session: session.clone(),
                code: AttentionCode::RetryCapReleased,
                message: format!(
                    "Session '{session}' hit the stop-hook retry cap and was released with unresolved citation errors."
                ),
            });
        }
        if saw_unread {
            attention_items.push(AttentionItem {
                session: session.clone(),
                code: AttentionCode::CitedUnreadFile,
                message: format!(
                    "Session '{session}' cited at least one file never observed via Read/Grep."
                ),
            });
        }
        if saw_mutated {
            let self_edited = session_has_self_mutation(root, session);
            let detail = if self_edited {
                "file was edited in the same session after read"
            } else {
                "file SHA-256 drifted on disk after read"
            };
            attention_items.push(AttentionItem {
                session: session.clone(),
                code: AttentionCode::SelfMutatedAfterRead,
                message: format!("Session '{session}' had SHA-256 drift ({detail})."),
            });
        }
        if saw_citations && !saw_mcp {
            attention_items.push(AttentionItem {
                session: session.clone(),
                code: AttentionCode::NoSelfCheck,
                message: format!(
                    "Session '{session}' emitted citations without ever calling MCP verify_citations."
                ),
            });
        }
        if saw_hook_err {
            attention_items.push(AttentionItem {
                session: session.clone(),
                code: AttentionCode::HookInternalError,
                message: format!(
                    "Session '{session}' encountered an internal hook error and failed open."
                ),
            });
        }
    }

    Ok(AuditReport {
        entries_scanned,
        sessions_scanned: by_session.len(),
        attention_items,
    })
}

fn session_has_self_mutation(root: &Path, session_id: &str) -> bool {
    let ev_path = session_evidence_path(root, session_id);
    let Ok(loaded) = load_session_evidence(&ev_path) else {
        return false;
    };
    let mut read_files = BTreeSet::new();
    for rec in &loaded.records {
        match rec.kind {
            EvidenceKind::Read => {
                read_files.insert(rec.source_path.clone());
            }
            EvidenceKind::Mutate => {
                if read_files.contains(&rec.source_path) {
                    return true;
                }
            }
        }
    }
    false
}
