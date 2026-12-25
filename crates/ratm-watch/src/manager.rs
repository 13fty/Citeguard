//! Stateful single-folder real-time watch engine coordinating FSEvents, line diffing,
//! process attribution, hook/RATM ingestion, DVR replay, and SHA-256 guarded reverts.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use ratm_domain::config::Settings;
use ratm_tools::corpus_tools::split_text_lines;
use ratm_tools::sandbox::WorkspaceSandbox;
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::diff::compute_line_diff;
use crate::hook::parse_hook_payload;
use crate::ignore::{MAX_INDEXED_FILES, MAX_SNAPSHOT_BYTES, WatchIgnoreMatcher, is_likely_binary};
use crate::models::{
    DetectedAgent, FileHeatEntry, RevertConflict, RevertRequest, RevertResponse, RevertTarget,
    WatchError, WatchEventDetail, WatchEventKind, WatchEventSummary, WatchFileViewResponse,
    WatchSessionStats, WatchSource, WatchStateResponse, WatchStreamMessage,
};
use crate::process::detect_active_agents;
use crate::sensitive::{evaluate_sensitivity, is_sensitive_path};

const MAX_HISTORY_EVENTS: usize = 500;
const MAX_SNAPSHOT_MEMORY_BYTES: usize = 64 * 1024 * 1024;
const DEBOUNCE_WINDOW: Duration = Duration::from_millis(120);
const AGENT_SCAN_INTERVAL: Duration = Duration::from_millis(2500);
const SELF_WRITE_SUPPRESS_TTL: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
struct TrackedFile {
    rel_path: String,
    name: String,
    is_binary: bool,
    is_sensitive: bool,
    byte_size: u64,
    line_count: usize,
    baseline_content: Option<Arc<String>>,
    baseline_sha256: Option<String>,
    current_content: Option<Arc<String>>,
    current_sha256: Option<String>,
    touch_count: u32,
    lines_added: usize,
    lines_removed: usize,
    last_event_kind: Option<WatchEventKind>,
    last_event_id: Option<u64>,
    last_touched_at: Option<DateTime<Utc>>,
    deleted: bool,
}

impl TrackedFile {
    fn modified_from_baseline(&self) -> bool {
        self.baseline_sha256 != self.current_sha256
    }

    fn to_heat_entry(&self) -> FileHeatEntry {
        FileHeatEntry {
            rel_path: self.rel_path.clone(),
            name: self.name.clone(),
            is_dir: false,
            line_count: self.line_count,
            byte_size: self.byte_size,
            is_binary: self.is_binary,
            is_sensitive: self.is_sensitive,
            touch_count: self.touch_count,
            lines_added: self.lines_added,
            lines_removed: self.lines_removed,
            last_event_kind: self.last_event_kind,
            last_event_id: self.last_event_id,
            last_touched_at: self.last_touched_at,
            current_sha256: self.current_sha256.clone(),
            modified_from_baseline: self.modified_from_baseline(),
            deleted: self.deleted,
        }
    }
}

#[derive(Debug, Clone)]
struct StoredEvent {
    detail: WatchEventDetail,
    before_content: Option<Arc<String>>,
    approx_bytes: usize,
}

struct ActiveSession {
    session_id: u64,
    root: PathBuf,
    root_name: String,
    started_at: DateTime<Utc>,
    sandbox: WorkspaceSandbox,
    ignore: WatchIgnoreMatcher,
    files: BTreeMap<String, TrackedFile>,
    truncated_index: bool,
    events: VecDeque<StoredEvent>,
    next_event_id: u64,
    total_events: u64,
    alert_count: usize,
    snapshot_bytes: usize,
    detected_agents: Vec<DetectedAgent>,
    suppressed_writes: HashMap<String, (Option<String>, Instant)>,
    cancel: CancellationToken,
    _watcher: Option<RecommendedWatcher>,
}

impl ActiveSession {
    fn stats(&self) -> WatchSessionStats {
        let modified_files_count = self
            .files
            .values()
            .filter(|f| f.modified_from_baseline() || f.deleted)
            .count();
        WatchSessionStats {
            files_indexed: self.files.len(),
            truncated_index: self.truncated_index,
            total_events: self.total_events,
            alert_count: self.alert_count,
            modified_files_count,
        }
    }

    fn best_agent_attribution(&self) -> (String, Option<u32>) {
        if let Some(best) = self.detected_agents.first() {
            (best.name.clone(), Some(best.pid))
        } else {
            ("External Agent / Local Edit".to_string(), None)
        }
    }

    fn push_event(&mut self, detail: WatchEventDetail, before_content: Option<Arc<String>>) {
        let approx_bytes =
            estimate_detail_bytes(&detail) + before_content.as_ref().map_or(0, |s| s.len());
        self.total_events += 1;
        if detail.summary.alert.is_some() {
            self.alert_count += 1;
        }
        self.snapshot_bytes += approx_bytes;
        self.events.push_back(StoredEvent {
            detail,
            before_content,
            approx_bytes,
        });

        while self.events.len() > MAX_HISTORY_EVENTS {
            if let Some(popped) = self.events.pop_front() {
                self.snapshot_bytes = self.snapshot_bytes.saturating_sub(popped.approx_bytes);
            }
        }

        // Enforce memory cap by stripping full before/after line arrays from oldest events
        // while keeping compact summaries and diff hunks intact.
        if self.snapshot_bytes > MAX_SNAPSHOT_MEMORY_BYTES {
            for ev in &mut self.events {
                if self.snapshot_bytes <= MAX_SNAPSHOT_MEMORY_BYTES {
                    break;
                }
                let mut reclaimed = 0usize;
                if let Some(lines) = ev.detail.before_lines.take() {
                    reclaimed += lines.iter().map(String::len).sum::<usize>();
                }
                if let Some(lines) = ev.detail.after_lines.take() {
                    reclaimed += lines.iter().map(String::len).sum::<usize>();
                }
                if reclaimed > 0 {
                    ev.approx_bytes = ev.approx_bytes.saturating_sub(reclaimed);
                    self.snapshot_bytes = self.snapshot_bytes.saturating_sub(reclaimed);
                }
            }
        }
    }

    fn to_state_response(&self) -> WatchStateResponse {
        let mut files: Vec<FileHeatEntry> = self
            .files
            .values()
            .map(TrackedFile::to_heat_entry)
            .collect();
        files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

        let recent_events: Vec<WatchEventSummary> = self
            .events
            .iter()
            .rev()
            .map(|e| e.detail.summary.clone())
            .collect();
        let latest_event_detail = self.events.back().map(|e| e.detail.clone());

        WatchStateResponse {
            active: true,
            root_path: Some(self.root.to_string_lossy().into_owned()),
            root_name: Some(self.root_name.clone()),
            started_at: Some(self.started_at),
            stats: self.stats(),
            detected_agents: self.detected_agents.clone(),
            files,
            recent_events,
            latest_event_detail,
        }
    }
}

/// Thread-safe manager owning the active single-folder watch session and live SSE broadcast bus.
#[derive(Clone)]
pub struct WatchManager {
    inner: Arc<Mutex<WatchManagerInner>>,
    tx: broadcast::Sender<WatchStreamMessage>,
}

struct WatchManagerInner {
    next_session_id: u64,
    session: Option<ActiveSession>,
}

impl Default for WatchManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WatchManager {
    #[must_use]
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(256);
        Self {
            inner: Arc::new(Mutex::new(WatchManagerInner {
                next_session_id: 1,
                session: None,
            })),
            tx,
        }
    }

    /// Subscribe to real-time watch stream events (FS diffs, hooks, RATM reads, agent radar).
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<WatchStreamMessage> {
        self.tx.subscribe()
    }

    /// Return the canonical path of the currently watched folder, if active.
    #[must_use]
    pub fn active_root(&self) -> Option<PathBuf> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.session.as_ref().map(|s| s.root.clone())
    }

    /// Return `true` iff `candidate` canonically matches the currently watched root directory.
    #[must_use]
    pub fn matches_active_root(&self, candidate: &Path) -> bool {
        let Ok(canon) = candidate.canonicalize() else {
            return false;
        };
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.session.as_ref().is_some_and(|s| s.root == canon)
    }

    /// Snapshot current watch state for `GET /api/v1/watch/state`.
    #[must_use]
    pub fn state_snapshot(&self) -> WatchStateResponse {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &guard.session {
            Some(sess) => sess.to_state_response(),
            None => empty_state_response(),
        }
    }

    /// Start (or switch to) watching `root`, resetting the ephemeral in-memory session cleanly.
    pub async fn start_watching(&self, root: PathBuf) -> Result<WatchStateResponse, WatchError> {
        let dummy_settings = Settings::default();
        let sandbox = WorkspaceSandbox::new(&root, &dummy_settings, false)
            .map_err(|e| WatchError::SandboxViolation(e.to_string()))?;
        let canon_root = sandbox.root().to_path_buf();
        let root_name = canon_root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("workspace")
            .to_string();

        // Perform initial folder indexing and first process attribution scan off the async reactor.
        let root_for_scan = canon_root.clone();
        let sandbox_for_scan = sandbox.clone();
        let (ignore, files, truncated_index, initial_agents) =
            tokio::task::spawn_blocking(move || {
                let ignore = WatchIgnoreMatcher::from_root(&root_for_scan);
                let (files, truncated) =
                    index_workspace(&root_for_scan, &sandbox_for_scan, &ignore);
                let agents = detect_active_agents(&root_for_scan);
                (ignore, files, truncated, agents)
            })
            .await
            .map_err(|e| WatchError::Io(format!("Initial workspace scan failed: {e}")))?;

        let (fs_tx, fs_rx) = mpsc::unbounded_channel::<Vec<PathBuf>>();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if let Ok(event) = res
                && !event.paths.is_empty()
            {
                let _ = fs_tx.send(event.paths);
            }
        })
        .map_err(|e| WatchError::Io(format!("Failed to initialize OS file watcher: {e}")))?;

        watcher
            .watch(&canon_root, RecursiveMode::Recursive)
            .map_err(|e| {
                WatchError::Io(format!("Failed to watch '{}': {e}", canon_root.display()))
            })?;

        let cancel = CancellationToken::new();
        let (session_id, response) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(old) = guard.session.take() {
                old.cancel.cancel();
            }
            let sid = guard.next_session_id;
            guard.next_session_id += 1;

            let session = ActiveSession {
                session_id: sid,
                root: canon_root.clone(),
                root_name: root_name.clone(),
                started_at: Utc::now(),
                sandbox,
                ignore,
                files,
                truncated_index,
                events: VecDeque::new(),
                next_event_id: 1,
                total_events: 0,
                alert_count: 0,
                snapshot_bytes: 0,
                detected_agents: initial_agents,
                suppressed_writes: HashMap::new(),
                cancel: cancel.clone(),
                _watcher: Some(watcher),
            };
            let resp = session.to_state_response();
            guard.session = Some(session);
            (sid, resp)
        };

        let _ = self.tx.send(WatchStreamMessage::SessionReset {
            root_path: Some(canon_root.to_string_lossy().into_owned()),
            root_name: Some(root_name),
        });

        // Spawn debounced FS reconciliation task.
        let mgr_fs = self.clone();
        let cancel_fs = cancel.clone();
        tokio::spawn(async move {
            mgr_fs.run_fs_debouncer(session_id, fs_rx, cancel_fs).await;
        });

        // Spawn periodic best-effort process attribution radar task.
        let mgr_proc = self.clone();
        let root_proc = canon_root;
        let cancel_proc = cancel;
        tokio::spawn(async move {
            mgr_proc
                .run_agent_radar(session_id, root_proc, cancel_proc)
                .await;
        });

        Ok(response)
    }

    /// Stop watching the active folder and clear ephemeral session memory.
    pub fn stop_watching(&self) -> WatchStateResponse {
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(old) = guard.session.take() {
                old.cancel.cancel();
            }
        }
        let _ = self.tx.send(WatchStreamMessage::SessionReset {
            root_path: None,
            root_name: None,
        });
        empty_state_response()
    }

    /// Fetch full detail (structured diff hunks + before/after lines) of a recorded event for DVR replay.
    #[must_use]
    pub fn get_event_detail(&self, event_id: u64) -> Option<WatchEventDetail> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let sess = guard.session.as_ref()?;
        sess.events
            .iter()
            .find(|e| e.detail.summary.id == event_id)
            .map(|e| e.detail.clone())
    }

    /// Read current live content, baseline diff hunks, and recent events for a single file.
    pub fn read_file_view(&self, rel_path: &str) -> Result<WatchFileViewResponse, WatchError> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let sess = guard.session.as_ref().ok_or(WatchError::NoActiveSession)?;
        let resolved = sess
            .sandbox
            .resolve_relative_path(rel_path)
            .map_err(|e| WatchError::SandboxViolation(e.to_string()))?;
        let canonical_rel = sess
            .sandbox
            .to_relative_posix(&resolved)
            .map_err(|e| WatchError::SandboxViolation(e.to_string()))?;

        let tracked = sess.files.get(&canonical_rel);
        let recent_events: Vec<WatchEventSummary> = sess
            .events
            .iter()
            .rev()
            .filter(|e| e.detail.summary.rel_path == canonical_rel)
            .take(50)
            .map(|e| e.detail.summary.clone())
            .collect();

        if !resolved.is_file() {
            let baseline_sha = tracked.and_then(|t| t.baseline_sha256.clone());
            let baseline_diff_hunks = tracked
                .and_then(|t| t.baseline_content.as_deref())
                .map(|base| compute_line_diff(base, "", 3).hunks)
                .unwrap_or_default();
            return Ok(WatchFileViewResponse {
                rel_path: canonical_rel.clone(),
                exists: false,
                is_binary: tracked.is_some_and(|t| t.is_binary),
                is_sensitive: is_sensitive_path(&canonical_rel),
                line_count: 0,
                current_sha256: None,
                baseline_sha256: baseline_sha,
                modified_from_baseline: tracked.is_some_and(|t| t.baseline_sha256.is_some()),
                lines: Vec::new(),
                baseline_diff_hunks,
                recent_events,
            });
        }

        let meta = std::fs::metadata(&resolved)
            .map_err(|e| WatchError::Io(format!("Unable to stat '{canonical_rel}': {e}")))?;
        if meta.len() > MAX_SNAPSHOT_BYTES {
            return Ok(WatchFileViewResponse {
                rel_path: canonical_rel.clone(),
                exists: true,
                is_binary: true,
                is_sensitive: is_sensitive_path(&canonical_rel),
                line_count: 0,
                current_sha256: tracked.and_then(|t| t.current_sha256.clone()),
                baseline_sha256: tracked.and_then(|t| t.baseline_sha256.clone()),
                modified_from_baseline: tracked.is_some_and(TrackedFile::modified_from_baseline),
                lines: vec![format!(
                    "[文件体积 {} 字节，超过实时预览上限 ({} MiB)]",
                    meta.len(),
                    MAX_SNAPSHOT_BYTES / (1024 * 1024)
                )],
                baseline_diff_hunks: Vec::new(),
                recent_events,
            });
        }

        let bytes = std::fs::read(&resolved)
            .map_err(|e| WatchError::Io(format!("Unable to read '{canonical_rel}': {e}")))?;
        let current_sha = sha256_hex(&bytes);
        let binary = is_likely_binary(&bytes);
        let (lines, baseline_diff_hunks) = if binary {
            (vec!["[二进制文件，跳过文本行渲染]".to_string()], Vec::new())
        } else {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let lines = split_text_lines(&text);
            let base = tracked
                .and_then(|t| t.baseline_content.as_deref())
                .map(String::as_str)
                .unwrap_or("");
            let hunks = if tracked
                .and_then(|t| t.baseline_sha256.as_deref())
                .is_some_and(|b| b == current_sha)
            {
                Vec::new()
            } else {
                compute_line_diff(base, &text, 3).hunks
            };
            (lines, hunks)
        };

        let baseline_sha = tracked.and_then(|t| t.baseline_sha256.clone());
        let modified = baseline_sha.as_deref() != Some(current_sha.as_str());

        Ok(WatchFileViewResponse {
            rel_path: canonical_rel.clone(),
            exists: true,
            is_binary: binary,
            is_sensitive: is_sensitive_path(&canonical_rel),
            line_count: lines.len(),
            current_sha256: Some(current_sha),
            baseline_sha256: baseline_sha,
            modified_from_baseline: modified,
            lines,
            baseline_diff_hunks,
            recent_events,
        })
    }

    /// Layer-3 external agent hook ingestion (canonical JSON or raw Claude Code stdin JSON).
    pub fn ingest_hook_json(
        &self,
        raw: &serde_json::Value,
    ) -> Result<Option<WatchEventDetail>, WatchError> {
        let parsed = parse_hook_payload(raw).map_err(WatchError::InvalidInput)?;
        self.ingest_external_activity(
            WatchSource::Hook,
            &parsed.agent_name,
            parsed.kind,
            parsed.file_path.as_deref(),
            parsed.start_line,
            parsed.end_line,
            parsed.tool_name.as_deref(),
            &parsed.summary,
            parsed.query.as_deref(),
        )
    }

    /// Stream live RATM engine tool invocations (`read_file`, `search_files`, `list_dir`, etc.)
    /// directly into the Live Monitor Spotlight Viewport when the task targets the watched folder.
    #[allow(clippy::too_many_arguments)]
    pub fn ingest_ratm_tool_activity(
        &self,
        workspace_root: &str,
        tool_name: &str,
        phase: &str,
        source_path: Option<&str>,
        start_line: Option<i64>,
        end_line: Option<i64>,
        query: Option<&str>,
        summary: &str,
    ) {
        if !self.matches_active_root(Path::new(workspace_root)) {
            return;
        }
        let kind = match tool_name {
            "read_file" | "read_file_lines" | "read_pdf_page" => WatchEventKind::Read,
            "search_files" | "search_corpus" => WatchEventKind::Search,
            "list_dir" => WatchEventKind::List,
            _ => WatchEventKind::Tool,
        };
        let label = format!("RATM Research Agent ({phase})");
        let start = start_line.unwrap_or(1).max(1);
        let end = end_line.unwrap_or(start).max(start);
        let _ = self.ingest_external_activity(
            WatchSource::RatmEngine,
            &label,
            kind,
            source_path,
            start,
            end,
            Some(tool_name),
            summary,
            query,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn ingest_external_activity(
        &self,
        source: WatchSource,
        agent_name: &str,
        kind: WatchEventKind,
        raw_file_path: Option<&str>,
        start_line: i64,
        end_line: i64,
        tool_name: Option<&str>,
        summary: &str,
        query: Option<&str>,
    ) -> Result<Option<WatchEventDetail>, WatchError> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let sess = guard.session.as_mut().ok_or(WatchError::NoActiveSession)?;

        let rel_path = match raw_file_path {
            Some(fp) => match normalize_hook_path(&sess.sandbox, fp) {
                Some(rel) => rel,
                None => {
                    // Activity targets a file outside the currently watched folder -> ignore cleanly
                    return Ok(None);
                }
            },
            None => ".".to_string(),
        };

        // Load current lines from memory index (or disk if readable) so the Spotlight Viewport
        // can highlight the exact read/search line range immediately.
        let (after_lines, after_sha, preview_line) = if rel_path != "." {
            let text_opt = sess
                .files
                .get(&rel_path)
                .and_then(|f| f.current_content.clone())
                .or_else(|| {
                    sess.sandbox
                        .resolve_relative_path(&rel_path)
                        .ok()
                        .and_then(|p| read_bounded_text(&p).ok().flatten())
                        .map(Arc::new)
                });
            if let Some(text) = text_opt {
                let lines = split_text_lines(&text);
                let idx = (start_line.max(1) as usize).saturating_sub(1);
                let preview = lines
                    .get(idx)
                    .map(|s| s.trim().chars().take(120).collect::<String>())
                    .unwrap_or_else(|| summary.to_string());
                let sha = sess
                    .files
                    .get(&rel_path)
                    .and_then(|f| f.current_sha256.clone());
                (Some(lines), sha, preview)
            } else {
                (None, None, summary.to_string())
            }
        } else {
            (None, None, summary.to_string())
        };

        let event_id = sess.next_event_id;
        sess.next_event_id += 1;
        let now = Utc::now();

        let file_entry = if rel_path != "." {
            if let Some(entry) = sess.files.get_mut(&rel_path) {
                entry.touch_count += 1;
                entry.last_event_kind = Some(kind);
                entry.last_event_id = Some(event_id);
                entry.last_touched_at = Some(now);
                Some(entry.to_heat_entry())
            } else {
                None
            }
        } else {
            None
        };

        let detail = WatchEventDetail {
            summary: WatchEventSummary {
                id: event_id,
                timestamp: now,
                kind,
                source,
                rel_path: rel_path.clone(),
                focus_start_line: start_line.max(1),
                focus_end_line: end_line.max(start_line.max(1)),
                lines_added: 0,
                lines_removed: 0,
                agent_name: agent_name.to_string(),
                agent_pid: None,
                tool_name: tool_name.map(ToString::to_string),
                summary: summary.to_string(),
                query: query.map(ToString::to_string),
                preview_line,
                alert: None,
                before_sha256: after_sha.clone(),
                after_sha256: after_sha,
                can_revert: false,
            },
            hunks: Vec::new(),
            before_lines: None,
            after_lines,
            truncated: false,
        };

        sess.push_event(detail.clone(), None);
        let stats = sess.stats();
        drop(guard);

        let _ = self.tx.send(WatchStreamMessage::WatchEvent {
            event: Box::new(detail.clone()),
            file_entry,
            stats,
        });

        Ok(Some(detail))
    }

    /// Explicitly triggered user rollback of a file to its pre-event or session-baseline snapshot,
    /// with live disk SHA-256 conflict detection and FSEvents self-write echo suppression.
    pub fn revert_file(&self, req: RevertRequest) -> Result<RevertResponse, WatchError> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let sess = guard.session.as_mut().ok_or(WatchError::NoActiveSession)?;

        let resolved = sess
            .sandbox
            .resolve_relative_path(&req.rel_path)
            .map_err(|e| WatchError::SandboxViolation(e.to_string()))?;
        let canonical_rel = sess
            .sandbox
            .to_relative_posix(&resolved)
            .map_err(|e| WatchError::SandboxViolation(e.to_string()))?;

        // 1. Inspect current live disk state for SHA-256 drift protection.
        let (live_content, live_sha) = if resolved.is_file() {
            let bytes = std::fs::read(&resolved)
                .map_err(|e| WatchError::Io(format!("Unable to read '{canonical_rel}': {e}")))?;
            let sha = sha256_hex(&bytes);
            let txt = if is_likely_binary(&bytes) {
                return Err(WatchError::InvalidInput(
                    "Binary files cannot be text-reverted".to_string(),
                ));
            } else {
                String::from_utf8_lossy(&bytes).into_owned()
            };
            (Some(txt), Some(sha))
        } else {
            (None, None)
        };

        if !req.force
            && let Some(ref expected) = req.expected_current_sha256
            && live_sha.as_deref() != Some(expected.as_str())
        {
            return Err(WatchError::RevertConflict(Box::new(RevertConflict {
                rel_path: canonical_rel,
                expected_sha256: Some(expected.clone()),
                current_sha256: live_sha,
                message: "文件在快照之后已被再次修改，存在并发冲突。请确认是否强制覆盖回滚。"
                    .to_string(),
            })));
        }

        // 2. Resolve target snapshot content (`Option<Arc<String>>`; `None` means file did not exist).
        let target_content: Option<Arc<String>> = match req.target {
            RevertTarget::SessionBaseline => {
                let tracked = sess.files.get(&canonical_rel).ok_or_else(|| {
                    WatchError::NotFound(format!("No baseline tracked for '{canonical_rel}'"))
                })?;
                tracked.baseline_content.clone()
            }
            RevertTarget::BeforeEvent => {
                let target_event = if let Some(eid) = req.event_id {
                    sess.events
                        .iter()
                        .find(|e| {
                            e.detail.summary.id == eid && e.detail.summary.rel_path == canonical_rel
                        })
                        .ok_or_else(|| {
                            WatchError::NotFound(format!(
                                "Event #{eid} not found for '{canonical_rel}'"
                            ))
                        })?
                } else {
                    sess.events
                        .iter()
                        .rev()
                        .find(|e| {
                            e.detail.summary.rel_path == canonical_rel
                                && e.detail.summary.can_revert
                        })
                        .ok_or_else(|| {
                            WatchError::NotFound(format!(
                                "No revertible event found for '{canonical_rel}'"
                            ))
                        })?
                };
                if !target_event.detail.summary.can_revert {
                    return Err(WatchError::InvalidInput(
                        "Selected event is not a revertible text mutation".to_string(),
                    ));
                }
                target_event.before_content.clone()
            }
        };

        // 3. Apply revert on disk and register self-write suppression so FSEvents won't echo it.
        let (restored_sha, deleted_file, after_str) = match &target_content {
            Some(content) => {
                if let Some(parent) = resolved.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        WatchError::Io(format!("Unable to recreate parent directory: {e}"))
                    })?;
                }
                let sha = sha256_hex(content.as_bytes());
                sess.suppressed_writes.insert(
                    canonical_rel.clone(),
                    (Some(sha.clone()), Instant::now() + SELF_WRITE_SUPPRESS_TTL),
                );
                std::fs::write(&resolved, content.as_bytes()).map_err(|e| {
                    WatchError::Io(format!("Unable to write reverted '{canonical_rel}': {e}"))
                })?;
                (Some(sha), false, content.as_str().to_string())
            }
            None => {
                sess.suppressed_writes.insert(
                    canonical_rel.clone(),
                    (None, Instant::now() + SELF_WRITE_SUPPRESS_TTL),
                );
                if resolved.is_file() {
                    std::fs::remove_file(&resolved).map_err(|e| {
                        WatchError::Io(format!(
                            "Unable to remove newly created '{canonical_rel}': {e}"
                        ))
                    })?;
                }
                (None, true, String::new())
            }
        };

        let before_str = live_content.unwrap_or_default();
        let diff = compute_line_diff(&before_str, &after_str, 3);
        let event_id = sess.next_event_id;
        sess.next_event_id += 1;
        let now = Utc::now();

        let file_entry = update_tracked_after_revert(
            &mut sess.files,
            &canonical_rel,
            target_content.clone(),
            restored_sha.clone(),
            deleted_file,
            event_id,
            now,
        );

        let target_label = match req.target {
            RevertTarget::BeforeEvent => "变更前快照",
            RevertTarget::SessionBaseline => "打开文件夹前基线",
        };
        let detail = WatchEventDetail {
            summary: WatchEventSummary {
                id: event_id,
                timestamp: now,
                kind: WatchEventKind::Revert,
                source: WatchSource::UserRevert,
                rel_path: canonical_rel.clone(),
                focus_start_line: diff.focus_start_line,
                focus_end_line: diff.focus_end_line,
                lines_added: diff.lines_added,
                lines_removed: diff.lines_removed,
                agent_name: "User (Manual Revert)".to_string(),
                agent_pid: None,
                tool_name: Some("revert".to_string()),
                summary: format!("人工回滚至{target_label} · {canonical_rel}"),
                query: None,
                preview_line: if diff.preview_line.is_empty() {
                    format!("Reverted {canonical_rel}")
                } else {
                    diff.preview_line
                },
                alert: None,
                before_sha256: live_sha,
                after_sha256: restored_sha.clone(),
                can_revert: true,
            },
            hunks: diff.hunks,
            before_lines: Some(split_text_lines(&before_str)),
            after_lines: if deleted_file {
                None
            } else {
                Some(split_text_lines(&after_str))
            },
            truncated: diff.truncated,
        };

        let prev_arc = if before_str.is_empty() && deleted_file {
            None
        } else {
            Some(Arc::new(before_str))
        };
        sess.push_event(detail.clone(), prev_arc);
        let stats = sess.stats();
        drop(guard);

        let _ = self.tx.send(WatchStreamMessage::WatchEvent {
            event: Box::new(detail.clone()),
            file_entry: Some(file_entry),
            stats,
        });

        Ok(RevertResponse {
            reverted: true,
            rel_path: canonical_rel,
            restored_sha256: restored_sha,
            deleted_file,
            event: detail,
        })
    }

    async fn run_fs_debouncer(
        self,
        session_id: u64,
        mut rx: mpsc::UnboundedReceiver<Vec<PathBuf>>,
        cancel: CancellationToken,
    ) {
        let mut last_quick_scan = Instant::now() - Duration::from_secs(10);
        loop {
            let first = tokio::select! {
                () = cancel.cancelled() => return,
                msg = rx.recv() => match msg {
                    Some(paths) => paths,
                    None => return,
                }
            };

            let mut batch: BTreeSet<PathBuf> = first.into_iter().collect();
            let deadline = tokio::time::Instant::now() + DEBOUNCE_WINDOW;
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep_until(deadline) => break,
                    more = rx.recv() => match more {
                        Some(paths) => batch.extend(paths),
                        None => break,
                    }
                }
            }

            // Trigger a quick throttled agent process refresh on mutation bursts for sharper attribution.
            if last_quick_scan.elapsed() >= Duration::from_millis(1500) {
                last_quick_scan = Instant::now();
                if let Some(root) = self.active_root() {
                    let mgr = self.clone();
                    tokio::spawn(async move {
                        mgr.refresh_agents_once(session_id, root).await;
                    });
                }
            }

            let paths: Vec<PathBuf> = batch.into_iter().collect();
            let mgr = self.clone();
            let _ = tokio::task::spawn_blocking(move || {
                mgr.reconcile_paths(session_id, paths);
            })
            .await;
        }
    }

    async fn run_agent_radar(self, session_id: u64, root: PathBuf, cancel: CancellationToken) {
        let mut interval = tokio::time::interval(AGENT_SCAN_INTERVAL);
        interval.tick().await; // skip immediate first tick (already scanned on start)
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = interval.tick() => {
                    self.refresh_agents_once(session_id, root.clone()).await;
                }
            }
        }
    }

    async fn refresh_agents_once(&self, session_id: u64, root: PathBuf) {
        let Ok(agents) = tokio::task::spawn_blocking(move || detect_active_agents(&root)).await
        else {
            return;
        };

        let changed = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(sess) = guard.session.as_mut() else {
                return;
            };
            if sess.session_id != session_id {
                return;
            }
            let same = sess.detected_agents.len() == agents.len()
                && sess
                    .detected_agents
                    .iter()
                    .zip(agents.iter())
                    .all(|(a, b)| a.pid == b.pid && a.confidence == b.confidence);
            sess.detected_agents = agents.clone();
            !same
        };

        if changed {
            let _ = self.tx.send(WatchStreamMessage::AgentsUpdate {
                detected_agents: agents,
            });
        }
    }

    fn reconcile_paths(&self, session_id: u64, raw_paths: Vec<PathBuf>) {
        // Phase 1: Expand paths and filter ignored entries under a brief lock.
        let (sandbox, expanded_rels) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(sess) = guard.session.as_ref() else {
                return;
            };
            if sess.session_id != session_id {
                return;
            }

            let mut rels = BTreeSet::new();
            for p in raw_paths {
                let Ok(rel) = sess.sandbox.to_relative_posix(&p) else {
                    continue;
                };
                if rel == "." || rel.is_empty() {
                    continue;
                }
                if p.is_dir() {
                    if sess.ignore.is_ignored(&rel, true) {
                        continue;
                    }
                    // Scan newly created/renamed directory contents (bounded)
                    collect_dir_rel_files(&p, &sess.sandbox, &sess.ignore, &mut rels, 200);
                } else if !p.exists() {
                    // Could be a deleted file OR a deleted directory containing tracked files
                    let dir_prefix = format!("{rel}/");
                    let mut matched_dir_children = false;
                    for tracked_rel in sess.files.keys() {
                        if tracked_rel.starts_with(&dir_prefix) {
                            rels.insert(tracked_rel.clone());
                            matched_dir_children = true;
                        }
                    }
                    if !matched_dir_children && !sess.ignore.is_ignored(&rel, false) {
                        rels.insert(rel);
                    }
                } else if !sess.ignore.is_ignored(&rel, false) {
                    rels.insert(rel);
                }
            }
            (sess.sandbox.clone(), rels)
        };

        if expanded_rels.is_empty() {
            return;
        }

        // Phase 2: Read affected files from disk outside the mutex lock.
        let mut disk_reads: Vec<(String, DiskState)> = Vec::with_capacity(expanded_rels.len());
        for rel in expanded_rels {
            let Ok(abs) = sandbox.resolve_relative_path(&rel) else {
                continue;
            };
            let state = inspect_disk_file(&abs);
            disk_reads.push((rel, state));
        }

        // Phase 3: Reconcile diffs against WorkspaceIndex under the mutex and collect broadcasts.
        let mut outbound = Vec::new();
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(sess) = guard.session.as_mut() else {
                return;
            };
            if sess.session_id != session_id {
                return;
            }

            // Prune expired self-write suppressions
            let now_inst = Instant::now();
            sess.suppressed_writes.retain(|_, (_, exp)| *exp > now_inst);

            for (rel, disk) in disk_reads {
                if let Some(msg) = reconcile_single_file(sess, &rel, disk) {
                    outbound.push(msg);
                }
            }
        }

        for msg in outbound {
            let _ = self.tx.send(msg);
        }
    }
}

enum DiskState {
    Missing,
    Oversized {
        byte_size: u64,
    },
    Binary {
        byte_size: u64,
        sha256: String,
    },
    Text {
        byte_size: u64,
        sha256: String,
        content: String,
    },
    Unreadable,
}

fn inspect_disk_file(path: &Path) -> DiskState {
    if !path.is_file() {
        return DiskState::Missing;
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return DiskState::Unreadable;
    };
    let byte_size = meta.len();
    if byte_size > MAX_SNAPSHOT_BYTES {
        return DiskState::Oversized { byte_size };
    }
    let Ok(bytes) = std::fs::read(path) else {
        return DiskState::Unreadable;
    };
    let sha256 = sha256_hex(&bytes);
    if is_likely_binary(&bytes) {
        DiskState::Binary { byte_size, sha256 }
    } else {
        let content = String::from_utf8_lossy(&bytes).into_owned();
        DiskState::Text {
            byte_size,
            sha256,
            content,
        }
    }
}

fn reconcile_single_file(
    sess: &mut ActiveSession,
    rel: &str,
    disk: DiskState,
) -> Option<WatchStreamMessage> {
    let now = Utc::now();
    let (agent_name, agent_pid) = sess.best_agent_attribution();

    // Check self-revert suppression
    let disk_sha_opt = match &disk {
        DiskState::Missing => None,
        DiskState::Binary { sha256, .. } | DiskState::Text { sha256, .. } => Some(sha256.as_str()),
        DiskState::Oversized { .. } | DiskState::Unreadable => return None,
    };
    if let Some((expected_sha, _)) = sess.suppressed_writes.get(rel)
        && expected_sha.as_deref() == disk_sha_opt
    {
        sess.suppressed_writes.remove(rel);
        debug!(rel, "Suppressed self-revert FSEvent echo");
        return None;
    }

    match disk {
        DiskState::Missing => {
            let existing = sess.files.get_mut(rel)?;
            if existing.deleted || existing.current_sha256.is_none() {
                return None;
            }
            let before_arc = existing.current_content.clone();
            let before_sha = existing.current_sha256.clone();
            let before_str = before_arc.as_deref().map(String::as_str).unwrap_or("");
            let diff = compute_line_diff(before_str, "", 3);
            let event_id = sess.next_event_id;
            sess.next_event_id += 1;

            existing.current_content = None;
            existing.current_sha256 = None;
            existing.byte_size = 0;
            existing.line_count = 0;
            existing.deleted = true;
            existing.touch_count += 1;
            existing.lines_removed += diff.lines_removed;
            existing.last_event_kind = Some(WatchEventKind::Delete);
            existing.last_event_id = Some(event_id);
            existing.last_touched_at = Some(now);
            let file_entry = existing.to_heat_entry();

            let alert = evaluate_sensitivity(rel, WatchEventKind::Delete);
            let can_revert = before_arc.is_some();
            let detail = WatchEventDetail {
                summary: WatchEventSummary {
                    id: event_id,
                    timestamp: now,
                    kind: WatchEventKind::Delete,
                    source: WatchSource::Filesystem,
                    rel_path: rel.to_string(),
                    focus_start_line: diff.focus_start_line,
                    focus_end_line: diff.focus_end_line,
                    lines_added: 0,
                    lines_removed: diff.lines_removed,
                    agent_name,
                    agent_pid,
                    tool_name: None,
                    summary: format!("删除文件 · {rel}"),
                    query: None,
                    preview_line: if diff.preview_line.is_empty() {
                        format!("Deleted {rel}")
                    } else {
                        diff.preview_line
                    },
                    alert,
                    before_sha256: before_sha,
                    after_sha256: None,
                    can_revert,
                },
                hunks: diff.hunks,
                before_lines: before_arc.as_deref().map(|s| split_text_lines(s)),
                after_lines: None,
                truncated: diff.truncated,
            };

            sess.push_event(detail.clone(), before_arc);
            Some(WatchStreamMessage::WatchEvent {
                event: Box::new(detail),
                file_entry: Some(file_entry),
                stats: sess.stats(),
            })
        }
        DiskState::Binary { byte_size, sha256 } => {
            let existed_live = sess
                .files
                .get(rel)
                .is_some_and(|f| !f.deleted && f.current_sha256.is_some());
            if sess
                .files
                .get(rel)
                .and_then(|f| f.current_sha256.as_deref())
                == Some(sha256.as_str())
            {
                return None;
            }
            let kind = if existed_live {
                WatchEventKind::Modify
            } else {
                WatchEventKind::Create
            };
            let event_id = sess.next_event_id;
            sess.next_event_id += 1;
            let before_sha = sess.files.get(rel).and_then(|f| f.current_sha256.clone());

            let entry = sess
                .files
                .entry(rel.to_string())
                .or_insert_with(|| TrackedFile {
                    rel_path: rel.to_string(),
                    name: basename_of(rel),
                    is_binary: true,
                    is_sensitive: is_sensitive_path(rel),
                    byte_size,
                    line_count: 0,
                    baseline_content: None,
                    baseline_sha256: None,
                    current_content: None,
                    current_sha256: None,
                    touch_count: 0,
                    lines_added: 0,
                    lines_removed: 0,
                    last_event_kind: None,
                    last_event_id: None,
                    last_touched_at: None,
                    deleted: false,
                });
            entry.is_binary = true;
            entry.byte_size = byte_size;
            entry.current_sha256 = Some(sha256.clone());
            entry.current_content = None;
            entry.deleted = false;
            entry.touch_count += 1;
            entry.last_event_kind = Some(kind);
            entry.last_event_id = Some(event_id);
            entry.last_touched_at = Some(now);
            let file_entry = entry.to_heat_entry();

            let alert = evaluate_sensitivity(rel, kind);
            let detail = WatchEventDetail {
                summary: WatchEventSummary {
                    id: event_id,
                    timestamp: now,
                    kind,
                    source: WatchSource::Filesystem,
                    rel_path: rel.to_string(),
                    focus_start_line: 1,
                    focus_end_line: 1,
                    lines_added: 0,
                    lines_removed: 0,
                    agent_name,
                    agent_pid,
                    tool_name: None,
                    summary: format!(
                        "{}二进制文件 · {rel} ({byte_size} B)",
                        if kind == WatchEventKind::Create {
                            "新建"
                        } else {
                            "更新"
                        }
                    ),
                    query: None,
                    preview_line: format!("[binary {byte_size} bytes]"),
                    alert,
                    before_sha256: before_sha,
                    after_sha256: Some(sha256),
                    can_revert: false,
                },
                hunks: Vec::new(),
                before_lines: None,
                after_lines: None,
                truncated: false,
            };
            sess.push_event(detail.clone(), None);
            Some(WatchStreamMessage::WatchEvent {
                event: Box::new(detail),
                file_entry: Some(file_entry),
                stats: sess.stats(),
            })
        }
        DiskState::Text {
            byte_size,
            sha256,
            content,
        } => {
            // Skip identical content (e.g., mtime-only touch or duplicate FSEvents)
            if sess
                .files
                .get(rel)
                .is_some_and(|f| !f.deleted && f.current_sha256.as_deref() == Some(sha256.as_str()))
            {
                return None;
            }

            let existed_live = sess
                .files
                .get(rel)
                .is_some_and(|f| !f.deleted && f.current_sha256.is_some());
            let before_arc = sess.files.get(rel).and_then(|f| f.current_content.clone());
            let before_sha = sess.files.get(rel).and_then(|f| f.current_sha256.clone());
            let before_str = before_arc.as_deref().map(String::as_str).unwrap_or("");

            let kind = if existed_live {
                WatchEventKind::Modify
            } else {
                WatchEventKind::Create
            };

            let diff = compute_line_diff(before_str, &content, 3);
            let after_lines = split_text_lines(&content);
            let line_count = after_lines.len();
            let event_id = sess.next_event_id;
            sess.next_event_id += 1;

            let after_arc = Arc::new(content);
            let entry = sess
                .files
                .entry(rel.to_string())
                .or_insert_with(|| TrackedFile {
                    rel_path: rel.to_string(),
                    name: basename_of(rel),
                    is_binary: false,
                    is_sensitive: is_sensitive_path(rel),
                    byte_size,
                    line_count,
                    baseline_content: None,
                    baseline_sha256: None,
                    current_content: None,
                    current_sha256: None,
                    touch_count: 0,
                    lines_added: 0,
                    lines_removed: 0,
                    last_event_kind: None,
                    last_event_id: None,
                    last_touched_at: None,
                    deleted: false,
                });
            entry.is_binary = false;
            entry.byte_size = byte_size;
            entry.line_count = line_count;
            entry.current_content = Some(after_arc);
            entry.current_sha256 = Some(sha256.clone());
            entry.deleted = false;
            entry.touch_count += 1;
            entry.lines_added += diff.lines_added;
            entry.lines_removed += diff.lines_removed;
            entry.last_event_kind = Some(kind);
            entry.last_event_id = Some(event_id);
            entry.last_touched_at = Some(now);
            let file_entry = entry.to_heat_entry();

            let alert = evaluate_sensitivity(rel, kind);
            let verb = if kind == WatchEventKind::Create {
                "新建文件"
            } else {
                "修改文件"
            };
            let line_span = if diff.focus_start_line == diff.focus_end_line {
                format!("L{}", diff.focus_start_line)
            } else {
                format!("L{}-L{}", diff.focus_start_line, diff.focus_end_line)
            };

            let detail = WatchEventDetail {
                summary: WatchEventSummary {
                    id: event_id,
                    timestamp: now,
                    kind,
                    source: WatchSource::Filesystem,
                    rel_path: rel.to_string(),
                    focus_start_line: diff.focus_start_line,
                    focus_end_line: diff.focus_end_line,
                    lines_added: diff.lines_added,
                    lines_removed: diff.lines_removed,
                    agent_name,
                    agent_pid,
                    tool_name: None,
                    summary: format!(
                        "{verb} · {rel}:{line_span} (+{} / -{})",
                        diff.lines_added, diff.lines_removed
                    ),
                    query: None,
                    preview_line: if diff.preview_line.is_empty() {
                        format!("{verb} {rel}")
                    } else {
                        diff.preview_line
                    },
                    alert,
                    before_sha256: before_sha,
                    after_sha256: Some(sha256),
                    can_revert: true,
                },
                hunks: diff.hunks,
                before_lines: before_arc.as_deref().map(|s| split_text_lines(s)),
                after_lines: Some(after_lines),
                truncated: diff.truncated,
            };

            sess.push_event(detail.clone(), before_arc);
            Some(WatchStreamMessage::WatchEvent {
                event: Box::new(detail),
                file_entry: Some(file_entry),
                stats: sess.stats(),
            })
        }
        DiskState::Oversized { .. } | DiskState::Unreadable => None,
    }
}

fn update_tracked_after_revert(
    files: &mut BTreeMap<String, TrackedFile>,
    rel: &str,
    restored_content: Option<Arc<String>>,
    restored_sha: Option<String>,
    deleted_file: bool,
    event_id: u64,
    now: DateTime<Utc>,
) -> FileHeatEntry {
    let line_count = restored_content
        .as_deref()
        .map_or(0, |s| split_text_lines(s).len());
    let byte_size = restored_content.as_deref().map_or(0, |s| s.len() as u64);

    let entry = files.entry(rel.to_string()).or_insert_with(|| TrackedFile {
        rel_path: rel.to_string(),
        name: basename_of(rel),
        is_binary: false,
        is_sensitive: is_sensitive_path(rel),
        byte_size,
        line_count,
        baseline_content: restored_content.clone(),
        baseline_sha256: restored_sha.clone(),
        current_content: None,
        current_sha256: None,
        touch_count: 0,
        lines_added: 0,
        lines_removed: 0,
        last_event_kind: None,
        last_event_id: None,
        last_touched_at: None,
        deleted: deleted_file,
    });
    entry.current_content = restored_content;
    entry.current_sha256 = restored_sha;
    entry.line_count = line_count;
    entry.byte_size = byte_size;
    entry.deleted = deleted_file;
    entry.touch_count += 1;
    entry.last_event_kind = Some(WatchEventKind::Revert);
    entry.last_event_id = Some(event_id);
    entry.last_touched_at = Some(now);
    entry.to_heat_entry()
}

fn index_workspace(
    root: &Path,
    sandbox: &WorkspaceSandbox,
    ignore: &WatchIgnoreMatcher,
) -> (BTreeMap<String, TrackedFile>, bool) {
    let mut files = BTreeMap::new();
    let mut truncated = false;
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());

        for entry in entries {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            // Never traverse directory symlinks to prevent loops or sandbox escapes
            if ft.is_symlink() && ft.is_dir() {
                continue;
            }
            let Ok(rel) = sandbox.to_relative_posix(&path) else {
                continue;
            };
            if ft.is_dir() {
                if !ignore.is_ignored(&rel, true) {
                    stack.push(path);
                }
                continue;
            }
            if !ft.is_file() || ignore.is_ignored(&rel, false) {
                continue;
            }

            if files.len() >= MAX_INDEXED_FILES {
                truncated = true;
                warn!(
                    root = %root.display(),
                    limit = MAX_INDEXED_FILES,
                    "Workspace index truncated at file cap"
                );
                return (files, truncated);
            }

            match inspect_disk_file(&path) {
                DiskState::Text {
                    byte_size,
                    sha256,
                    content,
                } => {
                    let line_count = split_text_lines(&content).len();
                    let arc = Arc::new(content);
                    files.insert(
                        rel.clone(),
                        TrackedFile {
                            rel_path: rel.clone(),
                            name: basename_of(&rel),
                            is_binary: false,
                            is_sensitive: is_sensitive_path(&rel),
                            byte_size,
                            line_count,
                            baseline_content: Some(arc.clone()),
                            baseline_sha256: Some(sha256.clone()),
                            current_content: Some(arc),
                            current_sha256: Some(sha256),
                            touch_count: 0,
                            lines_added: 0,
                            lines_removed: 0,
                            last_event_kind: None,
                            last_event_id: None,
                            last_touched_at: None,
                            deleted: false,
                        },
                    );
                }
                DiskState::Binary { byte_size, sha256 } => {
                    files.insert(
                        rel.clone(),
                        TrackedFile {
                            rel_path: rel.clone(),
                            name: basename_of(&rel),
                            is_binary: true,
                            is_sensitive: is_sensitive_path(&rel),
                            byte_size,
                            line_count: 0,
                            baseline_content: None,
                            baseline_sha256: Some(sha256.clone()),
                            current_content: None,
                            current_sha256: Some(sha256),
                            touch_count: 0,
                            lines_added: 0,
                            lines_removed: 0,
                            last_event_kind: None,
                            last_event_id: None,
                            last_touched_at: None,
                            deleted: false,
                        },
                    );
                }
                DiskState::Oversized { byte_size } => {
                    files.insert(
                        rel.clone(),
                        TrackedFile {
                            rel_path: rel.clone(),
                            name: basename_of(&rel),
                            is_binary: true,
                            is_sensitive: is_sensitive_path(&rel),
                            byte_size,
                            line_count: 0,
                            baseline_content: None,
                            baseline_sha256: None,
                            current_content: None,
                            current_sha256: None,
                            touch_count: 0,
                            lines_added: 0,
                            lines_removed: 0,
                            last_event_kind: None,
                            last_event_id: None,
                            last_touched_at: None,
                            deleted: false,
                        },
                    );
                }
                DiskState::Missing | DiskState::Unreadable => {}
            }
        }
    }

    (files, truncated)
}

fn collect_dir_rel_files(
    dir: &Path,
    sandbox: &WorkspaceSandbox,
    ignore: &WatchIgnoreMatcher,
    out: &mut BTreeSet<String>,
    cap: usize,
) {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        if out.len() >= cap {
            return;
        }
        let Ok(rd) = std::fs::read_dir(&cur) else {
            continue;
        };
        for entry in rd.filter_map(Result::ok) {
            let path = entry.path();
            let Ok(rel) = sandbox.to_relative_posix(&path) else {
                continue;
            };
            if path.is_dir() {
                if !ignore.is_ignored(&rel, true) {
                    stack.push(path);
                }
            } else if path.is_file() && !ignore.is_ignored(&rel, false) {
                out.insert(rel);
                if out.len() >= cap {
                    return;
                }
            }
        }
    }
}

fn normalize_hook_path(sandbox: &WorkspaceSandbox, raw_path: &str) -> Option<String> {
    let cleaned = raw_path.trim();
    if cleaned.is_empty() {
        return None;
    }
    let p = Path::new(cleaned);
    if p.is_absolute() {
        sandbox.to_relative_posix(p).ok()
    } else {
        let resolved = sandbox.resolve_relative_path(cleaned).ok()?;
        sandbox.to_relative_posix(&resolved).ok()
    }
}

fn read_bounded_text(path: &Path) -> std::io::Result<Option<String>> {
    if !path.is_file() {
        return Ok(None);
    }
    let meta = std::fs::metadata(path)?;
    if meta.len() > MAX_SNAPSHOT_BYTES {
        return Ok(None);
    }
    let bytes = std::fs::read(path)?;
    if is_likely_binary(&bytes) {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

fn estimate_detail_bytes(detail: &WatchEventDetail) -> usize {
    let before: usize = detail
        .before_lines
        .as_ref()
        .map_or(0, |v| v.iter().map(String::len).sum());
    let after: usize = detail
        .after_lines
        .as_ref()
        .map_or(0, |v| v.iter().map(String::len).sum());
    let hunks: usize = detail
        .hunks
        .iter()
        .flat_map(|h| h.lines.iter())
        .map(|l| l.text.len())
        .sum();
    before + after + hunks + 256
}

fn basename_of(rel: &str) -> String {
    rel.rsplit('/').next().unwrap_or(rel).to_string()
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn empty_state_response() -> WatchStateResponse {
    WatchStateResponse {
        active: false,
        root_path: None,
        root_name: None,
        started_at: None,
        stats: WatchSessionStats::default(),
        detected_agents: Vec::new(),
        files: Vec::new(),
        recent_events: Vec::new(),
        latest_event_detail: None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::time::timeout;

    use super::*;
    use crate::models::AlertSeverity;

    async fn next_watch_event(
        rx: &mut broadcast::Receiver<WatchStreamMessage>,
        predicate: impl Fn(&WatchEventDetail) -> bool,
    ) -> WatchEventDetail {
        timeout(Duration::from_secs(6), async {
            loop {
                match rx.recv().await {
                    Ok(WatchStreamMessage::WatchEvent { event, .. }) if predicate(&event) => {
                        return *event;
                    }
                    Ok(_) => continue,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(e) => panic!("broadcast recv failed: {e}"),
                }
            }
        })
        .await
        .expect("timed out waiting for expected WatchEvent")
    }

    #[tokio::test]
    async fn live_fs_watcher_tracks_edits_atomic_renames_deletes_and_reverts() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().to_path_buf();
        let src_dir = root.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let main_rs = src_dir.join("main.rs");
        std::fs::write(
            &main_rs,
            "fn main() {\n    let x = 1;\n    println!(\"{x}\");\n}\n",
        )
        .unwrap();
        std::fs::write(root.join(".env"), "API_KEY=initial\n").unwrap();
        std::fs::write(root.join(".gitignore"), "*.log\n").unwrap();

        let mgr = WatchManager::new();
        let mut rx = mgr.subscribe();
        let initial = mgr.start_watching(root.clone()).await.expect("start watch");
        assert!(initial.active);
        assert!(initial.files.iter().any(|f| f.rel_path == "src/main.rs"));

        // 1. Atomic temp-file + rename edit (how real coding agents write files!)
        let tmp_write = src_dir.join(".main.rs.tmp.4242");
        let updated_v2 =
            "fn main() {\n    let x = 42;\n    let y = x + 1;\n    println!(\"{y}\");\n}\n";
        std::fs::write(&tmp_write, updated_v2).unwrap();
        std::fs::rename(&tmp_write, &main_rs).unwrap();

        let mod_ev = next_watch_event(&mut rx, |e| {
            e.summary.rel_path == "src/main.rs" && e.summary.kind == WatchEventKind::Modify
        })
        .await;
        assert_eq!(mod_ev.summary.focus_start_line, 2);
        assert!(mod_ev.summary.lines_added >= 2);
        assert!(mod_ev.summary.can_revert);

        // 2. Ignored `.log` file should NOT pollute index
        std::fs::write(root.join("noise.log"), "ignored\n").unwrap();

        // 3. Sensitive `.env` modification triggers High alert
        std::fs::write(root.join(".env"), "API_KEY=leaked\n").unwrap();
        let env_ev = next_watch_event(&mut rx, |e| e.summary.rel_path == ".env").await;
        assert_eq!(
            env_ev.summary.alert.as_ref().map(|a| a.severity),
            Some(AlertSeverity::High)
        );

        // 4. Conflict-checked revert rejects stale SHA-256 without `force`
        let conflict = mgr.revert_file(RevertRequest {
            rel_path: "src/main.rs".to_string(),
            target: RevertTarget::BeforeEvent,
            event_id: Some(mod_ev.summary.id),
            expected_current_sha256: Some("0000stale".to_string()),
            force: false,
        });
        assert!(matches!(conflict, Err(WatchError::RevertConflict(_))));

        // 5. Valid revert restores exact pre-edit bytes on disk and emits `Revert` event
        let reverted = mgr
            .revert_file(RevertRequest {
                rel_path: "src/main.rs".to_string(),
                target: RevertTarget::BeforeEvent,
                event_id: Some(mod_ev.summary.id),
                expected_current_sha256: mod_ev.summary.after_sha256.clone(),
                force: false,
            })
            .expect("revert succeeds");
        assert!(reverted.reverted);
        assert_eq!(reverted.event.summary.kind, WatchEventKind::Revert);
        let disk_after = std::fs::read_to_string(&main_rs).unwrap();
        assert_eq!(
            disk_after,
            "fn main() {\n    let x = 1;\n    println!(\"{x}\");\n}\n"
        );

        // 6. Deletion triggers High alert and can be resurrected via revert
        std::fs::remove_file(&main_rs).unwrap();
        let del_ev = next_watch_event(&mut rx, |e| {
            e.summary.rel_path == "src/main.rs" && e.summary.kind == WatchEventKind::Delete
        })
        .await;
        assert_eq!(
            del_ev.summary.alert.as_ref().map(|a| a.severity),
            Some(AlertSeverity::High)
        );

        let resurrected = mgr
            .revert_file(RevertRequest {
                rel_path: "src/main.rs".to_string(),
                target: RevertTarget::BeforeEvent,
                event_id: Some(del_ev.summary.id),
                expected_current_sha256: None,
                force: true,
            })
            .expect("resurrect deleted file");
        assert!(!resurrected.deleted_file);
        assert!(main_rs.is_file());

        // 7. Layer-3 Hook ingest streams a Read event with exact focus lines
        let hook_ev = mgr
            .ingest_hook_json(&json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "Read",
                "tool_input": {
                    "file_path": main_rs.to_string_lossy(),
                    "offset": 2,
                    "limit": 3
                }
            }))
            .expect("hook ingest")
            .expect("hook matched watched folder");
        assert_eq!(hook_ev.summary.kind, WatchEventKind::Read);
        assert_eq!(hook_ev.summary.rel_path, "src/main.rs");
        assert_eq!(hook_ev.summary.focus_start_line, 2);
        assert_eq!(hook_ev.summary.focus_end_line, 4);
        assert!(hook_ev.after_lines.is_some());

        let stopped = mgr.stop_watching();
        assert!(!stopped.active);
    }
}
