//! Pure domain layer for Reliable Agent Task Manager (`ratm`).
//!
//! Zero infrastructure dependencies (no SQLite, HTTP, filesystem tools, or CLI).

pub mod clock;
pub mod config;
pub mod enums;
pub mod errors;
pub mod faults;
pub mod ids;
pub mod llm;
pub mod metrics;
pub mod models;
pub mod redaction;
pub mod state_machine;
pub mod statechart;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
