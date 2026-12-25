//! Fenced durable SQLite (`WAL` + `BEGIN IMMEDIATE`) storage layer and reversible migrations.

pub mod connection;
pub mod execution_ops;
mod fence;
pub mod migrations;
pub mod queue_ops;
pub mod records;
pub mod repository;

#[cfg(test)]
mod formal_tests;

pub use connection::SqlitePool;
pub use execution_ops::FinalizeSubmitParams;
pub use records::{
    AuditEventRecord, CANONICAL_POLL_SQL, ClaimedLease, PdfSnapshotInput, PersistedStepRecord,
    PersistedToolRecord, PersistedValidationRecord, PlannedToolCallInput,
};
pub use repository::TaskRepository;
