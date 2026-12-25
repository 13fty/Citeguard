//! `.gitignore` + noisy build/editor artifact filtering and binary file guards.

use std::path::Path;

use globset::{GlobBuilder, GlobMatcher};

/// Maximum single-file size cached in memory for line-level diffing (2 MiB).
pub const MAX_SNAPSHOT_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum number of files indexed during initial folder open to keep memory bounded.
pub const MAX_INDEXED_FILES: usize = 10_000;

const IGNORED_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".venv",
    "venv",
    "node_modules",
    "__pycache__",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".next",
    ".nuxt",
    ".turbo",
    ".cache",
    ".parcel-cache",
    ".idea",
    "target",
    "dist",
    "build",
    "coverage",
];

const IGNORED_EXACT_FILES: &[&str] = &[".DS_Store", "Thumbs.db", "desktop.ini"];

const IGNORED_SUFFIXES: &[&str] = &[
    ".swp", ".swo", ".swn", ".tmp", ".temp", ".orig", ".bak", "~", "-wal", "-shm", "-journal",
];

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

/// Combines hardcoded build/editor noise exclusions with root `.gitignore` rules.
pub struct WatchIgnoreMatcher {
    rules: Vec<GitignoreRule>,
}

impl WatchIgnoreMatcher {
    #[must_use]
    pub fn from_root(root: &Path) -> Self {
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

    /// Return `true` if `rel_posix` (workspace-relative POSIX path) should be ignored.
    #[must_use]
    pub fn is_ignored(&self, rel_posix: &str, is_dir: bool) -> bool {
        if rel_posix.is_empty() || rel_posix == "." {
            return false;
        }

        // Check every path segment against hardcoded noisy directories.
        let parts: Vec<&str> = rel_posix.split('/').collect();
        let dir_check_len = if is_dir {
            parts.len()
        } else {
            parts.len().saturating_sub(1)
        };
        for seg in &parts[..dir_check_len] {
            if IGNORED_DIRS.contains(seg) {
                return true;
            }
        }

        let basename = parts.last().copied().unwrap_or(rel_posix);
        if is_dir && IGNORED_DIRS.contains(&basename) {
            return true;
        }
        if !is_dir && is_transient_or_noise_file(basename) {
            return true;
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

/// Detect OS noise or atomic-write temp/swap files produced by editors and coding agents.
#[must_use]
pub fn is_transient_or_noise_file(basename: &str) -> bool {
    if IGNORED_EXACT_FILES.contains(&basename) {
        return true;
    }
    if basename.starts_with(".#") || basename.starts_with("#") && basename.ends_with('#') {
        return true;
    }
    // Common atomic temp file patterns: `.foo.rs.tmp.12345`, `foo.rs.tmp`, `.claude-tmp-...`
    if basename.contains(".tmp.")
        || basename.ends_with(".part")
        || basename.ends_with(".crdownload")
    {
        return true;
    }
    IGNORED_SUFFIXES.iter().any(|suf| basename.ends_with(suf))
}

/// Heuristic binary check inspecting the first 8 KiB for NUL bytes.
#[must_use]
pub fn is_likely_binary(bytes: &[u8]) -> bool {
    let probe = &bytes[..bytes.len().min(8192)];
    probe.contains(&0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_noisy_dirs_temp_files_and_gitignore() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            tmp.path().join(".gitignore"),
            "*.log\ngenerated/\n!keep.log\n",
        )
        .unwrap();

        let matcher = WatchIgnoreMatcher::from_root(tmp.path());
        assert!(matcher.is_ignored("target/debug/ratm", false));
        assert!(matcher.is_ignored("node_modules/react/index.js", false));
        assert!(matcher.is_ignored(".git/HEAD", false));
        assert!(matcher.is_ignored(".DS_Store", false));
        assert!(matcher.is_ignored("src/.main.rs.tmp.9981", false));
        assert!(matcher.is_ignored("ratm.db-wal", false));
        assert!(matcher.is_ignored("debug.log", false));
        assert!(matcher.is_ignored("generated/out.rs", false));
        assert!(!matcher.is_ignored("keep.log", false));
        assert!(!matcher.is_ignored("src/main.rs", false));
    }

    #[test]
    fn binary_detection_spots_nul_bytes() {
        assert!(!is_likely_binary(
            b"fn main() {\n    println!(\"hi\");\n}\n"
        ));
        assert!(is_likely_binary(&[0x89, b'P', b'N', b'G', 0x00, 0x01]));
    }
}
