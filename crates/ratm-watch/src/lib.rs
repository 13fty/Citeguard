//! Real-time single-folder agent activity watcher for `ratm`.
//!
//! Combines three sensing layers with zero `unsafe` code:
//! 1. Debounced OS filesystem watching (`notify`) + in-memory baseline + `similar` line diffs.
//! 2. Best-effort active AI agent process attribution (`ps` + targeted `lsof`).
//! 3. External agent hook ingestion (canonical JSON & Claude Code raw hooks) + RATM engine hooks.

pub mod diff;
pub mod hook;
pub mod ignore;
pub mod manager;
pub mod models;
pub mod process;
pub mod sensitive;

pub use manager::WatchManager;
pub use models::*;
