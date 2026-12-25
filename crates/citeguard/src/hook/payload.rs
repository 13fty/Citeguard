//! Claude Code hook payload parsers and JSONL transcript extraction.

use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use serde::Deserialize;
use serde_json::Value;

/// Raw Claude Code `PostToolUse` hook payload received on stdin.
#[derive(Debug, Clone, Deserialize)]
pub struct PostToolUsePayload {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub tool_name: String,
    #[serde(default)]
    pub tool_input: Value,
    #[serde(default)]
    pub tool_response: Value,
}

/// Raw Claude Code `Stop` hook payload received on stdin.
#[derive(Debug, Clone, Deserialize)]
pub struct StopPayload {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub transcript_path: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub last_assistant_message: Option<String>,
    #[serde(default)]
    pub stop_hook_active: bool,
}

/// Extracted assistant output and turn key from a Claude Code session transcript.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TranscriptSnapshot {
    pub last_assistant_text: Option<String>,
    pub turn_key: String,
}

/// Extract the latest assistant text message and the active user turn key from a
/// Claude Code JSONL transcript file.
pub fn read_transcript_snapshot(transcript_path: &Path) -> Result<TranscriptSnapshot, String> {
    let raw = fs::read_to_string(transcript_path)
        .map_err(|e| format!("read transcript '{}': {e}", transcript_path.display()))?;
    Ok(parse_transcript_jsonl(&raw))
}

/// Parse Claude Code JSONL transcript text into the last assistant message text and turn key.
#[must_use]
pub fn parse_transcript_jsonl(jsonl: &str) -> TranscriptSnapshot {
    let mut last_assistant: Option<String> = None;
    let mut last_user_turn_id: Option<String> = None;
    let mut user_turn_counter = 0usize;

    for line in jsonl.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(obj) = val.as_object() else {
            continue;
        };

        // Ignore Claude Code meta/sidechain frames (including injected hook feedback frames)
        if obj.get("isMeta").and_then(Value::as_bool) == Some(true)
            || obj.get("isSidechain").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }

        let entry_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
        let msg = obj.get("message").and_then(Value::as_object);
        let role = msg
            .and_then(|m| m.get("role"))
            .and_then(Value::as_str)
            .unwrap_or(entry_type);

        let content_val = msg
            .and_then(|m| m.get("content"))
            .or_else(|| obj.get("content"));

        match role {
            "user" => {
                // Ignore synthetic tool_result user frames and citeguard stop-hook feedback frames
                // so retry counters remain anchored to the originating human prompt turn.
                if let Some(cv) = content_val
                    && is_human_prompt_content(cv)
                    && !is_citeguard_hook_feedback(cv)
                {
                    user_turn_counter += 1;
                    let uid = obj
                        .get("uuid")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                        .unwrap_or_else(|| format!("turn-{user_turn_counter}"));
                    last_user_turn_id = Some(uid);
                }
            }
            "assistant" => {
                if let Some(cv) = content_val {
                    let text = extract_text_from_content(cv);
                    if !text.trim().is_empty() {
                        last_assistant = Some(text);
                    }
                }
            }
            _ => {}
        }
    }

    TranscriptSnapshot {
        last_assistant_text: last_assistant,
        turn_key: last_user_turn_id.unwrap_or_else(|| "turn-0".to_string()),
    }
}

fn is_human_prompt_content(content: &Value) -> bool {
    match content {
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(items) => items.iter().any(|item| {
            item.get("type")
                .and_then(Value::as_str)
                .is_some_and(|t| t == "text")
                && item
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
        }),
        _ => false,
    }
}

fn is_citeguard_hook_feedback(content: &Value) -> bool {
    let text = extract_text_from_content(content);
    text.contains("Citation verification FAILED (citeguard")
}

fn extract_text_from_content(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            let mut parts = Vec::new();
            for item in items {
                if item.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(t) = item.get("text").and_then(Value::as_str)
                {
                    parts.push(t);
                }
            }
            parts.join("\n")
        }
        _ => String::new(),
    }
}

/// Extract a string field trying multiple candidate keys.
#[must_use]
pub fn str_field(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = obj.get(*k).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Extract an `i64` field trying multiple candidate keys (accepting JSON integer or numeric string).
#[must_use]
pub fn i64_field(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<i64> {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            if let Some(n) = v.as_i64() {
                return Some(n);
            }
            if let Some(s) = v.as_str()
                && let Ok(n) = s.trim().parse::<i64>()
            {
                return Some(n);
            }
        }
    }
    None
}

/// Parse Grep `tool_response` into `(raw_path, line_number)` hits.
/// Supports structured JSON `{matches: [{file, line}]}`, `{content: "path:line:..."}`,
/// array of text content blocks, or raw ripgrep-style text lines (`path:42:text`,
/// `path-42-text` including hyphenated filenames, or `42:text` when a single file was searched).
#[must_use]
pub fn extract_grep_hits(tool_input: &Value, tool_response: &Value) -> Vec<(String, i64)> {
    let mut hits = Vec::new();

    if let Some(obj) = tool_response.as_object() {
        // Structured `matches` array
        if let Some(arr) = obj.get("matches").and_then(Value::as_array) {
            for item in arr {
                if let Some(m) = item.as_object()
                    && let Some(file) = str_field(m, &["file", "file_path", "path"])
                    && let Some(line) = i64_field(m, &["line", "line_number", "lineNumber"])
                    && line >= 1
                {
                    hits.push((file, line));
                }
            }
            if !hits.is_empty() {
                return hits;
            }
        }

        // Claude Code `Grep` content response (`{"mode":"content","content":"..."}` or `{"stdout":"..."}`)
        if let Some(content) = str_field(obj, &["content", "stdout", "output", "text"]) {
            parse_grep_text(&content, tool_input, &mut hits);
            return hits;
        }
    }

    if let Some(arr) = tool_response.as_array() {
        let joined = extract_text_from_content(&Value::Array(arr.clone()));
        if !joined.is_empty() {
            parse_grep_text(&joined, tool_input, &mut hits);
            return hits;
        }
    }

    if let Some(s) = tool_response.as_str() {
        parse_grep_text(s, tool_input, &mut hits);
    }

    hits
}

fn grep_colon_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(.+?):(\d+):").expect("valid grep colon regex"))
}

fn grep_context_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Matches ripgrep context lines (`path-42-text`), allowing hyphens inside directory/file names
        // by matching the `-<digits>-` separator right after a non-empty path segment.
        Regex::new(r"^([^\s:]+?)-(\d+)-").expect("valid grep context regex")
    })
}

fn parse_grep_text(text: &str, tool_input: &Value, out: &mut Vec<(String, i64)>) {
    let default_target = tool_input
        .as_object()
        .and_then(|m| str_field(m, &["path", "file_path"]));

    for raw_line in text.lines() {
        let line = raw_line.trim_end();
        if line.is_empty() || line == "--" {
            continue;
        }

        // Case 1: `path:line:content`
        if let Some(cap) = grep_colon_re().captures(line)
            && let (Some(p), Some(n_m)) = (cap.get(1), cap.get(2))
            && !p.as_str().chars().all(|c| c.is_ascii_digit())
            && let Ok(line_no) = n_m.as_str().parse::<i64>()
            && line_no >= 1
        {
            out.push((p.as_str().to_string(), line_no));
            continue;
        }

        // Case 2: `path-line-content` (grep context lines, supporting hyphenated paths like `citeguard-core/src/lib.rs-11-code`)
        if let Some(cap) = grep_context_re().captures(line)
            && let (Some(p), Some(n_m)) = (cap.get(1), cap.get(2))
            && !p.as_str().chars().all(|c| c.is_ascii_digit())
            && let Ok(line_no) = n_m.as_str().parse::<i64>()
            && line_no >= 1
        {
            out.push((p.as_str().to_string(), line_no));
            continue;
        }

        // Case 3: single-file search output `42:content` or `42-content`
        if let Some(ref target) = default_target
            && let Some(line_no) = parse_leading_line_number(line)
        {
            out.push((target.clone(), line_no));
        }
    }
}

fn parse_leading_line_number(line: &str) -> Option<i64> {
    let idx = line.find([':', '-'])?;
    if idx == 0 {
        return None;
    }
    let num_str = &line[..idx];
    if !num_str.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let num: i64 = num_str.parse().ok()?;
    (num >= 1).then_some(num)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_transcript_jsonl_ignoring_tool_result_meta_and_hook_feedback() {
        let jsonl = r#"
{"type":"user","uuid":"u-1","message":{"role":"user","content":"Audit src/lib.rs"}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"src/lib.rs"}}]}}
{"type":"user","uuid":"u-tool","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"1->ok"}]}}
{"type":"user","uuid":"u-meta","isMeta":true,"message":{"role":"user","content":"synthetic meta"}}
{"type":"user","uuid":"u-hook","message":{"role":"user","content":"Citation verification FAILED (citeguard 3-layer deterministic verifier)."}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Final report with [[src/lib.rs#L1 | \"pub fn hello_world_example()\"]]"}]}}
"#;
        let snap = parse_transcript_jsonl(jsonl);
        assert_eq!(snap.turn_key, "u-1");
        assert!(
            snap.last_assistant_text
                .as_deref()
                .unwrap()
                .contains("Final report")
        );
    }

    #[test]
    fn extracts_grep_hits_from_structured_hyphenated_and_text_responses() {
        let structured = json!({
            "matches": [
                {"file": "src/a.rs", "line": 12, "content": "fn foo()"},
                {"file": "src/b.rs", "line": 30, "content": "fn bar()"}
            ]
        });
        assert_eq!(
            extract_grep_hits(&json!({}), &structured),
            vec![("src/a.rs".to_string(), 12), ("src/b.rs".to_string(), 30)]
        );

        let text_resp = json!({
            "mode": "content",
            "content": "crates/citeguard-core/src/a.rs:10:let x = 1;\ncrates/citeguard-core/src/a.rs-11-let y = 2;\n--\nsrc/b.rs:5:fn z()"
        });
        assert_eq!(
            extract_grep_hits(&json!({"output_mode": "content"}), &text_resp),
            vec![
                ("crates/citeguard-core/src/a.rs".to_string(), 10),
                ("crates/citeguard-core/src/a.rs".to_string(), 11),
                ("src/b.rs".to_string(), 5),
            ]
        );

        let single_file = json!({"content": "42:matched line"});
        assert_eq!(
            extract_grep_hits(&json!({"path": "src/single.rs"}), &single_file),
            vec![("src/single.rs".to_string(), 42)]
        );
    }
}
