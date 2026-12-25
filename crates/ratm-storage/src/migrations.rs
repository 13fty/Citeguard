//! Embedded reversible SQL migrations (`0001..0003`) with seamless Alembic adoption.

use std::collections::HashSet;

use chrono::Utc;
use ratm_domain::errors::DomainError;
use rusqlite::{Connection, TransactionBehavior};

pub struct Migration {
    pub version: &'static str,
    pub up_sql: &'static str,
    pub down_sql: &'static str,
}

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: "0001_initial_schema",
        up_sql: include_str!("../migrations/0001_initial_schema.up.sql"),
        down_sql: include_str!("../migrations/0001_initial_schema.down.sql"),
    },
    Migration {
        version: "0002_research_plan_and_cli_trust",
        up_sql: include_str!("../migrations/0002_research_plan_and_cli_trust.up.sql"),
        down_sql: include_str!("../migrations/0002_research_plan_and_cli_trust.down.sql"),
    },
    Migration {
        version: "0003_critic_and_decisions_ledger",
        up_sql: include_str!("../migrations/0003_critic_and_decisions_ledger.up.sql"),
        down_sql: include_str!("../migrations/0003_critic_and_decisions_ledger.down.sql"),
    },
];

fn ensure_tracking_table(conn: &mut Connection) -> Result<(), DomainError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| DomainError::Storage(e.to_string()))?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS _ratm_migrations (
            version VARCHAR(64) NOT NULL PRIMARY KEY,
            applied_at DATETIME NOT NULL
        );",
    )
    .map_err(|e| DomainError::Storage(e.to_string()))?;

    // Adopt existing Alembic state cleanly if upgrading an existing Python ratm.db
    let applied_count: i64 = tx
        .query_row("SELECT COUNT(*) FROM _ratm_migrations", [], |r| r.get(0))
        .map_err(|e| DomainError::Storage(e.to_string()))?;
    if applied_count == 0 {
        let has_alembic: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='alembic_version')",
                [],
                |r| r.get(0),
            )
            .map_err(|e| DomainError::Storage(e.to_string()))?;
        if has_alembic {
            let alembic_ver: Option<String> = tx
                .query_row("SELECT version_num FROM alembic_version LIMIT 1", [], |r| {
                    r.get(0)
                })
                .ok();
            if let Some(ver) = alembic_ver {
                let now_str = crate::connection::format_sqlite_utc(Utc::now());
                for m in MIGRATIONS {
                    tx.execute(
                        "INSERT OR IGNORE INTO _ratm_migrations (version, applied_at) VALUES (?1, ?2)",
                        rusqlite::params![m.version, now_str],
                    )
                    .map_err(|e| DomainError::Storage(e.to_string()))?;
                    if m.version == ver {
                        break;
                    }
                }
            }
        }
    }

    tx.commit()
        .map_err(|e| DomainError::Storage(e.to_string()))?;
    Ok(())
}

/// Return currently applied migration versions in chronological order.
pub fn applied_versions(conn: &mut Connection) -> Result<Vec<String>, DomainError> {
    ensure_tracking_table(conn)?;
    let mut stmt = conn
        .prepare("SELECT version FROM _ratm_migrations ORDER BY version ASC")
        .map_err(|e| DomainError::Storage(e.to_string()))?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| DomainError::Storage(e.to_string()))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| DomainError::Storage(e.to_string()))?);
    }
    Ok(out)
}

/// Apply all pending migrations up to `target` (or `"head"` when `None`).
pub fn upgrade(conn: &mut Connection, target: Option<&str>) -> Result<Vec<String>, DomainError> {
    ensure_tracking_table(conn)?;
    let existing: HashSet<String> = applied_versions(conn)?.into_iter().collect();
    let target_ver = target.filter(|t| *t != "head");

    let mut newly_applied = Vec::new();
    for m in MIGRATIONS {
        if !existing.contains(m.version) {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| DomainError::Storage(e.to_string()))?;
            tx.execute_batch(m.up_sql).map_err(|e| {
                DomainError::Storage(format!("Migration {} upgrade failed: {e}", m.version))
            })?;
            let now_str = crate::connection::format_sqlite_utc(Utc::now());
            tx.execute(
                "INSERT INTO _ratm_migrations (version, applied_at) VALUES (?1, ?2)",
                rusqlite::params![m.version, now_str],
            )
            .map_err(|e| DomainError::Storage(e.to_string()))?;
            tx.commit()
                .map_err(|e| DomainError::Storage(e.to_string()))?;
            newly_applied.push(m.version.to_string());
        }
        if target_ver == Some(m.version) {
            break;
        }
    }
    Ok(newly_applied)
}

/// Roll back applied migrations down to `target` (or `"base"` to roll back all).
pub fn downgrade(conn: &mut Connection, target: Option<&str>) -> Result<Vec<String>, DomainError> {
    ensure_tracking_table(conn)?;
    let existing: HashSet<String> = applied_versions(conn)?.into_iter().collect();
    let stop_at = target.filter(|t| *t != "base");

    let mut rolled_back = Vec::new();
    for m in MIGRATIONS.iter().rev() {
        if stop_at == Some(m.version) {
            break;
        }
        if existing.contains(m.version) {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| DomainError::Storage(e.to_string()))?;
            tx.execute_batch(m.down_sql).map_err(|e| {
                DomainError::Storage(format!("Migration {} downgrade failed: {e}", m.version))
            })?;
            tx.execute(
                "DELETE FROM _ratm_migrations WHERE version = ?1",
                rusqlite::params![m.version],
            )
            .map_err(|e| DomainError::Storage(e.to_string()))?;
            tx.commit()
                .map_err(|e| DomainError::Storage(e.to_string()))?;
            rolled_back.push(m.version.to_string());
        }
    }
    Ok(rolled_back)
}
