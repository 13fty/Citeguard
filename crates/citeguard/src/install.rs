//! Idempotent installer/uninstaller for Claude Code hooks (`.claude/settings.json`),
//! MCP configuration (`.mcp.json`), and citation syntax instructions (`CLAUDE.md`).

use std::fs;
use std::path::Path;

use serde_json::{Map, Value, json};

const POST_TOOL_MATCHER: &str = "Read|Grep|Edit|Write|MultiEdit|NotebookEdit";
const CITEGUARD_CMD_MARKER: &str = "citeguard hook ";
const CLAUDE_MD_BEGIN: &str = "<!-- citeguard:begin -->";
const CLAUDE_MD_END: &str = "<!-- citeguard:end -->";
const MCP_SERVER_KEY: &str = "citeguard";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallMode {
    Observe,
    Enforce,
}

#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub mode: InstallMode,
    pub bin_command: String,
    pub install_mcp: bool,
    pub update_claude_md: bool,
    pub uninstall: bool,
}

/// Apply or remove citeguard hook configuration in `<root>/.claude/settings.json`,
/// optional MCP server registration in `<root>/.mcp.json`, and optional syntax
/// guidance in `<root>/CLAUDE.md`.
pub fn apply_install(root: &Path, opts: &InstallOptions) -> Result<Vec<String>, String> {
    let mut actions = Vec::new();
    let settings_path = root.join(".claude").join("settings.json");
    let mcp_path = root.join(".mcp.json");

    if opts.uninstall {
        if settings_path.is_file() {
            let mut doc = read_json_object(&settings_path)?;
            remove_citeguard_hooks(&mut doc);
            write_json_pretty(&settings_path, &doc)?;
            actions.push(format!(
                "Removed citeguard hooks from {}",
                settings_path.display()
            ));
        }
        if mcp_path.is_file() {
            let mut doc = read_json_object(&mcp_path)?;
            if remove_citeguard_mcp(&mut doc) {
                write_json_pretty(&mcp_path, &doc)?;
                actions.push(format!(
                    "Removed citeguard MCP server from {}",
                    mcp_path.display()
                ));
            }
        }
        if opts.update_claude_md {
            let claude_md = root.join("CLAUDE.md");
            if claude_md.is_file() && remove_claude_md_block(&claude_md)? {
                actions.push(format!(
                    "Removed citeguard section from {}",
                    claude_md.display()
                ));
            }
        }
        return Ok(actions);
    }

    if let Some(parent) = settings_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create '{}': {e}", parent.display()))?;
    }

    let mut doc = if settings_path.is_file() {
        read_json_object(&settings_path)?
    } else {
        Map::new()
    };

    // Strip any prior citeguard entries first so repeated installs are strictly idempotent
    remove_citeguard_hooks(&mut doc);

    let hooks_obj = doc
        .entry("hooks".to_string())
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| "`.claude/settings.json` field `hooks` must be a JSON object".to_string())?;

    let post_cmd = format!("{} hook post-read", opts.bin_command);
    push_hook_entry(
        hooks_obj,
        "PostToolUse",
        json!({
            "matcher": POST_TOOL_MATCHER,
            "hooks": [{
                "type": "command",
                "command": post_cmd
            }]
        }),
    )?;

    let stop_cmd = match opts.mode {
        InstallMode::Observe => format!("{} hook stop --observe-only", opts.bin_command),
        InstallMode::Enforce => format!("{} hook stop --enforce", opts.bin_command),
    };
    push_hook_entry(
        hooks_obj,
        "Stop",
        json!({
            "hooks": [{
                "type": "command",
                "command": stop_cmd
            }]
        }),
    )?;

    write_json_pretty(&settings_path, &doc)?;
    actions.push(format!(
        "Installed citeguard hooks ({:?}) into {}",
        opts.mode,
        settings_path.display()
    ));

    if opts.install_mcp {
        let mut mcp_doc = if mcp_path.is_file() {
            read_json_object(&mcp_path)?
        } else {
            Map::new()
        };
        let servers = mcp_doc
            .entry("mcpServers".to_string())
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .ok_or_else(|| "`.mcp.json` field `mcpServers` must be a JSON object".to_string())?;
        servers.insert(
            MCP_SERVER_KEY.to_string(),
            json!({
                "type": "stdio",
                "command": opts.bin_command,
                "args": ["mcp"]
            }),
        );
        write_json_pretty(&mcp_path, &mcp_doc)?;
        actions.push(format!(
            "Installed citeguard MCP server into {}",
            mcp_path.display()
        ));
    }

    if opts.update_claude_md {
        let claude_md = root.join("CLAUDE.md");
        upsert_claude_md_block(&claude_md)?;
        actions.push(format!(
            "Updated citation syntax block in {}",
            claude_md.display()
        ));
    }

    Ok(actions)
}

fn read_json_object(path: &Path) -> Result<Map<String, Value>, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("read '{}': {e}", path.display()))?;
    let val: Value =
        serde_json::from_str(&raw).map_err(|e| format!("parse '{}': {e}", path.display()))?;
    val.as_object()
        .cloned()
        .ok_or_else(|| format!("'{}' must contain a top-level JSON object", path.display()))
}

fn write_json_pretty(path: &Path, map: &Map<String, Value>) -> Result<(), String> {
    let serialized = serde_json::to_string_pretty(&Value::Object(map.clone()))
        .map_err(|e| format!("serialize JSON: {e}"))?;
    fs::write(path, format!("{serialized}\n"))
        .map_err(|e| format!("write '{}': {e}", path.display()))
}

fn push_hook_entry(
    hooks_obj: &mut Map<String, Value>,
    event_name: &str,
    entry: Value,
) -> Result<(), String> {
    let arr = hooks_obj
        .entry(event_name.to_string())
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| format!("hooks.{event_name} must be a JSON array"))?;
    arr.push(entry);
    Ok(())
}

fn remove_citeguard_hooks(doc: &mut Map<String, Value>) {
    let Some(hooks_obj) = doc.get_mut("hooks").and_then(Value::as_object_mut) else {
        return;
    };
    for event in ["PostToolUse", "Stop"] {
        if let Some(arr) = hooks_obj.get_mut(event).and_then(Value::as_array_mut) {
            arr.retain(|item| !entry_is_citeguard(item));
        }
    }
}

fn remove_citeguard_mcp(doc: &mut Map<String, Value>) -> bool {
    let Some(servers) = doc.get_mut("mcpServers").and_then(Value::as_object_mut) else {
        return false;
    };
    servers.remove(MCP_SERVER_KEY).is_some()
}

fn entry_is_citeguard(item: &Value) -> bool {
    item.get("hooks")
        .and_then(Value::as_array)
        .is_some_and(|list| {
            list.iter().any(|h| {
                h.get("command")
                    .and_then(Value::as_str)
                    .is_some_and(|cmd| cmd.contains(CITEGUARD_CMD_MARKER))
            })
        })
}

fn render_claude_md_block() -> String {
    format!(
        "{CLAUDE_MD_BEGIN}\n## Citation Integrity (`citeguard`)\n\nWhen writing code audits, root-cause analyses, or architecture reports about this repository, back every concrete finding with at least one inline verbatim citation using:\n\n`[[relative/path.ext#L<start>-L<end> | \"exact verbatim excerpt (>= 15 chars)\"]]`\n\nRules:\n- Paths must be workspace-relative (`src/foo.rs`, not absolute paths).\n- Line numbers are 1-indexed matching `Read` output (`#L42` for a single line, `#L40-L52` for a range).\n- Quotes must be verbatim contiguous text from those exact lines (escape internal `\"` as `\\\"`; never stitch non-adjacent lines with `...`).\n- If the `citeguard` MCP server is connected, you may self-check drafts with `verify_citations` before delivering the final report.\n{CLAUDE_MD_END}"
    )
}

fn upsert_claude_md_block(path: &Path) -> Result<(), String> {
    let block = render_claude_md_block();
    let existing = if path.is_file() {
        fs::read_to_string(path).map_err(|e| format!("read '{}': {e}", path.display()))?
    } else {
        String::new()
    };

    let updated = if let (Some(start), Some(end)) =
        (existing.find(CLAUDE_MD_BEGIN), existing.find(CLAUDE_MD_END))
        && end >= start
    {
        let after = end + CLAUDE_MD_END.len();
        format!("{}{block}{}", &existing[..start], &existing[after..])
    } else if existing.trim().is_empty() {
        format!("{block}\n")
    } else {
        format!("{}\n\n{block}\n", existing.trim_end())
    };

    fs::write(path, updated).map_err(|e| format!("write '{}': {e}", path.display()))
}

fn remove_claude_md_block(path: &Path) -> Result<bool, String> {
    let existing =
        fs::read_to_string(path).map_err(|e| format!("read '{}': {e}", path.display()))?;
    let Some(start) = existing.find(CLAUDE_MD_BEGIN) else {
        return Ok(false);
    };
    let Some(end) = existing.find(CLAUDE_MD_END) else {
        return Ok(false);
    };
    if end < start {
        return Ok(false);
    }
    let after = end + CLAUDE_MD_END.len();
    let combined = format!(
        "{}{}",
        existing[..start].trim_end(),
        existing[after..].trim_start()
    );
    let final_text = if combined.trim().is_empty() {
        String::new()
    } else {
        format!("{}\n", combined.trim_end())
    };
    fs::write(path, final_text).map_err(|e| format!("write '{}': {e}", path.display()))?;
    Ok(true)
}
