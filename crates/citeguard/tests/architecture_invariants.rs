//! Architecture & Constitution Invariants for `citeguard`.
//!
//! Enforces the hard invariants documented in `AGENTS.md`:
//! 1. Layering isolation: `citeguard-core` MUST NOT depend (directly or transitively)
//!    on `tokio`, `rmcp`, `reqwest`, `clap`, or any async/network/CLI crate.
//! 2. Zero LLM calls: no LLM provider endpoints, SDKs, or HTTP clients anywhere in `crates/`.
//! 3. Line-numbering parity: `citeguard_core::split_lines` matches Claude Code `Read`
//!    across CRLF, missing trailing newline, and UTF-8 BOM fixtures.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use cargo_metadata::MetadataCommand;
use citeguard_core::split_lines;
use regex::Regex;

const FORBIDDEN_CORE_DEPS: &[&str] = &[
    "tokio",
    "rmcp",
    "reqwest",
    "clap",
    "axum",
    "hyper",
    "async-std",
    "smol",
    "rusqlite",
];

const FORBIDDEN_WORKSPACE_CRATES: &[&str] = &[
    "reqwest",
    "async-openai",
    "anthropic",
    "openai",
    "genai",
    "rig-core",
    "langchain-rust",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn check_core_forbidden_deps(direct_and_transitive_deps: &BTreeSet<String>) -> Vec<String> {
    let mut violations = Vec::new();
    for forbidden in FORBIDDEN_CORE_DEPS {
        if direct_and_transitive_deps.contains(*forbidden) {
            violations.push(format!(
                "Forbidden dependency in `citeguard-core`: `{forbidden}`"
            ));
        }
    }
    violations
}

fn find_llm_provider_calls(source: &str, rel_path: &str) -> Vec<String> {
    let re = Regex::new(
        r"(?i)(api\.openai\.com|api\.anthropic\.com|generativelanguage\.googleapis\.com|/v1/chat/completions|/v1/messages|OPENAI_API_KEY|ANTHROPIC_API_KEY|GEMINI_API_KEY|RATM_LLM|RATM_CRITIC|reqwest::)",
    )
    .expect("valid zero-llm regex");

    let mut violations = Vec::new();
    for (idx, line) in source.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        if re.is_match(line) {
            violations.push(format!(
                "{rel_path}:{} matches forbidden LLM/network pattern: {}",
                idx + 1,
                trimmed
            ));
        }
    }
    violations
}

fn collect_rs_src_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.filter_map(Result::ok) {
        let p = entry.path();
        if p.is_dir() {
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if name == "tests" || name == "target" {
                continue;
            }
            collect_rs_src_files(&p, out);
        } else if p.extension().and_then(|s| s.to_str()) == Some("rs") {
            out.push(p);
        }
    }
}

#[test]
fn citeguard_core_has_zero_async_network_mcp_or_cli_dependencies() {
    let root = repo_root();
    let metadata = MetadataCommand::new()
        .manifest_path(root.join("Cargo.toml"))
        .exec()
        .expect("cargo metadata with resolve");

    let resolve = metadata
        .resolve
        .as_ref()
        .expect("resolved dependency graph");
    let pkg_names: BTreeMap<_, _> = metadata
        .packages
        .iter()
        .map(|p| (p.id.clone(), p.name.to_string()))
        .collect();
    let nodes_by_id: BTreeMap<_, _> = resolve.nodes.iter().map(|n| (n.id.clone(), n)).collect();

    // Find citeguard-core normal transitive dependency closure (excluding dev-only deps)
    let core_pkg = metadata
        .packages
        .iter()
        .find(|p| p.name == "citeguard-core")
        .expect("citeguard-core package");

    let mut visited_ids = BTreeSet::new();
    let mut queue = VecDeque::new();
    let mut transitive_names = BTreeSet::new();

    if let Some(root_node) = nodes_by_id.get(&core_pkg.id) {
        for dep in &root_node.deps {
            let is_normal = dep
                .dep_kinds
                .iter()
                .any(|k| k.kind == cargo_metadata::DependencyKind::Normal);
            if is_normal && visited_ids.insert(dep.pkg.clone()) {
                queue.push_back(dep.pkg.clone());
            }
        }
    }

    while let Some(id) = queue.pop_front() {
        if let Some(name) = pkg_names.get(&id) {
            transitive_names.insert(name.clone());
        }
        if let Some(node) = nodes_by_id.get(&id) {
            for dep in &node.deps {
                let is_normal = dep
                    .dep_kinds
                    .iter()
                    .any(|k| k.kind == cargo_metadata::DependencyKind::Normal);
                if is_normal && visited_ids.insert(dep.pkg.clone()) {
                    queue.push_back(dep.pkg.clone());
                }
            }
        }
    }

    let violations = check_core_forbidden_deps(&transitive_names);
    assert!(
        violations.is_empty(),
        "citeguard-core layering violations:\n{}",
        violations.join("\n")
    );

    // Falsification check: synthetic forbidden deps MUST be caught
    let mut poisoned = transitive_names.clone();
    poisoned.insert("tokio".to_string());
    poisoned.insert("rmcp".to_string());
    assert_eq!(
        check_core_forbidden_deps(&poisoned).len(),
        2,
        "Falsification failed: layering check did not catch tokio/rmcp in citeguard-core"
    );

    // Workspace-wide: verify zero HTTP/LLM client crates in normal dependencies
    for pkg in &metadata.packages {
        if pkg.name == "citeguard-core" || pkg.name == "citeguard" {
            for dep in &pkg.dependencies {
                if dep.kind == cargo_metadata::DependencyKind::Normal {
                    assert!(
                        !FORBIDDEN_WORKSPACE_CRATES.contains(&dep.name.as_str()),
                        "Forbidden LLM/HTTP crate `{}` found in `{}`",
                        dep.name,
                        pkg.name
                    );
                }
            }
        }
    }
}

#[test]
fn zero_llm_provider_calls_exist_in_crates_sources() {
    let root = repo_root();
    let mut files = Vec::new();
    collect_rs_src_files(&root.join("crates"), &mut files);
    assert!(
        !files.is_empty(),
        "expected Rust source files under crates/"
    );

    let mut violations = Vec::new();
    for path in files {
        let rel = path
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let content = fs::read_to_string(&path).expect("read .rs");
        violations.extend(find_llm_provider_calls(&content, &rel));
    }
    assert!(
        violations.is_empty(),
        "Forbidden LLM provider references detected:\n{}",
        violations.join("\n")
    );

    // Falsification check: synthetic LLM endpoint call MUST be caught
    let poisoned = r#"let url = "https://api.openai.com/v1/chat/completions";"#;
    assert!(
        !find_llm_provider_calls(poisoned, "crates/citeguard/src/fake.rs").is_empty(),
        "Falsification failed: zero-LLM guard did not catch OpenAI endpoint"
    );
}

#[test]
fn split_lines_matches_claude_read_across_crlf_bom_and_no_trailing_newline_fixtures() {
    let fixture_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude_code");

    let crlf_bytes = fs::read(fixture_dir.join("lines_crlf.txt")).expect("read crlf fixture");
    assert!(
        crlf_bytes.windows(2).any(|w| w == b"\r\n"),
        "lines_crlf.txt must contain CRLF bytes"
    );
    let crlf_lines = split_lines(&String::from_utf8(crlf_bytes).unwrap());
    assert_eq!(
        crlf_lines,
        vec![
            "line 1: alpha entry",
            "line 2: beta entry",
            "",
            "line 4: delta entry"
        ]
    );

    let no_nl_bytes =
        fs::read(fixture_dir.join("lines_no_trailing_nl.txt")).expect("read no_nl fixture");
    assert!(
        !no_nl_bytes.ends_with(b"\n"),
        "lines_no_trailing_nl.txt must NOT end with LF"
    );
    let no_nl_lines = split_lines(&String::from_utf8(no_nl_bytes).unwrap());
    assert_eq!(
        no_nl_lines,
        vec![
            "first_line = 1",
            "second_line = 2",
            "third_line_without_newline = 3"
        ]
    );

    let bom_bytes = fs::read(fixture_dir.join("lines_utf8_bom.txt")).expect("read bom fixture");
    assert!(
        bom_bytes.starts_with(&[0xEF, 0xBB, 0xBF]),
        "lines_utf8_bom.txt must begin with UTF-8 BOM"
    );
    let bom_lines = split_lines(&String::from_utf8(bom_bytes).unwrap());
    assert_eq!(
        bom_lines,
        vec![
            "pub const BOM_SAFE: bool = true;",
            "pub const SECOND_LINE: u32 = 42;"
        ]
    );
}
