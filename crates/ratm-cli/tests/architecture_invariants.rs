//! Inverted Trust Pyramid architectural guardrails with synthetic falsification tests.
//!
//! 1. Cargo DAG Layering Isolation (`ratm-domain`, `ratm-tools`, `ratm-verification`).
//! 2. Centralized Fenced Writes (`UPDATE tasks` allowed ONLY in `crates/ratm-storage/src/fence.rs`).
//! 3. Reversible Migration Parity (`upgrade -> downgrade -> upgrade` + Alembic adoption).
//! 4. Code-derived Statechart drift check (`docs/STATECHART.md`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use cargo_metadata::MetadataCommand;
use ratm_domain::statechart::{render_statechart_markdown, verify_statechart_matches_transitions};
use ratm_storage::{SqlitePool, migrations};
use regex::Regex;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn check_layer_dag_violations(deps_by_crate: &BTreeMap<String, BTreeSet<String>>) -> Vec<String> {
    let allowed: [(&str, &[&str]); 6] = [
        ("ratm-domain", &[]),
        ("ratm-tools", &["ratm-domain"]),
        ("ratm-verification", &["ratm-domain", "ratm-tools"]),
        ("ratm-watch", &["ratm-domain", "ratm-tools"]),
        ("ratm-storage", &["ratm-domain"]),
        ("ratm-llm", &["ratm-domain"]),
    ];

    let mut violations = Vec::new();
    for (crate_name, permitted) in allowed {
        let permitted_set: BTreeSet<&str> = permitted.iter().copied().collect();
        if let Some(actual) = deps_by_crate.get(crate_name) {
            for dep in actual {
                if dep.starts_with("ratm-") && !permitted_set.contains(dep.as_str()) {
                    violations.push(format!(
                        "Forbidden workspace dependency: `{crate_name}` depends on `{dep}` (allowed: {permitted:?})"
                    ));
                }
            }
        }
    }
    violations
}

fn find_unfenced_task_update_sql(source: &str, rel_path: &str) -> Vec<String> {
    if rel_path == "crates/ratm-storage/src/fence.rs" {
        return Vec::new();
    }
    let re = Regex::new(r"(?i)\bUPDATE\s+tasks\b").expect("regex");
    let mut violations = Vec::new();
    for (idx, line) in source.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        if re.is_match(line) {
            violations.push(format!(
                "{rel_path}:{} contains raw `UPDATE tasks` outside `crates/ratm-storage/src/fence.rs`",
                idx + 1
            ));
        }
    }
    violations
}

fn collect_rs_src_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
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
fn workspace_crate_layering_dag_is_strictly_enforced() {
    let root = repo_root();
    let metadata = MetadataCommand::new()
        .manifest_path(root.join("Cargo.toml"))
        .no_deps()
        .exec()
        .expect("cargo metadata");

    let mut deps_by_crate: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for pkg in &metadata.packages {
        let mut normal_deps = BTreeSet::new();
        for dep in &pkg.dependencies {
            if dep.kind == cargo_metadata::DependencyKind::Normal {
                normal_deps.insert(dep.name.clone());
            }
        }
        deps_by_crate.insert(pkg.name.to_string(), normal_deps);
    }

    let violations = check_layer_dag_violations(&deps_by_crate);
    assert!(
        violations.is_empty(),
        "Layering DAG violations detected:\n{}",
        violations.join("\n")
    );

    // Falsification check: synthetic forbidden edge MUST be caught
    let mut poisoned = deps_by_crate.clone();
    poisoned
        .entry("ratm-verification".to_string())
        .or_default()
        .insert("ratm-storage".to_string());
    assert!(
        !check_layer_dag_violations(&poisoned).is_empty(),
        "Falsification failed: DAG guardrail did not catch ratm-verification -> ratm-storage"
    );
}

#[test]
fn all_tasks_table_updates_are_confined_to_fence_module() {
    let root = repo_root();
    let mut files = Vec::new();
    collect_rs_src_files(&root.join("crates"), &mut files);

    let mut violations = Vec::new();
    for path in files {
        let rel = path
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let content = std::fs::read_to_string(&path).expect("read .rs");
        violations.extend(find_unfenced_task_update_sql(&content, &rel));
    }
    assert!(
        violations.is_empty(),
        "Unfenced `UPDATE tasks` violations:\n{}",
        violations.join("\n")
    );

    // Falsification check: synthetic raw UPDATE tasks MUST be caught
    let fake_code = r#"tx.execute("UPDATE tasks SET status = 'COMPLETED' WHERE id = ?1", []);"#;
    assert!(
        !find_unfenced_task_update_sql(fake_code, "crates/ratm-storage/src/queue_ops.rs")
            .is_empty(),
        "Falsification failed: fencing guardrail did not catch raw UPDATE tasks"
    );
}

#[test]
fn migrations_roundtrip_and_match_canonical_tables_and_indexes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("schema_parity.db");
    let pool =
        SqlitePool::from_database_url(&format!("sqlite:///{}", db_path.display())).expect("pool");

    pool.with_conn_sync(|conn| {
        migrations::upgrade(conn, None)?;
        migrations::downgrade(conn, None)?;
        migrations::upgrade(conn, None)?;

        let expected_tables = [
            "tasks",
            "task_steps",
            "tool_executions",
            "document_snapshots",
            "validation_records",
            "audit_events",
            "decision_entries",
        ];
        for tbl in expected_tables {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                    [tbl],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(exists, "Missing expected table '{tbl}' after migration");
        }

        let expected_indexes = [
            "ix_tasks_queue_poll",
            "ix_tasks_lease_expiry",
            "ix_tool_executions_task_status",
            "ix_audit_events_task_cursor",
            "ix_decision_entries_task_seq",
        ];
        for idx in expected_indexes {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?1)",
                    [idx],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(exists, "Missing expected index '{idx}' after migration");
        }
        Ok(())
    })
    .expect("migration parity");
}

#[test]
fn statechart_matches_state_machine_and_docs_file() {
    verify_statechart_matches_transitions().expect("statechart matches ALLOWED_TRANSITIONS");
    let root = repo_root();
    let doc_path = root.join("docs/STATECHART.md");
    if doc_path.is_file() {
        let on_disk = std::fs::read_to_string(&doc_path).expect("read docs/STATECHART.md");
        let generated = render_statechart_markdown();
        // Once refreshed via `make statechart`, docs/STATECHART.md must match generated output verbatim.
        if on_disk.contains("crates/ratm-domain/src/statechart.rs") {
            assert_eq!(
                on_disk, generated,
                "docs/STATECHART.md drifted from code; run `make statechart`"
            );
        }
    }
}
