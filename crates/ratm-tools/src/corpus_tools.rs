//! Built-in read-only corpus inspection tools isolated in worker threads.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use globset::{GlobBuilder, GlobMatcher};
use ratm_domain::errors::DomainError;
use ratm_domain::models::{EvidenceMeta, ExtractorVersion};
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::base::{ReadOnlyCorpusTool, ToolOutput};
use crate::pdf::extract_pdf_virtual_lines;
use crate::plan_tool::strip_json_fences;
use crate::sandbox::WorkspaceSandbox;

const IGNORED_DIRS: &[&str] = &[
    ".git",
    ".venv",
    "venv",
    "node_modules",
    "__pycache__",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    "target",
];
const MAX_READ_LINES: i64 = 200;
const MAX_READ_BYTES: usize = 16_384;
const MAX_SCAN_FILE_BYTES: u64 = 4_194_304;
const MAX_SCAN_PDF_BYTES: u64 = 16_777_216;

fn is_ignored_dir_name(name: &str) -> bool {
    IGNORED_DIRS.contains(&name)
}

fn compile_fnmatch(pattern: &str) -> Option<GlobMatcher> {
    GlobBuilder::new(pattern)
        .literal_separator(false)
        .build()
        .ok()
        .map(|g| g.compile_matcher())
}

struct GitignoreRule {
    pattern: String,
    matcher: Option<GlobMatcher>,
    negated: bool,
    dir_only: bool,
    anchored: bool,
}

impl GitignoreRule {
    fn matches(&self, rel_posix: &str, is_dir: bool) -> bool {
        if self.dir_only && !is_dir {
            let prefix = self.pattern.trim_end_matches('/');
            if self.anchored {
                return rel_posix == prefix || rel_posix.starts_with(&format!("{prefix}/"));
            }
            let parts: Vec<&str> = rel_posix.split('/').collect();
            if parts.len() <= 1 {
                return false;
            }
            let Some(ref m) = self.matcher else {
                return false;
            };
            return parts[..parts.len() - 1].iter().any(|p| m.is_match(p));
        }

        let Some(ref m) = self.matcher else {
            return false;
        };
        if self.anchored {
            return m.is_match(rel_posix);
        }
        let basename = rel_posix.rsplit('/').next().unwrap_or(rel_posix);
        m.is_match(basename) || m.is_match(rel_posix)
    }
}

struct GitignoreMatcher {
    rules: Vec<GitignoreRule>,
}

impl GitignoreMatcher {
    fn from_root(root: &Path, enabled: bool) -> Self {
        if !enabled {
            return Self { rules: Vec::new() };
        }
        let gitignore_path = root.join(".gitignore");
        let Ok(raw) = std::fs::read_to_string(&gitignore_path) else {
            return Self { rules: Vec::new() };
        };

        let mut rules = Vec::new();
        for raw_line in raw.lines() {
            let mut line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let negated = line.starts_with('!');
            if negated {
                line = line[1..].trim();
            }
            if line.is_empty() {
                continue;
            }
            let dir_only = line.ends_with('/');
            if dir_only {
                line = line.trim_end_matches('/');
            }
            let anchored = line.contains('/');
            let cleaned = line.trim_start_matches('/');
            if !cleaned.is_empty() {
                rules.push(GitignoreRule {
                    pattern: cleaned.to_string(),
                    matcher: compile_fnmatch(cleaned),
                    negated,
                    dir_only,
                    anchored,
                });
            }
        }
        Self { rules }
    }

    fn is_ignored(&self, rel_posix: &str, is_dir: bool) -> bool {
        if rel_posix == "." {
            return false;
        }
        let mut ignored = false;
        for rule in &self.rules {
            if rule.matches(rel_posix, is_dir) {
                ignored = !rule.negated;
            }
        }
        ignored
    }
}

fn matches_file_glob(rel_posix: &str, file_glob: Option<&str>) -> bool {
    let Some(raw) = file_glob else {
        return true;
    };
    let cleaned = raw.trim();
    if cleaned.is_empty() {
        return true;
    }
    let trimmed = cleaned.trim_start_matches('/');
    let Some(matcher) = compile_fnmatch(trimmed) else {
        return false;
    };
    if cleaned.contains('/') {
        return matcher.is_match(rel_posix);
    }
    let basename = rel_posix.rsplit('/').next().unwrap_or(rel_posix);
    matcher.is_match(basename) || matcher.is_match(rel_posix)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn format_context_snippet(lines: &[String], match_line_no: usize, context_lines: usize) -> String {
    let start_idx = match_line_no.saturating_sub(1 + context_lines);
    let end_idx = (match_line_no + context_lines).min(lines.len());
    let mut formatted = Vec::with_capacity(end_idx.saturating_sub(start_idx));
    for (idx, line) in lines.iter().enumerate().take(end_idx).skip(start_idx) {
        let marker = if idx + 1 == match_line_no { ">" } else { " " };
        formatted.push(format!(
            "{marker}L{}: {}",
            idx + 1,
            truncate_chars(line, 200)
        ));
    }
    formatted.join("\n")
}

/// Split decoded text identically to Python's `str.splitlines()`.
#[must_use]
pub fn split_text_lines(text: &str) -> Vec<String> {
    text.lines().map(ToString::to_string).collect()
}

fn parse_tool_args<T: for<'de> Deserialize<'de>>(
    tool_name: &str,
    raw_arguments_json: &str,
) -> Result<T, DomainError> {
    let cleaned = strip_json_fences(raw_arguments_json);
    let val: Value = serde_json::from_str(&cleaned).map_err(|exc| {
        DomainError::ToolValidation(format!("Invalid JSON passed to '{tool_name}': {exc}"))
    })?;
    serde_json::from_value(val).map_err(|exc| {
        DomainError::ToolValidation(format!("Invalid arguments for tool '{tool_name}': {exc}"))
    })
}

fn default_dot() -> String {
    ".".to_string()
}
const fn default_max_depth() -> usize {
    2
}
const fn default_max_entries() -> usize {
    120
}
const fn default_true() -> bool {
    true
}
const fn default_context_lines() -> usize {
    1
}
const fn default_max_matches() -> usize {
    30
}
const fn default_start_line() -> i64 {
    1
}
const fn default_end_line() -> i64 {
    120
}

#[derive(Debug, Deserialize)]
struct ListDirectoryArgs {
    #[serde(default = "default_dot")]
    relative_dir: String,
    #[serde(default = "default_max_depth")]
    max_depth: usize,
    #[serde(default = "default_max_entries")]
    max_entries: usize,
    #[serde(default = "default_true")]
    respect_gitignore: bool,
}

#[derive(Debug, Default)]
pub struct ListDirectoryTool;

impl ReadOnlyCorpusTool for ListDirectoryTool {
    fn name(&self) -> &'static str {
        "list_dir"
    }

    fn description(&self) -> &'static str {
        "List files and subdirectories (recursive tree up to max_depth) in a workspace directory."
    }

    fn parameters_json_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "relative_dir": { "type": "string", "default": "." },
                "max_depth": { "type": "integer", "minimum": 1, "maximum": 5, "default": 2 },
                "max_entries": { "type": "integer", "minimum": 1, "maximum": 500, "default": 120 },
                "respect_gitignore": { "type": "boolean", "default": true }
            }
        })
    }

    fn execute_sync(
        &self,
        sandbox: &WorkspaceSandbox,
        raw_arguments_json: &str,
    ) -> Result<ToolOutput, DomainError> {
        let args: ListDirectoryArgs = parse_tool_args(self.name(), raw_arguments_json)?;
        if !(1..=5).contains(&args.max_depth) {
            return Err(DomainError::ToolValidation(
                "max_depth must be between 1 and 5".to_string(),
            ));
        }
        if !(1..=500).contains(&args.max_entries) {
            return Err(DomainError::ToolValidation(
                "max_entries must be between 1 and 500".to_string(),
            ));
        }
        let target_dir = sandbox.resolve_relative_path(&args.relative_dir)?;
        if !target_dir.is_dir() {
            return Err(DomainError::ToolValidation(format!(
                "'{}' is not an existing directory",
                args.relative_dir
            )));
        }

        let gitignore = GitignoreMatcher::from_root(sandbox.root(), args.respect_gitignore);
        let mut entries: Vec<Value> = Vec::new();
        let mut truncated = false;

        #[allow(clippy::too_many_arguments)]
        fn walk_dir(
            sandbox: &WorkspaceSandbox,
            gitignore: &GitignoreMatcher,
            current_dir: &Path,
            depth: usize,
            max_depth: usize,
            max_entries: usize,
            entries: &mut Vec<Value>,
            truncated: &mut bool,
        ) {
            if *truncated {
                return;
            }
            let Ok(read_dir) = std::fs::read_dir(current_dir) else {
                return;
            };
            let mut raw_children: Vec<PathBuf> =
                read_dir.filter_map(Result::ok).map(|e| e.path()).collect();
            raw_children.sort_by(|a, b| {
                let a_dir = a.is_dir();
                let b_dir = b.is_dir();
                let a_name = a
                    .file_name()
                    .map(|s| s.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                let b_name = b
                    .file_name()
                    .map(|s| s.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                (!a_dir, a_name).cmp(&(!b_dir, b_name))
            });

            for child in raw_children {
                if let Some(name) = child.file_name().and_then(|s| s.to_str())
                    && is_ignored_dir_name(name)
                {
                    continue;
                }
                let Ok(resolved) = child.canonicalize() else {
                    continue;
                };
                if !resolved.starts_with(sandbox.root()) || !resolved.exists() {
                    continue;
                }
                let is_dir = resolved.is_dir();
                let size_bytes = if is_dir {
                    0
                } else {
                    std::fs::metadata(&resolved).map(|m| m.len()).unwrap_or(0)
                };
                let Ok(rel_posix) = sandbox.to_relative_posix(&resolved) else {
                    continue;
                };
                if gitignore.is_ignored(&rel_posix, is_dir) {
                    continue;
                }
                if entries.len() >= max_entries {
                    *truncated = true;
                    return;
                }
                entries.push(json!({
                    "path": rel_posix,
                    "kind": if is_dir { "dir" } else { "file" },
                    "size_bytes": size_bytes,
                    "depth": depth,
                }));
                if is_dir && depth < max_depth {
                    walk_dir(
                        sandbox,
                        gitignore,
                        &resolved,
                        depth + 1,
                        max_depth,
                        max_entries,
                        entries,
                        truncated,
                    );
                }
            }
        }

        walk_dir(
            sandbox,
            &gitignore,
            &target_dir,
            1,
            args.max_depth,
            args.max_entries,
            &mut entries,
            &mut truncated,
        );

        Ok(ToolOutput::plain(json!({
            "directory": sandbox.to_relative_posix(&target_dir)?,
            "max_depth": args.max_depth,
            "entries": entries,
            "truncated": truncated,
        })))
    }
}

#[derive(Debug, Deserialize)]
struct SearchCorpusArgs {
    query: String,
    #[serde(default = "default_dot")]
    relative_dir: String,
    #[serde(default)]
    file_glob: Option<String>,
    #[serde(default = "default_true")]
    include_pdfs: bool,
    #[serde(default = "default_context_lines")]
    context_lines: usize,
    #[serde(default = "default_true")]
    respect_gitignore: bool,
    #[serde(default = "default_max_matches")]
    max_matches: usize,
}

#[derive(Debug, Default)]
pub struct SearchCorpusTool;

impl ReadOnlyCorpusTool for SearchCorpusTool {
    fn name(&self) -> &'static str {
        "search_corpus"
    }

    fn description(&self) -> &'static str {
        "Search text, code, and PDF files for a literal or regex pattern with line/page numbers and optional file_glob filtering."
    }

    fn parameters_json_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "minLength": 2, "maxLength": 200 },
                "relative_dir": { "type": "string", "default": "." },
                "file_glob": { "type": ["string", "null"], "default": null },
                "include_pdfs": { "type": "boolean", "default": true },
                "context_lines": { "type": "integer", "minimum": 0, "maximum": 3, "default": 1 },
                "respect_gitignore": { "type": "boolean", "default": true },
                "max_matches": { "type": "integer", "minimum": 1, "maximum": 100, "default": 30 }
            },
            "required": ["query"]
        })
    }

    fn execute_sync(
        &self,
        sandbox: &WorkspaceSandbox,
        raw_arguments_json: &str,
    ) -> Result<ToolOutput, DomainError> {
        let args: SearchCorpusArgs = parse_tool_args(self.name(), raw_arguments_json)?;
        let qlen = args.query.chars().count();
        if !(2..=200).contains(&qlen) {
            return Err(DomainError::ToolValidation(
                "query length must be between 2 and 200".to_string(),
            ));
        }
        if args.context_lines > 3 || !(1..=100).contains(&args.max_matches) {
            return Err(DomainError::ToolValidation(
                "context_lines (0..=3) or max_matches (1..=100) out of range".to_string(),
            ));
        }

        let base_dir = sandbox.resolve_relative_path(&args.relative_dir)?;
        if !base_dir.exists() {
            return Err(DomainError::ToolValidation(format!(
                "Search path '{}' does not exist",
                args.relative_dir
            )));
        }

        let pattern: Regex = RegexBuilder::new(&args.query)
            .case_insensitive(true)
            .build()
            .unwrap_or_else(|_| {
                RegexBuilder::new(&regex::escape(&args.query))
                    .case_insensitive(true)
                    .build()
                    .expect("escaped regex always compiles")
            });

        let gitignore = GitignoreMatcher::from_root(sandbox.root(), args.respect_gitignore);

        let mut candidates = Vec::new();
        if base_dir.is_file() {
            candidates.push(base_dir);
        } else {
            collect_candidate_files(sandbox, &gitignore, &base_dir, &mut candidates);
        }

        let mut matches: Vec<Value> = Vec::new();
        let mut truncated = false;

        'files: for file_path in candidates {
            let Ok(resolved) = file_path.canonicalize() else {
                continue;
            };
            if !resolved.starts_with(sandbox.root()) || !resolved.is_file() {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&resolved) else {
                continue;
            };
            let file_size = meta.len();
            let Ok(rel_posix) = sandbox.to_relative_posix(&resolved) else {
                continue;
            };
            if gitignore.is_ignored(&rel_posix, false) {
                continue;
            }
            if !matches_file_glob(&rel_posix, args.file_glob.as_deref()) {
                continue;
            }

            let is_pdf = resolved
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));

            if is_pdf {
                if !args.include_pdfs || file_size > MAX_SCAN_PDF_BYTES {
                    continue;
                }
                let Ok((_, pages_map)) = extract_pdf_virtual_lines(&resolved) else {
                    continue;
                };
                for (page_no, page_lines) in &pages_map {
                    for (idx, line_text) in page_lines.iter().enumerate() {
                        let line_no = idx + 1;
                        if pattern.is_match(line_text) {
                            if matches.len() >= args.max_matches {
                                truncated = true;
                                break 'files;
                            }
                            let mut entry = json!({
                                "source_path": rel_posix,
                                "page": page_no,
                                "line": line_no,
                                "preview": truncate_chars(line_text, 240),
                            });
                            if args.context_lines > 0 {
                                entry["context"] = Value::String(format_context_snippet(
                                    page_lines,
                                    line_no,
                                    args.context_lines,
                                ));
                            }
                            matches.push(entry);
                        }
                    }
                }
                continue;
            }

            if file_size > MAX_SCAN_FILE_BYTES {
                continue;
            }
            let Ok(raw) = std::fs::read(&resolved) else {
                continue;
            };
            if raw[..raw.len().min(2048)].contains(&0u8) {
                continue;
            }
            let decoded = String::from_utf8_lossy(&raw);
            let decoded_lines = split_text_lines(&decoded);
            for (idx, line_text) in decoded_lines.iter().enumerate() {
                let line_no = idx + 1;
                if pattern.is_match(line_text) {
                    if matches.len() >= args.max_matches {
                        truncated = true;
                        break 'files;
                    }
                    let mut entry = json!({
                        "source_path": rel_posix,
                        "page": Value::Null,
                        "line": line_no,
                        "preview": truncate_chars(line_text, 240),
                    });
                    if args.context_lines > 0 {
                        entry["context"] = Value::String(format_context_snippet(
                            &decoded_lines,
                            line_no,
                            args.context_lines,
                        ));
                    }
                    matches.push(entry);
                }
            }
        }

        Ok(ToolOutput::plain(json!({
            "query": args.query,
            "file_glob": args.file_glob,
            "matches": matches,
            "truncated": truncated,
        })))
    }
}

fn collect_candidate_files(
    sandbox: &WorkspaceSandbox,
    gitignore: &GitignoreMatcher,
    dir: &Path,
    out: &mut Vec<PathBuf>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut subdirs = Vec::new();
    let mut files = Vec::new();

    for entry in rd.filter_map(Result::ok) {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            if let Some(name) = path.file_name().and_then(|s| s.to_str())
                && is_ignored_dir_name(name)
            {
                continue;
            }
            if let Ok(resolved_dir) = path.canonicalize()
                && resolved_dir.starts_with(sandbox.root())
                && let Ok(rel_dir) = sandbox.to_relative_posix(&resolved_dir)
                && !gitignore.is_ignored(&rel_dir, true)
            {
                subdirs.push(resolved_dir);
            }
        } else if ft.is_file() {
            files.push(path);
        }
    }

    subdirs.sort();
    files.sort();
    out.extend(files);
    for sub in subdirs {
        collect_candidate_files(sandbox, gitignore, &sub, out);
    }
}

#[derive(Debug, Deserialize)]
struct ReadFileLinesArgs {
    source_path: String,
    #[serde(default = "default_start_line")]
    start_line: i64,
    #[serde(default = "default_end_line")]
    end_line: i64,
}

#[derive(Debug, Default)]
pub struct ReadFileLinesTool;

impl ReadOnlyCorpusTool for ReadFileLinesTool {
    fn name(&self) -> &'static str {
        "read_file_lines"
    }

    fn description(&self) -> &'static str {
        "Read a bounded 1-based line interval (max 200 lines / 16KB) and record SHA-256."
    }

    fn parameters_json_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "source_path": { "type": "string", "minLength": 1 },
                "start_line": { "type": "integer", "minimum": 1, "default": 1 },
                "end_line": { "type": "integer", "minimum": 1, "default": 120 }
            },
            "required": ["source_path"]
        })
    }

    fn execute_sync(
        &self,
        sandbox: &WorkspaceSandbox,
        raw_arguments_json: &str,
    ) -> Result<ToolOutput, DomainError> {
        let args: ReadFileLinesArgs = parse_tool_args(self.name(), raw_arguments_json)?;
        if args.start_line < 1 || args.end_line < args.start_line {
            return Err(DomainError::ToolValidation(
                "end_line must be >= start_line and >= 1".to_string(),
            ));
        }

        let target = sandbox.resolve_relative_path(&args.source_path)?;
        if !target.is_file() {
            return Err(DomainError::ToolValidation(format!(
                "'{}' is not an existing file",
                args.source_path
            )));
        }
        if target
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
        {
            return Err(DomainError::ToolValidation(
                "Use 'read_pdf_pages' to inspect PDF documents".to_string(),
            ));
        }

        let raw_bytes = std::fs::read(&target).map_err(|e| {
            DomainError::ToolValidation(format!("Failed reading '{}': {e}", args.source_path))
        })?;
        if raw_bytes[..raw_bytes.len().min(2048)].contains(&0u8) {
            return Err(DomainError::ToolValidation(format!(
                "'{}' appears to be a binary file",
                args.source_path
            )));
        }

        let file_sha = hex::encode(Sha256::digest(&raw_bytes));
        let decoded = String::from_utf8_lossy(&raw_bytes);
        let mut all_lines = split_text_lines(&decoded);
        if all_lines.is_empty() {
            all_lines.push(String::new());
        }
        let total_lines = all_lines.len() as i64;
        if args.start_line > total_lines {
            return Err(DomainError::ToolValidation(format!(
                "start_line={} exceeds file total_lines={total_lines}",
                args.start_line
            )));
        }

        let capped_end = total_lines
            .min(args.end_line)
            .min(args.start_line + MAX_READ_LINES - 1);
        let mut rendered_lines = Vec::new();
        let mut used_bytes = 0usize;
        let mut actual_end = args.start_line - 1;
        for line_no in args.start_line..=capped_end {
            let raw_line = &all_lines[(line_no - 1) as usize];
            let line_bytes = raw_line.len();
            if !rendered_lines.is_empty() && used_bytes + line_bytes > MAX_READ_BYTES {
                break;
            }
            rendered_lines.push(format!("L{line_no}: {raw_line}"));
            used_bytes += line_bytes;
            actual_end = line_no;
        }

        let rel_posix = sandbox.to_relative_posix(&target)?;
        let truncated = actual_end < total_lines.min(args.end_line);
        Ok(ToolOutput {
            payload: json!({
                "source_path": rel_posix,
                "start_line": args.start_line,
                "end_line": actual_end,
                "total_lines": total_lines,
                "truncated": truncated,
                "content": rendered_lines.join("\n"),
            }),
            evidence: Some(EvidenceMeta {
                source_path: rel_posix,
                page: None,
                start_line: args.start_line,
                end_line: actual_end,
                file_sha256: file_sha,
                extractor_version: ExtractorVersion::TextV1,
            }),
            pdf_snapshot_lines: None,
        })
    }
}

#[derive(Debug, Deserialize)]
struct ReadPdfPagesArgs {
    source_path: String,
    page: i64,
    #[serde(default = "default_start_line")]
    start_line: i64,
    #[serde(default = "default_end_line")]
    end_line: i64,
}

#[derive(Debug, Default)]
pub struct ReadPdfPagesTool;

impl ReadOnlyCorpusTool for ReadPdfPagesTool {
    fn name(&self) -> &'static str {
        "read_pdf_pages"
    }

    fn description(&self) -> &'static str {
        "Read canonical virtual lines from a PDF page via `pypdf-v1` snapshot extraction."
    }

    fn parameters_json_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "source_path": { "type": "string", "minLength": 1 },
                "page": { "type": "integer", "minimum": 1 },
                "start_line": { "type": "integer", "minimum": 1, "default": 1 },
                "end_line": { "type": "integer", "minimum": 1, "default": 120 }
            },
            "required": ["source_path", "page"]
        })
    }

    fn execute_sync(
        &self,
        sandbox: &WorkspaceSandbox,
        raw_arguments_json: &str,
    ) -> Result<ToolOutput, DomainError> {
        let args: ReadPdfPagesArgs = parse_tool_args(self.name(), raw_arguments_json)?;
        if args.page < 1 || args.start_line < 1 || args.end_line < args.start_line {
            return Err(DomainError::ToolValidation(
                "page >= 1 and end_line >= start_line >= 1 required".to_string(),
            ));
        }

        let target = sandbox.resolve_relative_path(&args.source_path)?;
        if !target.is_file()
            || !target
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
        {
            return Err(DomainError::ToolValidation(format!(
                "'{}' is not an existing .pdf file",
                args.source_path
            )));
        }

        let (file_sha, pages_map) =
            extract_pdf_virtual_lines(&target).map_err(DomainError::ToolValidation)?;
        let Some(page_lines) = pages_map.get(&args.page) else {
            return Err(DomainError::ToolValidation(format!(
                "page={} out of bounds (PDF has {} pages)",
                args.page,
                pages_map.len()
            )));
        };

        let total_lines = page_lines.len() as i64;
        if args.start_line > total_lines {
            return Err(DomainError::ToolValidation(format!(
                "start_line={} exceeds page virtual total_lines={total_lines}",
                args.start_line
            )));
        }

        let actual_end = total_lines
            .min(args.end_line)
            .min(args.start_line + MAX_READ_LINES - 1);
        let numbered: Vec<String> = (args.start_line..=actual_end)
            .map(|ln| format!("L{ln}: {}", page_lines[(ln - 1) as usize]))
            .collect();
        let rel_posix = sandbox.to_relative_posix(&target)?;
        let serialized_snapshot: BTreeMap<String, Vec<String>> = pages_map
            .iter()
            .map(|(p, lines)| (p.to_string(), lines.clone()))
            .collect();

        Ok(ToolOutput {
            payload: json!({
                "source_path": rel_posix,
                "page": args.page,
                "total_pages": pages_map.len(),
                "start_line": args.start_line,
                "end_line": actual_end,
                "total_lines": total_lines,
                "content": numbered.join("\n"),
            }),
            evidence: Some(EvidenceMeta {
                source_path: rel_posix,
                page: Some(args.page),
                start_line: args.start_line,
                end_line: actual_end,
                file_sha256: file_sha,
                extractor_version: ExtractorVersion::PypdfV1,
            }),
            pdf_snapshot_lines: Some(serialized_snapshot),
        })
    }
}
