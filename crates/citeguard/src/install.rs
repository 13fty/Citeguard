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

pub fn apply_install(root: &Path, opts: &InstallOptions) -> Result<Vec<String>, String> {
    let mut actions = Vec::new();
    let settings_path = root.join(".claude").join("settings.json");
    let mcp_path = root.join(".mcp.json");

    if opts.uninstall {
        if settings_path.is_file() {
            let mut doc = read_json_object(&settings_path)?;
            remove_citeguard_hooks(&mut doc, &opts.bin_command);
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

    upsert_citeguard_hooks(&mut doc, opts)?;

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

fn upsert_citeguard_hooks(
    doc: &mut Map<String, Value>,
    opts: &InstallOptions,
) -> Result<(), String> {
    remove_citeguard_hooks(doc, &opts.bin_command);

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
    )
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

fn remove_citeguard_hooks(doc: &mut Map<String, Value>, bin_command: &str) {
    let Some(hooks_obj) = doc.get_mut("hooks").and_then(Value::as_object_mut) else {
        return;
    };
    for event in ["PostToolUse", "Stop"] {
        if let Some(arr) = hooks_obj.get_mut(event).and_then(Value::as_array_mut) {
            arr.retain(|item| !entry_is_citeguard(item, bin_command));
        }
    }
}

fn remove_citeguard_mcp(doc: &mut Map<String, Value>) -> bool {
    let Some(servers) = doc.get_mut("mcpServers").and_then(Value::as_object_mut) else {
        return false;
    };
    servers.remove(MCP_SERVER_KEY).is_some()
}

fn entry_is_citeguard(item: &Value, bin_command: &str) -> bool {
    let custom_marker = format!("{bin_command} hook ");
    item.get("hooks")
        .and_then(Value::as_array)
        .is_some_and(|list| {
            list.iter().any(|h| {
                h.get("command").and_then(Value::as_str).is_some_and(|cmd| {
                    cmd.contains(CITEGUARD_CMD_MARKER) || cmd.contains(&custom_marker)
                })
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
    let before = existing[..start].trim_end();
    let after_text = existing[after..].trim();
    let final_text = match (before.is_empty(), after_text.is_empty()) {
        (true, true) => String::new(),
        (false, true) => format!("{before}\n"),
        (true, false) => format!("{after_text}\n"),
        (false, false) => format!("{before}\n\n{after_text}\n"),
    };
    fs::write(path, final_text).map_err(|e| format!("write '{}': {e}", path.display()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        #[test]
        fn install_and_uninstall_preserve_surrounding_claude_md_and_custom_bin_idempotently(
            before in "[A-Za-z0-9 #_-]{1,30}",
            after in "[A-Za-z0-9 #_-]{1,30}",
            bin_name in "[a-z][a-z0-9_-]{1,10}"
        ) {
            prop_assume!(!before.trim().is_empty() && !after.trim().is_empty());
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let claude_md = root.join("CLAUDE.md");
            let initial = format!("{}\n\n{CLAUDE_MD_BEGIN}\nold\n{CLAUDE_MD_END}\n\n{}\n", before.trim(), after.trim());
            fs::write(&claude_md, &initial).unwrap();

            let opts = InstallOptions {
                mode: InstallMode::Enforce,
                bin_command: format!("/opt/bin/{bin_name}"),
                install_mcp: true,
                update_claude_md: true,
                uninstall: false,
            };
            apply_install(root, &opts).unwrap();
            let s1 = fs::read_to_string(root.join(".claude/settings.json")).unwrap();
            let c1 = fs::read_to_string(&claude_md).unwrap();

            apply_install(root, &opts).unwrap();
            let s2 = fs::read_to_string(root.join(".claude/settings.json")).unwrap();
            let c2 = fs::read_to_string(&claude_md).unwrap();
            prop_assert_eq!(s1, s2);
            prop_assert_eq!(c1, c2);

            apply_install(root, &InstallOptions { uninstall: true, ..opts }).unwrap();
            let s3 = fs::read_to_string(root.join(".claude/settings.json")).unwrap();
            let c3 = fs::read_to_string(&claude_md).unwrap();
            let custom_marker = format!("/opt/bin/{bin_name} hook ");
            prop_assert!(!s3.contains(&custom_marker));
            prop_assert_eq!(c3, format!("{}\n\n{}\n", before.trim(), after.trim()));
        }
    }
}
