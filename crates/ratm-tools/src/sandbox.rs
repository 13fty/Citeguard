//! Path-whitelisted `WorkspaceSandbox` preventing `../` and symlink escapes.

use std::path::{Component, Path, PathBuf};

use ratm_domain::config::Settings;
use ratm_domain::errors::DomainError;

/// Confines all corpus inspection tools strictly inside a whitelisted `workspace_root`.
#[derive(Debug, Clone)]
pub struct WorkspaceSandbox {
    root: PathBuf,
}

impl WorkspaceSandbox {
    pub fn new(
        workspace_root: &Path,
        settings: &Settings,
        enforce_whitelist: bool,
    ) -> Result<Self, DomainError> {
        let resolved_root = workspace_root.canonicalize().map_err(|_| {
            DomainError::SandboxViolation(format!(
                "Workspace root '{}' is not an existing directory",
                workspace_root.display()
            ))
        })?;

        if resolved_root.parent().is_none() {
            return Err(DomainError::SandboxViolation(
                "Filesystem root '/' cannot be used as a workspace_root".to_string(),
            ));
        }

        if enforce_whitelist && !settings.is_workspace_allowed(&resolved_root) {
            return Err(DomainError::SandboxViolation(format!(
                "Workspace root '{}' is outside RATM_ALLOWED_WORKSPACE_ROOTS",
                resolved_root.display()
            )));
        }

        if !resolved_root.is_dir() {
            return Err(DomainError::SandboxViolation(format!(
                "Workspace root '{}' is not an existing directory",
                resolved_root.display()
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

    /// Resolve `relative_path` inside `root`, rejecting traversal and symlink escapes.
    pub fn resolve_relative_path(&self, relative_path: &str) -> Result<PathBuf, DomainError> {
        let cleaned = relative_path.trim();
        if cleaned.is_empty() || cleaned.contains('\0') {
            return Err(DomainError::SandboxViolation(
                "Empty or NUL-containing path is forbidden".to_string(),
            ));
        }

        let candidate_rel = Path::new(cleaned);
        if candidate_rel.is_absolute() {
            return Err(DomainError::SandboxViolation(format!(
                "Absolute path '{relative_path}' is forbidden; pass workspace-relative paths"
            )));
        }

        // First collapse lexical `.` and `..` relative to `self.root`
        let mut normalized = self.root.clone();
        for comp in candidate_rel.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(seg) => normalized.push(seg),
                Component::ParentDir => {
                    if !normalized.pop() || !normalized.starts_with(&self.root) {
                        return Err(DomainError::SandboxViolation(format!(
                            "Path '{relative_path}' escapes sandbox root '{}'",
                            self.root.display()
                        )));
                    }
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(DomainError::SandboxViolation(format!(
                        "Absolute path '{relative_path}' is forbidden; pass workspace-relative paths"
                    )));
                }
            }
        }

        // Now resolve symlinks via the deepest existing ancestor
        let resolved = resolve_with_symlinks(&normalized)?;
        if !resolved.starts_with(&self.root) {
            return Err(DomainError::SandboxViolation(format!(
                "Path '{relative_path}' escapes sandbox root '{}'",
                self.root.display()
            )));
        }
        Ok(resolved)
    }

    /// Return canonical POSIX relative path inside `root` (`.` for root itself).
    pub fn to_relative_posix(&self, resolved_path: &Path) -> Result<String, DomainError> {
        let actual = resolve_with_symlinks(resolved_path)?;
        let rel = actual.strip_prefix(&self.root).map_err(|_| {
            DomainError::SandboxViolation(format!(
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

fn resolve_with_symlinks(path: &Path) -> Result<PathBuf, DomainError> {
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
        DomainError::SandboxViolation(format!(
            "Unable to resolve path '{}': {exc}",
            path.display()
        ))
    })?;
    for seg in tail.into_iter().rev() {
        base.push(seg);
    }
    Ok(base)
}
