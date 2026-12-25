//! Layer-3 External Agent Hook protocol adapter (Canonical JSON + Claude Code raw stdin JSON).

use serde_json::Value;

use crate::models::WatchEventKind;

/// Normalized external agent activity event before resolving against the active watched root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedHookActivity {
    pub agent_name: String,
    pub kind: WatchEventKind,
    pub file_path: Option<String>,
    pub start_line: i64,
    pub end_line: i64,
    pub tool_name: Option<String>,
    pub summary: String,
    pub query: Option<String>,
}

/// Parse either canonical RATM watch activity JSON or raw Claude Code hook JSON.
pub fn parse_hook_payload(raw: &Value) -> Result<NormalizedHookActivity, String> {
    let Some(obj) = raw.as_object() else {
        return Err("Hook payload must be a JSON object".to_string());
    };

    // Detect Claude Code raw hook payload (`tool_name` + `tool_input` / `hook_event_name`)
    if obj.contains_key("tool_input") || obj.contains_key("hook_event_name") {
        return parse_claude_code_hook(obj);
    }

    let agent_name = str_field(obj, &["agent_name", "agent", "source"])
        .unwrap_or_else(|| "External Agent".to_string());
    let tool_name = str_field(obj, &["tool_name", "tool"]);
    let raw_action = str_field(obj, &["action", "kind", "event"]).unwrap_or_default();

    let kind = classify_action(if raw_action.is_empty() {
        tool_name.as_deref().unwrap_or("tool")
    } else {
        &raw_action
    });

    let file_path = str_field(obj, &["file_path", "path", "rel_path", "target"]);
    let start_line = i64_field(obj, &["start_line", "line", "offset"])
        .unwrap_or(1)
        .max(1);
    let end_line = i64_field(obj, &["end_line"])
        .or_else(|| i64_field(obj, &["limit"]).map(|lim| start_line.saturating_add(lim.max(1) - 1)))
        .unwrap_or(start_line)
        .max(start_line);
    let query = str_field(obj, &["query", "pattern", "command"]);
    let summary = str_field(obj, &["summary", "message"]).unwrap_or_else(|| {
        default_summary(
            &agent_name,
            kind,
            tool_name.as_deref(),
            file_path.as_deref(),
            query.as_deref(),
        )
    });

    Ok(NormalizedHookActivity {
        agent_name,
        kind,
        file_path,
        start_line,
        end_line,
        tool_name,
        summary,
        query,
    })
}

fn parse_claude_code_hook(
    obj: &serde_json::Map<String, Value>,
) -> Result<NormalizedHookActivity, String> {
    let agent_name = str_field(obj, &["agent_name"]).unwrap_or_else(|| "Claude Code".to_string());
    let tool_name = str_field(obj, &["tool_name"]).unwrap_or_else(|| "Tool".to_string());
    let hook_phase = str_field(obj, &["hook_event_name"]).unwrap_or_default();
    let input = obj.get("tool_input").and_then(Value::as_object);

    let kind = classify_action(&tool_name);
    let file_path = input.and_then(|m| {
        str_field(
            m,
            &["file_path", "path", "notebook_path", "target_file", "file"],
        )
    });

    let offset = input
        .and_then(|m| i64_field(m, &["offset", "start_line", "line"]))
        .unwrap_or(1)
        .max(1);
    let limit = input.and_then(|m| i64_field(m, &["limit"]));
    let end_line = input
        .and_then(|m| i64_field(m, &["end_line"]))
        .or_else(|| limit.map(|l| offset.saturating_add(l.max(1) - 1)))
        .unwrap_or_else(|| {
            if kind == WatchEventKind::Read {
                offset + 79
            } else {
                offset
            }
        })
        .max(offset);

    let query = input.and_then(|m| str_field(m, &["pattern", "glob", "command", "query"]));
    let phase_prefix = match hook_phase.as_str() {
        "PreToolUse" => "准备执行",
        "PostToolUse" => "已完成",
        _ => "正在执行",
    };

    let summary = match (&file_path, &query) {
        (Some(fp), Some(q)) => format!("{phase_prefix} {tool_name} ({fp}) · {q}"),
        (Some(fp), None) => format!("{phase_prefix} {tool_name} · {fp}"),
        (None, Some(q)) => format!("{phase_prefix} {tool_name} · {q}"),
        (None, None) => format!("{phase_prefix} {tool_name}"),
    };

    Ok(NormalizedHookActivity {
        agent_name,
        kind,
        file_path,
        start_line: offset,
        end_line,
        tool_name: Some(tool_name),
        summary,
        query,
    })
}

fn classify_action(raw: &str) -> WatchEventKind {
    match raw.trim().to_ascii_lowercase().as_str() {
        "read" | "read_file" | "view_file" | "view" | "inspect" => WatchEventKind::Read,
        "search" | "grep" | "search_files" | "grep_search" | "find" => WatchEventKind::Search,
        "list" | "glob" | "list_dir" | "find_by_name" | "ls" => WatchEventKind::List,
        "create" | "new_file" | "write_to_file" => WatchEventKind::Create,
        "delete" | "remove" | "rm" => WatchEventKind::Delete,
        "edit" | "write" | "modify" | "multiedit" | "notebookedit" | "replace_file_content" => {
            WatchEventKind::Modify
        }
        _ => WatchEventKind::Tool,
    }
}

fn default_summary(
    agent: &str,
    kind: WatchEventKind,
    tool: Option<&str>,
    file: Option<&str>,
    query: Option<&str>,
) -> String {
    let verb = tool.unwrap_or(kind.as_str());
    match (file, query) {
        (Some(f), Some(q)) => format!("{agent} · {verb} {f} ({q})"),
        (Some(f), None) => format!("{agent} · {verb} {f}"),
        (None, Some(q)) => format!("{agent} · {verb} {q}"),
        (None, None) => format!("{agent} · {verb}"),
    }
}

fn str_field(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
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

fn i64_field(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<i64> {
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_canonical_and_claude_code_hooks() {
        let canonical = json!({
            "agent_name": "Cursor",
            "action": "read",
            "file_path": "src/main.rs",
            "start_line": 40,
            "end_line": 95,
            "summary": "Inspecting main loop"
        });
        let parsed = parse_hook_payload(&canonical).unwrap();
        assert_eq!(parsed.agent_name, "Cursor");
        assert_eq!(parsed.kind, WatchEventKind::Read);
        assert_eq!(parsed.file_path.as_deref(), Some("src/main.rs"));
        assert_eq!(parsed.start_line, 40);
        assert_eq!(parsed.end_line, 95);

        let claude = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Read",
            "tool_input": {
                "file_path": "/tmp/demo/crates/ratm-api/src/lib.rs",
                "offset": 120,
                "limit": 45
            }
        });
        let parsed_cc = parse_hook_payload(&claude).unwrap();
        assert_eq!(parsed_cc.agent_name, "Claude Code");
        assert_eq!(parsed_cc.kind, WatchEventKind::Read);
        assert_eq!(parsed_cc.start_line, 120);
        assert_eq!(parsed_cc.end_line, 164);
    }
}
