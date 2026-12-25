//! Best-effort active AI agent process attribution (safe, zero `unsafe`, graceful fallback).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::Utc;

use crate::models::DetectedAgent;

struct CandidateProc {
    pid: u32,
    name: &'static str,
    kind: &'static str,
    args: String,
}

/// Match a process command/args pair against known AI coding agents.
#[must_use]
pub fn classify_agent_process(comm: &str, args: &str) -> Option<(&'static str, &'static str)> {
    let lower_comm = comm.to_ascii_lowercase();
    let lower_args = args.to_ascii_lowercase();

    // Ignore our own desktop app or ps/lsof helper commands
    if lower_comm.contains("ratm-desktop")
        || lower_args.contains("ratm-desktop")
        || lower_comm == "ps"
        || lower_comm == "lsof"
    {
        return None;
    }

    if lower_args.contains("@anthropic-ai/claude-code")
        || lower_comm == "claude"
        || lower_comm.ends_with("/claude")
        || has_cli_token(&lower_args, "claude")
    {
        return Some(("Claude Code", "claude_code"));
    }
    if lower_args.contains("@openai/codex")
        || lower_comm == "codex"
        || lower_comm.ends_with("/codex")
        || has_cli_token(&lower_args, "codex")
    {
        return Some(("OpenAI Codex", "codex"));
    }
    if lower_args.contains("cursor.app") || lower_comm.contains("cursor") {
        return Some(("Cursor", "cursor"));
    }
    if lower_args.contains("windsurf.app") || lower_comm.contains("windsurf") {
        return Some(("Windsurf", "windsurf"));
    }
    if lower_args.contains("aider") || lower_comm == "aider" {
        return Some(("Aider", "aider"));
    }
    if lower_args.contains("opencode") || lower_comm == "opencode" {
        return Some(("OpenCode", "opencode"));
    }
    if lower_args.contains("gemini-cli")
        || lower_args.contains("@google/gemini-cli")
        || lower_comm == "gemini"
        || has_cli_token(&lower_args, "gemini")
    {
        return Some(("Gemini CLI", "gemini_cli"));
    }
    if lower_args.contains("antigravity") || lower_comm.contains("antigravity") {
        return Some(("Antigravity", "antigravity"));
    }
    if lower_args.contains("cline") || lower_args.contains("roo-code") {
        return Some(("Cline / Roo", "cline"));
    }
    if lower_comm == "ratm" || lower_comm.ends_with("/ratm") {
        return Some(("RATM CLI", "ratm_cli"));
    }

    None
}

fn has_cli_token(lower_args: &str, binary: &str) -> bool {
    lower_args.split_whitespace().take(3).any(|tok| {
        let base = tok.rsplit('/').next().unwrap_or(tok);
        base == binary
    })
}

/// Parse `lsof -a -p <pids> -d cwd -Fn` output into a `pid -> cwd` map.
#[must_use]
pub fn parse_lsof_cwd_output(stdout: &str) -> HashMap<u32, PathBuf> {
    let mut map = HashMap::new();
    let mut current_pid: Option<u32> = None;
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix('p') {
            current_pid = rest.trim().parse::<u32>().ok();
        } else if let Some(rest) = line.strip_prefix('n')
            && let Some(pid) = current_pid
        {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                map.insert(pid, PathBuf::from(trimmed));
            }
        }
    }
    map
}

/// Detect known AI agent processes currently operating inside (or referencing) `watched_root`.
///
/// Designed to run on a blocking thread pool; fails gracefully with an empty Vec on unsupported
/// platforms or restricted sandboxes.
#[must_use]
pub fn detect_active_agents(watched_root: &Path) -> Vec<DetectedAgent> {
    let my_pid = std::process::id();
    let canon_root = watched_root
        .canonicalize()
        .unwrap_or_else(|_| watched_root.to_path_buf());
    let root_str = canon_root.to_string_lossy().to_string();
    let root_name = canon_root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let Ok(ps_out) = Command::new("ps")
        .args(["-eo", "pid=,comm=,args="])
        .output()
    else {
        return Vec::new();
    };
    if !ps_out.status.success() {
        return Vec::new();
    }

    let stdout = String::from_utf8_lossy(&ps_out.stdout);
    let mut candidates = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(3, char::is_whitespace);
        let Some(pid_str) = parts.next() else {
            continue;
        };
        let Ok(pid) = pid_str.trim().parse::<u32>() else {
            continue;
        };
        if pid == my_pid {
            continue;
        }
        let rest = parts.next().unwrap_or("").trim_start().to_string();
        let tail = parts.next().unwrap_or("").trim();
        let (comm, args) = if tail.is_empty() {
            (rest.as_str(), rest.as_str())
        } else {
            (rest.as_str(), tail)
        };

        if let Some((name, kind)) = classify_agent_process(comm, args) {
            candidates.push(CandidateProc {
                pid,
                name,
                kind,
                args: args.to_string(),
            });
        }
    }

    if candidates.is_empty() {
        return Vec::new();
    }

    // Targeted `lsof` ONLY on candidate agent PIDs (fast ~10ms, zero full-system scan).
    let pid_csv = candidates
        .iter()
        .take(32)
        .map(|c| c.pid.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let cwd_map = Command::new("lsof")
        .args(["-a", "-p", &pid_csv, "-d", "cwd", "-Fn"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| parse_lsof_cwd_output(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default();

    let now = Utc::now();
    let mut detected: Vec<DetectedAgent> = Vec::new();
    let mut seen_kinds: HashMap<String, usize> = HashMap::new();

    for cand in candidates {
        let cwd = cwd_map.get(&cand.pid).cloned();
        let cwd_canon = cwd
            .as_ref()
            .map(|p| p.canonicalize().unwrap_or_else(|_| p.clone()));

        let cwd_matches = cwd_canon.as_ref().is_some_and(|c| {
            c.starts_with(&canon_root) || (canon_root.starts_with(c) && c.components().count() > 2)
        });
        let args_match_exact = cand.args.contains(&root_str);
        let args_match_name = !root_name.is_empty()
            && root_name.len() >= 4
            && cand.args.to_ascii_lowercase().contains(&root_name);

        let confidence = if cwd_matches || args_match_exact {
            "high"
        } else if args_match_name {
            "medium"
        } else {
            continue;
        };

        // Deduplicate helper child processes of the same IDE/agent (e.g. Cursor Helper x8)
        let dedup_key = format!("{}:{confidence}", cand.kind);
        if let Some(&idx) = seen_kinds.get(&dedup_key) {
            if confidence == "high" && detected[idx].cwd.is_none() && cwd.is_some() {
                detected[idx].cwd = cwd.map(|p| p.to_string_lossy().into_owned());
            }
            continue;
        }
        seen_kinds.insert(dedup_key, detected.len());

        let preview: String = cand.args.chars().take(120).collect();
        detected.push(DetectedAgent {
            pid: cand.pid,
            name: cand.name.to_string(),
            kind: cand.kind.to_string(),
            confidence: confidence.to_string(),
            cwd: cwd.map(|p| p.to_string_lossy().into_owned()),
            args_preview: preview,
            last_seen: now,
        });
    }

    detected.sort_by(|a, b| {
        let rank = |c: &str| if c == "high" { 0 } else { 1 };
        rank(&a.confidence)
            .cmp(&rank(&b.confidence))
            .then_with(|| a.name.cmp(&b.name))
    });
    detected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_known_coding_agents() {
        assert_eq!(
            classify_agent_process("node", "node /usr/local/bin/claude --model sonnet"),
            Some(("Claude Code", "claude_code"))
        );
        assert_eq!(
            classify_agent_process("codex", "/opt/homebrew/bin/codex exec"),
            Some(("OpenAI Codex", "codex"))
        );
        assert_eq!(
            classify_agent_process("python3", "python3 -m aider --watch"),
            Some(("Aider", "aider"))
        );
        assert_eq!(
            classify_agent_process("Cursor", "/Applications/Cursor.app/Contents/MacOS/Cursor"),
            Some(("Cursor", "cursor"))
        );
        assert_eq!(classify_agent_process("ratm-desktop", "ratm-desktop"), None);
        assert_eq!(classify_agent_process("zsh", "-zsh"), None);
    }

    #[test]
    fn parses_lsof_machine_output() {
        let sample = "p1234\nfcwd\nn/Users/seth/project\np5678\nfcwd\nn/tmp/other\n";
        let map = parse_lsof_cwd_output(sample);
        assert_eq!(map.get(&1234), Some(&PathBuf::from("/Users/seth/project")));
        assert_eq!(map.get(&5678), Some(&PathBuf::from("/tmp/other")));
    }
}
