use std::path::{Component, Path, PathBuf};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("{0}")]
    SandboxViolation(String),

    #[error("I/O error: {0}")]
    Io(String),
}

#[derive(Debug, Clone)]
pub struct WorkspaceSandbox {
    root: PathBuf,
}

impl WorkspaceSandbox {
    /// Construct a sandbox rooted at `workspace_root`.
    /// Rejects non-existent paths, non-directories, and filesystem root `/`.
    pub fn new(workspace_root: &Path) -> Result<Self, CoreError> {
        let resolved_root = workspace_root.canonicalize().map_err(|_| {
            CoreError::SandboxViolation(format!(
                "Workspace root '{}' is not an existing directory",
                workspace_root.display()
            ))
        })?;

        if resolved_root.parent().is_none() {
            return Err(CoreError::SandboxViolation(
                "Filesystem root '/' cannot be used as a workspace root".to_string(),
            ));
        }

        if !resolved_root.is_dir() {
            return Err(CoreError::SandboxViolation(format!(
                "Workspace root '{}' is not an existing directory",
                workspace_root.display()
            )));
        }

        Ok(Self {
            root: resolved_root,
        })
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolve a workspace-relative path inside `root`, rejecting absolute paths,
    /// `../` escapes, NUL bytes, and symlink escapes.
    pub fn resolve_relative_path(&self, relative_path: &str) -> Result<PathBuf, CoreError> {
        let cleaned = relative_path.trim();
        if cleaned.is_empty() || cleaned.contains('\0') {
            return Err(CoreError::SandboxViolation(
                "Empty or NUL-containing path is forbidden".to_string(),
            ));
        }

        let candidate_rel = Path::new(cleaned);
        if candidate_rel.is_absolute() {
            return Err(CoreError::SandboxViolation(format!(
                "Absolute path '{relative_path}' is forbidden; use workspace-relative paths"
            )));
        }

        let mut normalized = self.root.clone();
        for comp in candidate_rel.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(seg) => normalized.push(seg),
                Component::ParentDir => {
                    if !normalized.pop() || !normalized.starts_with(&self.root) {
                        return Err(CoreError::SandboxViolation(format!(
                            "Path '{relative_path}' escapes sandbox root '{}'",
                            self.root.display()
                        )));
                    }
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(CoreError::SandboxViolation(format!(
                        "Absolute path '{relative_path}' is forbidden; use workspace-relative paths"
                    )));
                }
            }
        }

        let resolved = resolve_with_symlinks(&normalized)?;
        if !resolved.starts_with(&self.root) {
            return Err(CoreError::SandboxViolation(format!(
                "Path '{relative_path}' escapes sandbox root '{}'",
                self.root.display()
            )));
        }
        Ok(resolved)
    }

    /// Resolve either an absolute or relative path coming from an external hook
    /// (such as Claude Code `Read` tool_input.file_path) and verify it resides
    /// inside `root`. Returns `(canonical_abs_path, canonical_relative_posix)`.
    pub fn resolve_hook_path(&self, raw_path: &str) -> Result<(PathBuf, String), CoreError> {
        let cleaned = raw_path.trim();
        if cleaned.is_empty() || cleaned.contains('\0') {
            return Err(CoreError::SandboxViolation(
                "Empty or NUL-containing path is forbidden".to_string(),
            ));
        }

        let p = Path::new(cleaned);
        let abs = if p.is_absolute() {
            let resolved = resolve_with_symlinks(p)?;
            if !resolved.starts_with(&self.root) {
                return Err(CoreError::SandboxViolation(format!(
                    "Path '{raw_path}' is outside sandbox root '{}'",
                    self.root.display()
                )));
            }
            resolved
        } else {
            self.resolve_relative_path(cleaned)?
        };

        let rel = self.to_relative_posix(&abs)?;
        Ok((abs, rel))
    }

    /// Return canonical POSIX relative path inside `root` (`.` for root itself).
    pub fn to_relative_posix(&self, resolved_path: &Path) -> Result<String, CoreError> {
        let actual = resolve_with_symlinks(resolved_path)?;
        let rel = actual.strip_prefix(&self.root).map_err(|_| {
            CoreError::SandboxViolation(format!(
                "Path '{}' is outside sandbox root '{}'",
                actual.display(),
                self.root.display()
            ))
        })?;
        let parts: Vec<String> = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        if parts.is_empty() {
            Ok(".".to_string())
        } else {
            Ok(parts.join("/"))
        }
    }
}

fn resolve_with_symlinks(path: &Path) -> Result<PathBuf, CoreError> {
    if let Ok(canon) = path.canonicalize() {
        return Ok(canon);
    }
    let mut existing = path.to_path_buf();
    let mut tail = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name().map(std::ffi::OsStr::to_os_string) else {
            break;
        };
        tail.push(name);
        if !existing.pop() {
            break;
        }
    }
    let mut base = existing.canonicalize().map_err(|exc| {
        CoreError::SandboxViolation(format!(
            "Unable to resolve path '{}': {exc}",
            path.display()
        ))
    })?;
    for seg in tail.into_iter().rev() {
        base.push(seg);
    }
    Ok(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_relative_and_hook_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        let file = src.join("lib.rs");
        std::fs::write(&file, "pub fn ok() {}\n").unwrap();

        let sandbox = WorkspaceSandbox::new(tmp.path()).unwrap();
        let resolved = sandbox.resolve_relative_path("./src/lib.rs").unwrap();
        assert_eq!(sandbox.to_relative_posix(&resolved).unwrap(), "src/lib.rs");

        assert!(sandbox.resolve_relative_path("../etc/passwd").is_err());
        assert!(sandbox.resolve_relative_path("/etc/passwd").is_err());

        let (abs, rel) = sandbox
            .resolve_hook_path(&file.to_string_lossy())
            .expect("absolute path inside root succeeds for hook");
        assert_eq!(abs, resolved);
        assert_eq!(rel, "src/lib.rs");
        assert!(sandbox.resolve_hook_path("/etc/passwd").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape() {
        use std::os::unix::fs::symlink;

        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, "top secret").unwrap();

        let workspace = tempfile::tempdir().unwrap();
        let link = workspace.path().join("escape.txt");
        symlink(&secret, &link).unwrap();

        let sandbox = WorkspaceSandbox::new(workspace.path()).unwrap();
        assert!(sandbox.resolve_relative_path("escape.txt").is_err());
        assert!(sandbox.resolve_hook_path(&link.to_string_lossy()).is_err());
    }

    mod property_tests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn resolve_relative_path_never_escapes_workspace_root(
                segments in prop::collection::vec(
                    prop_oneof![
                        Just("..".to_string()),
                        Just(".".to_string()),
                        Just("/etc".to_string()),
                        Just("a\0b".to_string()),
                        "[a-zA-Z0-9_.-]{1,10}",
                    ],
                    0..8
                )
            ) {
                let tmp = tempfile::tempdir().unwrap();
                let sandbox = WorkspaceSandbox::new(tmp.path()).unwrap();
                let candidate = segments.join("/");
                if let Ok(resolved) = sandbox.resolve_relative_path(&candidate) {
                    prop_assert!(resolved.starts_with(sandbox.root()));
                }
            }
        }
    }
}
