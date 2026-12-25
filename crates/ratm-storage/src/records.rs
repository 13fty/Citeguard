//! Shared SQLite row projections, mappers, audit/decision inserts, and canonical FIFO poll query.

use std::collections::BTreeMap;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use ratm_domain::enums::{AuditEventType, StepPhase, TaskStatus, ToolExecutionStatus};
use ratm_domain::errors::DomainError;
use ratm_domain::models::{
    CriticVerdict, DecisionEntry, EvidenceMeta, ResearchPlan, TaskBudget, TaskSummary,
    ValidationViolationCode,
};
use ratm_domain::redaction::{redact_json_value, redact_text};
use rusqlite::{Connection, OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::connection::{format_sqlite_utc, parse_sqlite_utc};

/// Single source of truth for FIFO task polling (`available_at ASC, id ASC`),
/// covered by composite index `ix_tasks_queue_poll (status, available_at, id)`.
pub const CANONICAL_POLL_SQL: &str = "SELECT id
  FROM tasks
 WHERE status = 'PENDING'
   AND available_at <= ?1
 ORDER BY available_at ASC, id ASC
 LIMIT 1";

/// Returned to a worker upon atomically claiming a `PENDING` task.
#[derive(Debug, Clone)]
pub struct ClaimedLease {
    pub task: TaskSummary,
    pub budget: TaskBudget,
    pub worker_id: String,
    pub lease_epoch: i64,
    pub lease_expires_at: DateTime<Utc>,
}

/// Input structure for registering planned tool calls in Checkpoint 1.
#[derive(Debug, Clone)]
pub struct PlannedToolCallInput {
    pub call_id: String,
    pub tool_name: String,
    pub arguments_json: Value,
}

/// Optional PDF snapshot payload persisted alongside a `read_pdf_pages` Checkpoint 2 write.
#[derive(Debug, Clone)]
pub struct PdfSnapshotInput {
    pub source_path: String,
    pub file_sha256: String,
    pub extractor_version: String,
    pub page_lines: BTreeMap<String, Vec<String>>,
}

/// Projection of a `tool_executions` row for checkpoint recovery and context building.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedToolRecord {
    pub id: String,
    pub tool_index: i64,
    pub tool_call_id: String,
    pub tool_name: String,
    pub status: ToolExecutionStatus,
    pub attempt_count: i64,
    pub arguments_json: Value,
    pub result_json: Option<Value>,
    pub evidence_meta: Option<EvidenceMeta>,
    pub error_message: Option<String>,
    pub duration_ms: Option<i64>,
    pub created_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// Projection of a `task_steps` row along with its ordered tool calls.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedStepRecord {
    pub id: String,
    pub step_seq: i64,
    pub phase: StepPhase,
    pub llm_response_json: Option<Value>,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub tools: Vec<PersistedToolRecord>,
    pub model_name: Option<String>,
    pub latency_ms: Option<i64>,
    pub created_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
}

/// Projection of a `validation_records` row for report traceability.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedValidationRecord {
    pub id: String,
    pub step_id: String,
    pub retry_seq: i64,
    pub schema_passed: bool,
    pub provenance_passed: bool,
    pub anchor_passed: bool,
    pub violations: Vec<ValidationViolationCode>,
    pub created_at: DateTime<Utc>,
}

/// Projection of an `audit_events` row streamed via SSE or CLI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEventRecord {
    pub id: i64,
    pub task_id: String,
    pub lease_epoch: i64,
    pub event_type: String,
    pub actor: String,
    pub payload: Value,
    pub created_at: DateTime<Utc>,
}

/// Full hydrated `tasks` table row used internally inside repository transactions.
#[derive(Debug, Clone)]
pub(crate) struct FullTaskRow {
    pub summary: TaskSummary,
    pub budget: TaskBudget,
    pub available_at: DateTime<Utc>,
    pub final_output_json: Option<Value>,
}

pub(crate) const TASK_SELECT_COLUMNS: &str = "id, status, cancel_requested, goal_prompt, workspace_root, \
    workspace_trusted, enable_critic, critic_model_name, critic_verdict_json, research_plan_json, \
    available_at, lease_owner, lease_epoch, lease_expires_at, attempt_count, max_attempts, \
    resume_count, uncertain_llm_calls, validation_retry_count, max_validation_retries, \
    max_steps, max_context_tokens, max_total_tokens, prompt_tokens, completion_tokens, \
    prompt_version, model_name, final_output_json, last_error_code, last_error_message, \
    created_at, started_at, finished_at";

pub(crate) fn row_to_full_task(row: &Row<'_>) -> Result<FullTaskRow, DomainError> {
    let id: String = row.get(0).map_err(map_sql)?;
    let status_str: String = row.get(1).map_err(map_sql)?;
    let status = TaskStatus::from_str(&status_str).map_err(DomainError::Storage)?;
    let cancel_requested: bool = row.get(2).map_err(map_sql)?;
    let goal_prompt: String = row.get(3).map_err(map_sql)?;
    let workspace_root: String = row.get(4).map_err(map_sql)?;
    let workspace_trusted: bool = row.get(5).map_err(map_sql)?;
    let enable_critic: bool = row.get(6).map_err(map_sql)?;
    let critic_model_name: Option<String> = row.get(7).map_err(map_sql)?;
    let critic_verdict_raw: Option<String> = row.get(8).map_err(map_sql)?;
    let research_plan_raw: Option<String> = row.get(9).map_err(map_sql)?;
    let available_at_raw: String = row.get(10).map_err(map_sql)?;
    let lease_owner: Option<String> = row.get(11).map_err(map_sql)?;
    let lease_epoch: i64 = row.get(12).map_err(map_sql)?;
    let _lease_expires_raw: Option<String> = row.get(13).map_err(map_sql)?;
    let attempt_count: i64 = row.get(14).map_err(map_sql)?;
    let max_attempts: i64 = row.get(15).map_err(map_sql)?;
    let resume_count: i64 = row.get(16).map_err(map_sql)?;
    let uncertain_llm_calls: i64 = row.get(17).map_err(map_sql)?;
    let validation_retry_count: i64 = row.get(18).map_err(map_sql)?;
    let max_validation_retries: i64 = row.get(19).map_err(map_sql)?;
    let max_steps: i64 = row.get(20).map_err(map_sql)?;
    let max_context_tokens: i64 = row.get(21).map_err(map_sql)?;
    let max_total_tokens: i64 = row.get(22).map_err(map_sql)?;
    let prompt_tokens: i64 = row.get(23).map_err(map_sql)?;
    let completion_tokens: i64 = row.get(24).map_err(map_sql)?;
    let prompt_version: String = row.get(25).map_err(map_sql)?;
    let model_name: String = row.get(26).map_err(map_sql)?;
    let final_output_raw: Option<String> = row.get(27).map_err(map_sql)?;
    let last_error_code: Option<String> = row.get(28).map_err(map_sql)?;
    let last_error_message: Option<String> = row.get(29).map_err(map_sql)?;
    let created_at_raw: String = row.get(30).map_err(map_sql)?;
    let started_at_raw: Option<String> = row.get(31).map_err(map_sql)?;
    let finished_at_raw: Option<String> = row.get(32).map_err(map_sql)?;

    let critic_verdict: Option<CriticVerdict> = match critic_verdict_raw {
        Some(raw) => serde_json::from_str(&raw).map_err(map_json)?,
        None => None,
    };
    let research_plan: Option<ResearchPlan> = match research_plan_raw {
        Some(raw) => serde_json::from_str(&raw).map_err(map_json)?,
        None => None,
    };
    let final_output_json: Option<Value> = match final_output_raw {
        Some(raw) => match serde_json::from_str::<Value>(&raw).map_err(map_json)? {
            Value::Null => None,
            other => Some(other),
        },
        None => None,
    };

    let available_at = parse_sqlite_utc(&available_at_raw)?;
    let created_at = parse_sqlite_utc(&created_at_raw)?;
    let started_at = started_at_raw
        .as_deref()
        .map(parse_sqlite_utc)
        .transpose()?;
    let finished_at = finished_at_raw
        .as_deref()
        .map(parse_sqlite_utc)
        .transpose()?;

    Ok(FullTaskRow {
        summary: TaskSummary {
            id,
            status,
            cancel_requested,
            goal_prompt,
            workspace_root,
            lease_owner,
            lease_epoch,
            attempt_count,
            resume_count,
            uncertain_llm_calls,
            validation_retry_count,
            prompt_tokens,
            completion_tokens,
            model_name,
            prompt_version,
            workspace_trusted,
            enable_critic,
            critic_model_name,
            critic_verdict,
            research_plan,
            last_error_code,
            last_error_message,
            created_at,
            started_at,
            finished_at,
        },
        budget: TaskBudget {
            max_steps,
            max_context_tokens,
            max_total_tokens,
            max_attempts,
            max_validation_retries,
        },
        available_at,
        final_output_json,
    })
}

pub(crate) fn fetch_task_by_id(
    conn: &Connection,
    task_id: &str,
) -> Result<Option<FullTaskRow>, DomainError> {
    let sql = format!("SELECT {TASK_SELECT_COLUMNS} FROM tasks WHERE id = ?1");
    let mut stmt = conn.prepare(&sql).map_err(map_sql)?;
    let mut rows = stmt.query(rusqlite::params![task_id]).map_err(map_sql)?;
    match rows.next().map_err(map_sql)? {
        Some(row) => Ok(Some(row_to_full_task(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn fetch_task_by_idempotency_key(
    conn: &Connection,
    key: &str,
) -> Result<Option<FullTaskRow>, DomainError> {
    let sql = format!("SELECT {TASK_SELECT_COLUMNS} FROM tasks WHERE client_idempotency_key = ?1");
    let mut stmt = conn.prepare(&sql).map_err(map_sql)?;
    let mut rows = stmt.query(rusqlite::params![key]).map_err(map_sql)?;
    match rows.next().map_err(map_sql)? {
        Some(row) => Ok(Some(row_to_full_task(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn insert_audit_event(
    tx: &Transaction<'_>,
    task_id: &str,
    lease_epoch: i64,
    event_type: AuditEventType,
    actor: &str,
    payload: &Value,
    now: DateTime<Utc>,
) -> Result<(), DomainError> {
    let redacted = redact_json_value(payload);
    let payload_str = serde_json::to_string(&redacted).map_err(map_json)?;
    let now_sql = format_sqlite_utc(now);
    tx.execute(
        "INSERT INTO audit_events (task_id, lease_epoch, event_type, actor, payload_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![
            task_id,
            lease_epoch,
            event_type.as_str(),
            actor,
            payload_str,
            now_sql,
        ],
    )
    .map_err(map_sql)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_decision_entry(
    tx: &Transaction<'_>,
    task_id: &str,
    step_seq: i64,
    lease_epoch: i64,
    phase: &str,
    decision: &str,
    rationale: &str,
    evidence_pointer: &str,
    outcome: &str,
    now: DateTime<Utc>,
) -> Result<(), DomainError> {
    let trunc = |s: &str, max_chars: usize| -> String { s.chars().take(max_chars).collect() };
    let clean_phase = trunc(phase, 64);
    let clean_decision = trunc(&redact_text(decision), 300);
    let clean_rationale = trunc(&redact_text(rationale), 1_500);
    let clean_pointer = trunc(&redact_text(evidence_pointer), 500);
    let clean_outcome = trunc(&redact_text(outcome), 120);
    let now_sql = format_sqlite_utc(now);

    tx.execute(
        "INSERT INTO decision_entries
         (task_id, step_seq, lease_epoch, phase, decision, rationale, evidence_pointer, outcome, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        rusqlite::params![
            task_id,
            step_seq,
            lease_epoch,
            clean_phase,
            clean_decision,
            clean_rationale,
            clean_pointer,
            clean_outcome,
            now_sql,
        ],
    )
    .map_err(map_sql)?;
    Ok(())
}

pub(crate) fn row_to_decision_entry(row: &Row<'_>) -> Result<DecisionEntry, DomainError> {
    let created_raw: String = row.get(8).map_err(map_sql)?;
    Ok(DecisionEntry {
        id: row.get(0).map_err(map_sql)?,
        step_seq: row.get(1).map_err(map_sql)?,
        lease_epoch: row.get(2).map_err(map_sql)?,
        phase: row.get(3).map_err(map_sql)?,
        decision: row.get(4).map_err(map_sql)?,
        rationale: row.get(5).map_err(map_sql)?,
        evidence_pointer: row.get(6).map_err(map_sql)?,
        outcome: row.get(7).map_err(map_sql)?,
        created_at: Some(parse_sqlite_utc(&created_raw)?),
    })
}

pub(crate) fn map_sql(err: rusqlite::Error) -> DomainError {
    DomainError::Storage(err.to_string())
}

pub(crate) fn map_json(err: serde_json::Error) -> DomainError {
    DomainError::Storage(format!("JSON codec error: {err}"))
}

pub(crate) fn fetch_step_seq(tx: &Transaction<'_>, step_id: &str) -> Result<i64, DomainError> {
    tx.query_row(
        "SELECT step_seq FROM task_steps WHERE id = ?1",
        rusqlite::params![step_id],
        |r| r.get(0),
    )
    .optional()
    .map_err(map_sql)?
    .ok_or_else(|| DomainError::Storage(format!("task_step not found: {step_id}")))
}
