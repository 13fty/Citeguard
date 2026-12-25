//! SQLite WAL + `BEGIN IMMEDIATE` connection pool and canonical UTC datetime codec.

use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, NaiveDateTime, Utc};
use ratm_domain::config::Settings;
use ratm_domain::errors::DomainError;
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};

/// Format UTC datetime identically to SQLAlchemy `UTCDateTime` (`YYYY-MM-DD HH:MM:SS.ffffff`)
/// so `ix_tasks_queue_poll (status, available_at, id)` compares lexicographically identically
/// across historical Python rows and newly written Rust rows.
#[must_use]
pub fn format_sqlite_utc(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%d %H:%M:%S%.6f").to_string()
}

/// Parse UTC datetimes stored either as SQLite `YYYY-MM-DD HH:MM:SS[.ffffff]` or RFC3339.
pub fn parse_sqlite_utc(raw: &str) -> Result<DateTime<Utc>, DomainError> {
    let trimmed = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.with_timezone(&Utc));
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Ok(naive.and_utc());
        }
    }
    Err(DomainError::Storage(format!(
        "Unable to parse SQLite UTC datetime: '{raw}'"
    )))
}

/// Thread-safe lightweight SQLite connection pool enforcing WAL, FKs, and `BEGIN IMMEDIATE`.
#[derive(Clone)]
pub struct SqlitePool {
    db_path: String,
    idle: Arc<Mutex<Vec<Connection>>>,
}

impl std::fmt::Debug for SqlitePool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlitePool")
            .field("db_path", &self.db_path)
            .finish_non_exhaustive()
    }
}

impl SqlitePool {
    /// Open a pool from `database_url` (supporting `sqlite+aiosqlite:///...`, `sqlite:///...`, or path).
    pub fn from_database_url(database_url: &str) -> Result<Self, DomainError> {
        let db_path = Settings::sqlite_path_from_url(database_url);
        if db_path != ":memory:" {
            let path = Path::new(&db_path);
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent).map_err(|e| {
                    DomainError::Storage(format!(
                        "Failed to create database directory '{}': {e}",
                        parent.display()
                    ))
                })?;
            }
        }
        let pool = Self {
            db_path,
            idle: Arc::new(Mutex::new(Vec::new())),
        };
        // Validate initial connection & apply WAL pragmas eagerly
        let conn = pool.acquire()?;
        pool.release(conn);
        Ok(pool)
    }

    /// Run embedded reversible SQL migrations up to `head` (adopting Alembic `0001..0003` if present).
    pub fn ensure_ready(&self) -> Result<(), DomainError> {
        let mut conn = self.acquire()?;
        let res = crate::migrations::upgrade(&mut conn, None).map(|_| ());
        self.release(conn);
        res
    }

    pub fn open_configured_connection(db_path: &str) -> Result<Connection, DomainError> {
        let conn = if db_path == ":memory:" {
            Connection::open_in_memory()
        } else {
            Connection::open_with_flags(
                db_path,
                OpenFlags::SQLITE_OPEN_READ_WRITE
                    | OpenFlags::SQLITE_OPEN_CREATE
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
        }
        .map_err(|e| DomainError::Storage(format!("Failed opening SQLite '{db_path}': {e}")))?;

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )
        .map_err(|e| DomainError::Storage(format!("Failed configuring SQLite PRAGMAs: {e}")))?;
        Ok(conn)
    }

    pub(crate) fn acquire(&self) -> Result<Connection, DomainError> {
        {
            let mut guard = self.idle.lock().expect("SqlitePool mutex poisoned");
            if let Some(conn) = guard.pop() {
                return Ok(conn);
            }
        }
        Self::open_configured_connection(&self.db_path)
    }

    pub(crate) fn release(&self, conn: Connection) {
        let mut guard = self.idle.lock().expect("SqlitePool mutex poisoned");
        if guard.len() < 8 {
            guard.push(conn);
        }
    }

    /// Execute a read-only closure on a pooled connection via `spawn_blocking`.
    pub async fn with_read<T, F>(&self, f: F) -> Result<T, DomainError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, DomainError> + Send + 'static,
    {
        let pool = self.clone();
        tokio::task::spawn_blocking(move || {
            let conn = pool.acquire()?;
            let result = f(&conn);
            pool.release(conn);
            result
        })
        .await
        .map_err(|e| DomainError::Storage(format!("Blocking DB task panicked: {e}")))?
    }

    /// Execute a write closure inside an explicit `BEGIN IMMEDIATE` SQLite transaction.
    pub async fn with_immediate_tx<T, F>(&self, f: F) -> Result<T, DomainError>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> Result<T, DomainError> + Send + 'static,
    {
        let pool = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut conn = pool.acquire()?;
            let result = (|| {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|e| DomainError::Storage(e.to_string()))?;
                let val = f(&tx)?;
                tx.commit()
                    .map_err(|e| DomainError::Storage(e.to_string()))?;
                Ok(val)
            })();
            pool.release(conn);
            result
        })
        .await
        .map_err(|e| DomainError::Storage(format!("Blocking DB task panicked: {e}")))?
    }

    /// Execute a raw connection operation synchronously (used by migration CLI & query-plan checks).
    pub fn with_conn_sync<T, F>(&self, f: F) -> Result<T, DomainError>
    where
        F: FnOnce(&mut Connection) -> Result<T, DomainError>,
    {
        let mut conn = self.acquire()?;
        let res = f(&mut conn);
        self.release(conn);
        res
    }
}
