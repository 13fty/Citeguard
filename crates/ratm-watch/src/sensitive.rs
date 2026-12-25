//! Sensitive-file and destructive-change alert classification.

use crate::models::{AlertSeverity, SensitiveAlert, WatchEventKind};

const HIGH_SENSITIVE_NAMES: &[&str] = &[
    ".env",
    ".env.local",
    ".env.production",
    ".env.development",
    ".env.test",
    ".npmrc",
    ".pypirc",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "credentials.json",
    "secrets.json",
    "secrets.yaml",
    "secrets.yml",
];

const HIGH_SENSITIVE_EXTENSIONS: &[&str] = &[".pem", ".key", ".p12", ".pfx", ".keystore", ".jks"];

const MEDIUM_SENSITIVE_NAMES: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "package.json",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "pyproject.toml",
    "Makefile",
    "Dockerfile",
    "docker-compose.yml",
    "docker-compose.yaml",
    "AGENTS.md",
    "CLAUDE.md",
    ".gitignore",
];

/// Return `true` when `rel_path` refers to a sensitive secret or core project configuration file.
#[must_use]
pub fn is_sensitive_path(rel_path: &str) -> bool {
    classify_path_sensitivity(rel_path).is_some()
}

fn classify_path_sensitivity(
    rel_path: &str,
) -> Option<(AlertSeverity, &'static str, &'static str)> {
    let normalized = rel_path.replace('\\', "/");
    let basename = normalized.rsplit('/').next().unwrap_or(&normalized);
    let lower_base = basename.to_ascii_lowercase();
    let lower_path = normalized.to_ascii_lowercase();

    if HIGH_SENSITIVE_NAMES
        .iter()
        .any(|n| lower_base == n.to_ascii_lowercase())
        || lower_base.starts_with(".env.")
        || HIGH_SENSITIVE_EXTENSIONS
            .iter()
            .any(|ext| lower_base.ends_with(ext))
        || lower_base.contains("secret")
        || lower_base.contains("credential")
    {
        return Some((
            AlertSeverity::High,
            "sensitive_secret_file",
            "敏感凭据/环境变量或密钥文件被改动",
        ));
    }

    if lower_path.starts_with(".github/workflows/")
        || lower_path.contains("/.github/workflows/")
        || lower_path.starts_with(".claude/")
    {
        return Some((
            AlertSeverity::Medium,
            "ci_or_agent_config",
            "CI 工作流或 Agent 配置文件被改动",
        ));
    }

    if MEDIUM_SENSITIVE_NAMES
        .iter()
        .any(|n| basename.eq_ignore_ascii_case(n))
    {
        return Some((
            AlertSeverity::Medium,
            "core_project_manifest",
            "核心依赖清单或构建配置文件被改动",
        ));
    }

    None
}

/// Evaluate whether an event warrants an immediate safety alert in the desktop monitor.
#[must_use]
pub fn evaluate_sensitivity(rel_path: &str, kind: WatchEventKind) -> Option<SensitiveAlert> {
    if !kind.is_mutation() || kind == WatchEventKind::Revert {
        return None;
    }

    if kind == WatchEventKind::Delete {
        let extra = if let Some((_, _, detail)) = classify_path_sensitivity(rel_path) {
            format!("文件被删除（{detail}）")
        } else {
            "工作区文件被外部删除".to_string()
        };
        return Some(SensitiveAlert {
            severity: AlertSeverity::High,
            rule: "file_deleted".to_string(),
            reason: extra,
        });
    }

    classify_path_sensitivity(rel_path).map(|(severity, rule, reason)| SensitiveAlert {
        severity,
        rule: rule.to_string(),
        reason: reason.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_env_keys_manifests_and_deletions() {
        let env_alert = evaluate_sensitivity(".env.local", WatchEventKind::Modify).unwrap();
        assert_eq!(env_alert.severity, AlertSeverity::High);

        let key_alert = evaluate_sensitivity("certs/server.key", WatchEventKind::Create).unwrap();
        assert_eq!(key_alert.severity, AlertSeverity::High);

        let cargo_alert = evaluate_sensitivity("Cargo.toml", WatchEventKind::Modify).unwrap();
        assert_eq!(cargo_alert.severity, AlertSeverity::Medium);

        let del_alert = evaluate_sensitivity("src/lib.rs", WatchEventKind::Delete).unwrap();
        assert_eq!(del_alert.severity, AlertSeverity::High);

        assert!(evaluate_sensitivity("src/lib.rs", WatchEventKind::Modify).is_none());
        assert!(evaluate_sensitivity(".env", WatchEventKind::Read).is_none());
        assert!(evaluate_sensitivity(".env", WatchEventKind::Revert).is_none());
    }
}
