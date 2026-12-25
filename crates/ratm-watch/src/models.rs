//! Strongly-typed domain models for real-time workspace monitoring, diffing, DVR replay,
//! process attribution, hook ingestion, and conflict-checked manual reverts.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Category of real-time activity observed inside the watched folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchEventKind {
    Create,
    Modify,
    Delete,
    Read,
    Search,
    List,
    Tool,
    Revert,
}

impl WatchEventKind {
    #[must_use]
    pub const fn is_mutation(self) -> bool {
        matches!(
            self,
            Self::Create | Self::Modify | Self::Delete | Self::Revert
        )
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Modify => "modify",
            Self::Delete => "delete",
            Self::Read => "read",
            Self::Search => "search",
            Self::List => "list",
            Self::Tool => "tool",
            Self::Revert => "revert",
        }
    }
}

/// Origin channel that produced a watch event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchSource {
    Filesystem,
    Hook,
    RatmEngine,
    UserRevert,
}

/// Severity level for sensitive-file or destructive-change alerts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertSeverity {
    High,
    Medium,
}

/// Security or safety warning attached to a watch event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SensitiveAlert {
    pub severity: AlertSeverity,
    pub rule: String,
    pub reason: String,
}

/// Line operation inside a structured diff hunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
}

/// One line inside a unified diff hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line_no: Option<i64>,
    pub new_line_no: Option<i64>,
    pub text: String,
}

/// Contiguous changed hunk with surrounding context lines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    pub old_start: i64,
    pub old_lines: i64,
    pub new_start: i64,
    pub new_lines: i64,
    pub lines: Vec<DiffLine>,
}

/// Best-effort external or local AI agent process detected near the watched directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedAgent {
    pub pid: u32,
    pub name: String,
    pub kind: String,
    pub confidence: String,
    pub cwd: Option<String>,
    pub args_preview: String,
    pub last_seen: DateTime<Utc>,
}

/// File entry in the live workspace heatmap tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHeatEntry {
    pub rel_path: String,
    pub name: String,
    pub is_dir: bool,
    pub line_count: usize,
    pub byte_size: u64,
    pub is_binary: bool,
    pub is_sensitive: bool,
    pub touch_count: u32,
    pub lines_added: usize,
    pub lines_removed: usize,
    pub last_event_kind: Option<WatchEventKind>,
    pub last_event_id: Option<u64>,
    pub last_touched_at: Option<DateTime<Utc>>,
    pub current_sha256: Option<String>,
    pub modified_from_baseline: bool,
    pub deleted: bool,
}

/// Compact summary of one observed watch event (shown in the DVR timeline).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchEventSummary {
    pub id: u64,
    pub timestamp: DateTime<Utc>,
    pub kind: WatchEventKind,
    pub source: WatchSource,
    pub rel_path: String,
    pub focus_start_line: i64,
    pub focus_end_line: i64,
    pub lines_added: usize,
    pub lines_removed: usize,
    pub agent_name: String,
    pub agent_pid: Option<u32>,
    pub tool_name: Option<String>,
    pub summary: String,
    pub query: Option<String>,
    pub preview_line: String,
    pub alert: Option<SensitiveAlert>,
    pub before_sha256: Option<String>,
    pub after_sha256: Option<String>,
    pub can_revert: bool,
}

/// Full detail of a watch event including structured diff hunks and before/after lines for DVR replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchEventDetail {
    #[serde(flatten)]
    pub summary: WatchEventSummary,
    pub hunks: Vec<DiffHunk>,
    pub before_lines: Option<Vec<String>>,
    pub after_lines: Option<Vec<String>>,
    pub truncated: bool,
}

/// Aggregate session counters for the active single-folder watch session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchSessionStats {
    pub files_indexed: usize,
    pub truncated_index: bool,
    pub total_events: u64,
    pub alert_count: usize,
    pub modified_files_count: usize,
}

/// Snapshot returned by `GET /api/v1/watch/state` and `POST /api/v1/watch/start`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchStateResponse {
    pub active: bool,
    pub root_path: Option<String>,
    pub root_name: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub stats: WatchSessionStats,
    pub detected_agents: Vec<DetectedAgent>,
    pub files: Vec<FileHeatEntry>,
    pub recent_events: Vec<WatchEventSummary>,
    pub latest_event_detail: Option<WatchEventDetail>,
}

/// Response returned by `GET /api/v1/watch/file`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchFileViewResponse {
    pub rel_path: String,
    pub exists: bool,
    pub is_binary: bool,
    pub is_sensitive: bool,
    pub line_count: usize,
    pub current_sha256: Option<String>,
    pub baseline_sha256: Option<String>,
    pub modified_from_baseline: bool,
    pub lines: Vec<String>,
    pub baseline_diff_hunks: Vec<DiffHunk>,
    pub recent_events: Vec<WatchEventSummary>,
}

/// Real-time SSE stream envelope emitted by `WatchManager`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WatchStreamMessage {
    WatchEvent {
        event: Box<WatchEventDetail>,
        file_entry: Option<FileHeatEntry>,
        stats: WatchSessionStats,
    },
    AgentsUpdate {
        detected_agents: Vec<DetectedAgent>,
    },
    SessionReset {
        root_path: Option<String>,
        root_name: Option<String>,
    },
}

/// Target snapshot to restore during a manual user revert.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevertTarget {
    BeforeEvent,
    SessionBaseline,
}

/// Request payload for `POST /api/v1/watch/revert`.
#[derive(Debug, Clone, Deserialize)]
pub struct RevertRequest {
    pub rel_path: String,
    pub target: RevertTarget,
    #[serde(default)]
    pub event_id: Option<u64>,
    #[serde(default)]
    pub expected_current_sha256: Option<String>,
    #[serde(default)]
    pub force: bool,
}

/// Successful response for `POST /api/v1/watch/revert`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevertResponse {
    pub reverted: bool,
    pub rel_path: String,
    pub restored_sha256: Option<String>,
    pub deleted_file: bool,
    pub event: WatchEventDetail,
}

/// Conflict detail returned on HTTP 409 when live disk SHA-256 drifted before revert.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevertConflict {
    pub rel_path: String,
    pub expected_sha256: Option<String>,
    pub current_sha256: Option<String>,
    pub message: String,
}

/// Errors produced by `ratm-watch`.
#[derive(Debug, Error)]
pub enum WatchError {
    #[error("No folder is currently being watched")]
    NoActiveSession,

    #[error("Sandbox violation: {0}")]
    SandboxViolation(String),

    #[error("Not found: {0}")]
    NotFound(String),

    #[error("Invalid input: {0}")]
    InvalidInput(String),

    #[error("Revert conflict: {}", .0.message)]
    RevertConflict(Box<RevertConflict>),

    #[error("IO error: {0}")]
    Io(String),
}
