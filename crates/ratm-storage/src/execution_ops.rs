//! Step checkpoints, tool provenance, validations, critic verdicts, and decision ledger.

use std::collections::{BTreeMap, HashMap};
use std::str::FromStr;

use ratm_domain::enums::{AuditEventType, StepPhase, TaskStatus, ToolExecutionStatus};
use ratm_domain::errors::DomainError;
use ratm_domain::models::{
    CriticVerdict, DecisionEntry, EvidenceMeta, PlanItemStatus, ResearchPlan, ResearchReport,
    TaskSummary, ValidationVerdict, ValidationViolationCode,
};
use ratm_domain::redaction::redact_text;
use ratm_domain::state_machine::assert_transition;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};

use crate::connection::{format_sqlite_utc, parse_sqlite_utc};
use crate::fence::{LeaseFence, fenced_task_update, save_post_hoc_critic_row};
use crate::records::{
    PdfSnapshotInput, PersistedStepRecord, PersistedToolRecord, PersistedValidationRecord,
    PlannedToolCallInput, fetch_step_seq, fetch_task_by_id, insert_audit_event,
    insert_decision_entry, map_json, map_sql, row_to_decision_entry,
};
use crate::repository::TaskRepository;

pub struct FinalizeSubmitParams {
    pub task_id: String,
    pub worker_id: String,
    pub expected_epoch: i64,
    pub step_id: String,
    pub tool_execution_id: String,
    pub verdict: Option<ValidationVerdict>,
    pub parsed_report: Option<ResearchReport>,
    pub max_validation_retries: i64,
    pub error_feedback: Option<String>,
    pub verifier_enabled: bool,
    pub critic_verdict: Option<CriticVerdict>,
}

impl TaskRepository {
    /// Load ordered step checkpoints and tool records for context rebuild and crash resume.
    pub async fn load_steps(&self, task_id: &str) -> Result<Vec<PersistedStepRecord>, DomainError> {
        let task_id = task_id.to_string();
        self.pool
            .with_read(move |conn| {
                let mut tool_stmt = conn
                    .prepare(
                        "SELECT id, step_id, tool_index, tool_call_id, tool_name, status,
                                attempt_count, arguments_json, result_json, evidence_meta_json,
                                error_message, duration_ms, created_at, finished_at
                         FROM tool_executions
                         WHERE task_id = ?1
                         ORDER BY tool_index ASC",
                    )
                    .map_err(map_sql)?;
                let mut tool_rows = tool_stmt.query(rusqlite::params![task_id]).map_err(map_sql)?;
                let mut tools_by_step: HashMap<String, Vec<PersistedToolRecord>> = HashMap::new();
                while let Some(r) = tool_rows.next().map_err(map_sql)? {
                    let step_id: String = r.get(1).map_err(map_sql)?;
                    let status_str: String = r.get(5).map_err(map_sql)?;
                    let args_raw: String = r.get(7).map_err(map_sql)?;
                    let res_raw: Option<String> = r.get(8).map_err(map_sql)?;
                    let ev_raw: Option<String> = r.get(9).map_err(map_sql)?;
                    let created_raw: Option<String> = r.get(12).map_err(map_sql)?;
                    let finished_raw: Option<String> = r.get(13).map_err(map_sql)?;

                    let evidence_meta: Option<EvidenceMeta> = match ev_raw {
                        Some(raw) => serde_json::from_str(&raw).map_err(map_json)?,
                        None => None,
                    };
                    let result_json: Option<Value> = match res_raw {
                        Some(raw) => match serde_json::from_str::<Value>(&raw).map_err(map_json)? {
                            Value::Null => None,
                            other => Some(other),
                        },
                        None => None,
                    };

                    tools_by_step.entry(step_id).or_default().push(PersistedToolRecord {
                        id: r.get(0).map_err(map_sql)?,
                        tool_index: r.get(2).map_err(map_sql)?,
                        tool_call_id: r.get(3).map_err(map_sql)?,
                        tool_name: r.get(4).map_err(map_sql)?,
                        status: ToolExecutionStatus::from_str(&status_str)
                            .map_err(DomainError::Storage)?,
                        attempt_count: r.get(6).map_err(map_sql)?,
                        arguments_json: serde_json::from_str(&args_raw).map_err(map_json)?,
                        result_json,
                        evidence_meta,
                        error_message: r.get(10).map_err(map_sql)?,
                        duration_ms: r.get(11).map_err(map_sql)?,
                        created_at: created_raw.as_deref().map(parse_sqlite_utc).transpose()?,
                        finished_at: finished_raw.as_deref().map(parse_sqlite_utc).transpose()?,
                    });
                }

                let mut step_stmt = conn
                    .prepare(
                        "SELECT id, step_seq, phase, llm_response_json, model_name,
                                prompt_tokens, completion_tokens, latency_ms, created_at, completed_at
                         FROM task_steps
                         WHERE task_id = ?1
                         ORDER BY step_seq ASC",
                    )
                    .map_err(map_sql)?;
                let mut step_rows = step_stmt.query(rusqlite::params![task_id]).map_err(map_sql)?;
                let mut steps = Vec::new();
                while let Some(r) = step_rows.next().map_err(map_sql)? {
                    let id: String = r.get(0).map_err(map_sql)?;
                    let phase_str: String = r.get(2).map_err(map_sql)?;
                    let llm_raw: Option<String> = r.get(3).map_err(map_sql)?;
                    let created_raw: Option<String> = r.get(8).map_err(map_sql)?;
                    let completed_raw: Option<String> = r.get(9).map_err(map_sql)?;
                    let llm_response_json = match llm_raw {
                        Some(raw) => match serde_json::from_str::<Value>(&raw).map_err(map_json)? {
                            Value::Null => None,
                            other => Some(other),
                        },
                        None => None,
                    };
                    let tools = tools_by_step.remove(&id).unwrap_or_default();
                    steps.push(PersistedStepRecord {
                        id,
                        step_seq: r.get(1).map_err(map_sql)?,
                        phase: StepPhase::from_str(&phase_str).map_err(DomainError::Storage)?,
                        llm_response_json,
                        model_name: r.get(4).map_err(map_sql)?,
                        prompt_tokens: r.get(5).map_err(map_sql)?,
                        completion_tokens: r.get(6).map_err(map_sql)?,
                        latency_ms: r.get(7).map_err(map_sql)?,
                        tools,
                        created_at: created_raw.as_deref().map(parse_sqlite_utc).transpose()?,
                        completed_at: completed_raw
                            .as_deref()
                            .map(parse_sqlite_utc)
                            .transpose()?,
                    });
                }
                Ok(steps)
            })
            .await
    }

    /// Load ordered 3-layer Citation Integrity validation attempts for a task.
    pub async fn load_validation_records(
        &self,
        task_id: &str,
    ) -> Result<Vec<PersistedValidationRecord>, DomainError> {
        let task_id = task_id.to_string();
        self.pool
            .with_read(move |conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT id, step_id, retry_seq, schema_passed, provenance_passed,
                                anchor_passed, violations_json, created_at
                         FROM validation_records
                         WHERE task_id = ?1
                         ORDER BY retry_seq ASC, created_at ASC",
                    )
                    .map_err(map_sql)?;
                let mut rows = stmt.query(rusqlite::params![task_id]).map_err(map_sql)?;
                let mut out = Vec::new();
                while let Some(r) = rows.next().map_err(map_sql)? {
                    let viol_raw: String = r.get(6).map_err(map_sql)?;
                    let created_raw: String = r.get(7).map_err(map_sql)?;
                    let violations: Vec<ValidationViolationCode> =
                        serde_json::from_str(&viol_raw).map_err(map_json)?;
                    out.push(PersistedValidationRecord {
                        id: r.get(0).map_err(map_sql)?,
                        step_id: r.get(1).map_err(map_sql)?,
                        retry_seq: r.get(2).map_err(map_sql)?,
                        schema_passed: r.get(3).map_err(map_sql)?,
                        provenance_passed: r.get(4).map_err(map_sql)?,
                        anchor_passed: r.get(5).map_err(map_sql)?,
                        violations,
                        created_at: parse_sqlite_utc(&created_raw)?,
                    });
                }
                Ok(out)
            })
            .await
    }

    /// Append an immutable fenced decision entry to `decision_entries`.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_decision(
        &self,
        task_id: &str,
        worker_id: &str,
        expected_epoch: i64,
        step_seq: i64,
        phase: &str,
        decision: &str,
        rationale: &str,
        evidence_pointer: &str,
        outcome: &str,
    ) -> Result<(), DomainError> {
        let task_id = task_id.to_string();
        let worker_id = worker_id.to_string();
        let phase = phase.to_string();
        let decision = decision.to_string();
        let rationale = rationale.to_string();
        let evidence_pointer = evidence_pointer.to_string();
        let outcome = outcome.to_string();
        let clock = self.clock.clone();
        let metrics = self.metrics.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let now = clock.now();
                let now_sql = format_sqlite_utc(now);
                fenced_task_update(
                    tx,
                    LeaseFence {
                        task_id: &task_id,
                        worker_id: &worker_id,
                        expected_epoch,
                    },
                    &now_sql,
                    &[],
                    &[],
                    &metrics,
                )?;
                insert_decision_entry(
                    tx,
                    &task_id,
                    step_seq,
                    expected_epoch,
                    &phase,
                    &decision,
                    &rationale,
                    &evidence_pointer,
                    &outcome,
                    now,
                )?;
                insert_audit_event(
                    tx,
                    &task_id,
                    expected_epoch,
                    AuditEventType::DecisionRecorded,
                    &worker_id,
                    &json!({ "step_seq": step_seq, "phase": phase, "outcome": outcome }),
                    now,
                )?;
                Ok(())
            })
            .await
    }

    /// Return ordered append-only decision entries for `task_id`.
    pub async fn list_decisions(
        &self,
        task_id: &str,
        limit: i64,
    ) -> Result<Vec<DecisionEntry>, DomainError> {
        let task_id = task_id.to_string();
        self.pool
            .with_read(move |conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT id, step_seq, lease_epoch, phase, decision, rationale,
                                evidence_pointer, outcome, created_at
                         FROM decision_entries
                         WHERE task_id = ?1
                         ORDER BY id ASC
                         LIMIT ?2",
                    )
                    .map_err(map_sql)?;
                let mut rows = stmt
                    .query(rusqlite::params![task_id, limit])
                    .map_err(map_sql)?;
                let mut out = Vec::new();
                while let Some(r) = rows.next().map_err(map_sql)? {
                    out.push(row_to_decision_entry(r)?);
                }
                Ok(out)
            })
            .await
    }

    /// Persist a post-hoc adversarial critic verdict and audit event on a task.
    pub async fn save_critic_verdict(
        &self,
        task_id: &str,
        verdict: &CriticVerdict,
        actor: &str,
    ) -> Result<TaskSummary, DomainError> {
        let task_id = task_id.to_string();
        let verdict = verdict.clone();
        let actor = actor.to_string();
        let clock = self.clock.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let Some(row) = fetch_task_by_id(tx, &task_id)? else {
                    return Err(DomainError::TaskNotFound(task_id));
                };
                let now = clock.now();
                let now_sql = format_sqlite_utc(now);
                let verdict_str = serde_json::to_string(&verdict).map_err(map_json)?;
                save_post_hoc_critic_row(
                    tx,
                    &task_id,
                    &verdict.critic_model,
                    &verdict_str,
                    &now_sql,
                )?;

                let event_type = if verdict.passed() {
                    AuditEventType::CriticPassed
                } else {
                    AuditEventType::CriticRejected
                };
                insert_audit_event(
                    tx,
                    &task_id,
                    row.summary.lease_epoch,
                    event_type,
                    &actor,
                    &json!({
                        "verdict": verdict.verdict.as_str(),
                        "critic_model": verdict.critic_model,
                        "issue_count": verdict.issues.len(),
                        "discarded_unverified_issues": verdict.discarded_unverified_issues,
                    }),
                    now,
                )?;
                insert_decision_entry(
                    tx,
                    &task_id,
                    0,
                    row.summary.lease_epoch,
                    "post_hoc_audit",
                    &format!("Adversarial critic verdict: {}", verdict.verdict.as_str()),
                    &verdict.summary,
                    &format!(
                        "critic={};issues={}",
                        verdict.critic_model,
                        verdict.issues.len()
                    ),
                    verdict.verdict.as_str(),
                    now,
                )?;
                let updated =
                    fetch_task_by_id(tx, &task_id)?.ok_or(DomainError::TaskNotFound(task_id))?;
                Ok(updated.summary)
            })
            .await
    }

    /// Increment `uncertain_llm_calls` when recovering a W2 `PLANNING_LLM` step.
    pub async fn record_uncertain_llm_recovery(
        &self,
        task_id: &str,
        worker_id: &str,
        expected_epoch: i64,
    ) -> Result<(), DomainError> {
        let task_id = task_id.to_string();
        let worker_id = worker_id.to_string();
        let clock = self.clock.clone();
        let metrics = self.metrics.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let Some(row) = fetch_task_by_id(tx, &task_id)? else {
                    return Err(DomainError::TaskNotFound(task_id));
                };
                let new_count = row.summary.uncertain_llm_calls + 1;
                let now = clock.now();
                let now_sql = format_sqlite_utc(now);

                fenced_task_update(
                    tx,
                    LeaseFence {
                        task_id: &task_id,
                        worker_id: &worker_id,
                        expected_epoch,
                    },
                    &now_sql,
                    &["uncertain_llm_calls = ?"],
                    &[&new_count],
                    &metrics,
                )?;
                insert_decision_entry(
                    tx,
                    &task_id,
                    0,
                    expected_epoch,
                    "w2_recovery",
                    "Recovered interrupted in-flight LLM turn (W2 window)",
                    "Prior worker crashed in PLANNING_LLM before Checkpoint 1 committed.",
                    &format!("uncertain_llm_calls={new_count}"),
                    "reissued_llm_turn",
                    now,
                )?;
                metrics.inc("uncertain_llm_calls_total", 1);
                Ok(())
            })
            .await
    }

    /// Persist or reset pre-LLM `PLANNING_LLM` step marker.
    pub async fn mark_step_planning(
        &self,
        task_id: &str,
        worker_id: &str,
        expected_epoch: i64,
        step_seq: i64,
    ) -> Result<String, DomainError> {
        let task_id = task_id.to_string();
        let worker_id = worker_id.to_string();
        let clock = self.clock.clone();
        let metrics = self.metrics.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let now = clock.now();
                let now_sql = format_sqlite_utc(now);
                fenced_task_update(
                    tx,
                    LeaseFence {
                        task_id: &task_id,
                        worker_id: &worker_id,
                        expected_epoch,
                    },
                    &now_sql,
                    &[],
                    &[],
                    &metrics,
                )?;

                let existing_id: Option<String> = tx
                    .query_row(
                        "SELECT id FROM task_steps WHERE task_id = ?1 AND step_seq = ?2",
                        rusqlite::params![task_id, step_seq],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(map_sql)?;

                if let Some(id) = existing_id {
                    tx.execute(
                        "UPDATE task_steps SET phase = ?1 WHERE id = ?2",
                        rusqlite::params![StepPhase::PlanningLlm.as_str(), id],
                    )
                    .map_err(map_sql)?;
                    return Ok(id);
                }

                let step_id = ratm_domain::ids::new_ulid(Some(clock.now_ms()));
                tx.execute(
                    "INSERT INTO task_steps
                     (id, task_id, step_seq, phase, llm_response_json, model_name,
                      prompt_tokens, completion_tokens, latency_ms, created_at, completed_at)
                     VALUES (?1, ?2, ?3, ?4, NULL, NULL, 0, 0, NULL, ?5, NULL)",
                    rusqlite::params![
                        step_id,
                        task_id,
                        step_seq,
                        StepPhase::PlanningLlm.as_str(),
                        now_sql,
                    ],
                )
                .map_err(map_sql)?;
                Ok(step_id)
            })
            .await
    }

    /// Checkpoint 1: persist `STEP_PLANNED`, token usage, and `PENDING` tool rows.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_step_planned(
        &self,
        task_id: &str,
        worker_id: &str,
        expected_epoch: i64,
        step_id: &str,
        model_name: &str,
        llm_response: Value,
        tool_calls: Vec<PlannedToolCallInput>,
        prompt_tokens: i64,
        completion_tokens: i64,
        latency_ms: i64,
    ) -> Result<Vec<PersistedToolRecord>, DomainError> {
        let task_id = task_id.to_string();
        let worker_id = worker_id.to_string();
        let step_id = step_id.to_string();
        let model_name = model_name.to_string();
        let clock = self.clock.clone();
        let metrics = self.metrics.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let Some(task_row) = fetch_task_by_id(tx, &task_id)? else {
                    return Err(DomainError::TaskNotFound(task_id));
                };
                let now = clock.now();
                let now_sql = format_sqlite_utc(now);
                let new_prompt = task_row.summary.prompt_tokens + prompt_tokens;
                let new_comp = task_row.summary.completion_tokens + completion_tokens;

                fenced_task_update(
                    tx,
                    LeaseFence {
                        task_id: &task_id,
                        worker_id: &worker_id,
                        expected_epoch,
                    },
                    &now_sql,
                    &["prompt_tokens = ?", "completion_tokens = ?"],
                    &[&new_prompt, &new_comp],
                    &metrics,
                )?;

                let llm_str = serde_json::to_string(&llm_response).map_err(map_json)?;
                tx.execute(
                    "UPDATE task_steps
                     SET phase = ?1,
                         model_name = ?2,
                         llm_response_json = ?3,
                         prompt_tokens = ?4,
                         completion_tokens = ?5,
                         latency_ms = ?6
                     WHERE id = ?7",
                    rusqlite::params![
                        StepPhase::StepPlanned.as_str(),
                        model_name,
                        llm_str,
                        prompt_tokens,
                        completion_tokens,
                        latency_ms,
                        step_id,
                    ],
                )
                .map_err(map_sql)?;

                let step_seq = fetch_step_seq(tx, &step_id)?;
                let mut created = Vec::with_capacity(tool_calls.len());
                for (idx, tc) in tool_calls.into_iter().enumerate() {
                    let tool_row_id = ratm_domain::ids::new_ulid(Some(clock.now_ms()));
                    let args_str = serde_json::to_string(&tc.arguments_json).map_err(map_json)?;
                    tx.execute(
                        "INSERT INTO tool_executions
                         (id, task_id, step_id, tool_index, tool_call_id, tool_name, status,
                          attempt_count, arguments_json, result_json, evidence_meta_json,
                          error_message, duration_ms, created_at, finished_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, NULL, NULL, NULL, NULL, ?9, NULL)",
                        rusqlite::params![
                            tool_row_id,
                            task_id,
                            step_id,
                            idx as i64,
                            tc.call_id,
                            tc.tool_name,
                            ToolExecutionStatus::Pending.as_str(),
                            args_str,
                            now_sql,
                        ],
                    )
                    .map_err(map_sql)?;

                    created.push(PersistedToolRecord {
                        id: tool_row_id,
                        tool_index: idx as i64,
                        tool_call_id: tc.call_id,
                        tool_name: tc.tool_name,
                        status: ToolExecutionStatus::Pending,
                        attempt_count: 0,
                        arguments_json: tc.arguments_json,
                        result_json: None,
                        evidence_meta: None,
                        error_message: None,
                        duration_ms: None,
                        created_at: Some(now),
                        finished_at: None,
                    });
                }

                insert_audit_event(
                    tx,
                    &task_id,
                    expected_epoch,
                    AuditEventType::StepPlanned,
                    &worker_id,
                    &json!({
                        "step_seq": step_seq,
                        "tool_count": created.len(),
                        "prompt_tokens": prompt_tokens,
                        "completion_tokens": completion_tokens,
                    }),
                    now,
                )?;
                if prompt_tokens > 0 {
                    metrics.inc("llm_prompt_tokens_total", prompt_tokens as u64);
                }
                if completion_tokens > 0 {
                    metrics.inc("llm_completion_tokens_total", completion_tokens as u64);
                }
                Ok(created)
            })
            .await
    }

    /// Mark a tool row `RUNNING` (`attempt_count + 1`) prior to executing on blocking pool.
    pub async fn mark_tool_running(
        &self,
        task_id: &str,
        worker_id: &str,
        expected_epoch: i64,
        step_id: &str,
        tool_execution_id: &str,
    ) -> Result<(), DomainError> {
        let task_id = task_id.to_string();
        let worker_id = worker_id.to_string();
        let step_id = step_id.to_string();
        let tool_execution_id = tool_execution_id.to_string();
        let clock = self.clock.clone();
        let metrics = self.metrics.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let now_sql = format_sqlite_utc(clock.now());
                fenced_task_update(
                    tx,
                    LeaseFence {
                        task_id: &task_id,
                        worker_id: &worker_id,
                        expected_epoch,
                    },
                    &now_sql,
                    &[],
                    &[],
                    &metrics,
                )?;
                tx.execute(
                    "UPDATE task_steps SET phase = ?1 WHERE id = ?2",
                    rusqlite::params![StepPhase::ExecutingTools.as_str(), step_id],
                )
                .map_err(map_sql)?;
                tx.execute(
                    "UPDATE tool_executions
                     SET status = ?1, attempt_count = attempt_count + 1
                     WHERE id = ?2",
                    rusqlite::params![ToolExecutionStatus::Running.as_str(), tool_execution_id],
                )
                .map_err(map_sql)?;
                Ok(())
            })
            .await
    }

    /// Checkpoint 2: fenced persistence of a completed tool call and optional PDF snapshot.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_tool_result(
        &self,
        task_id: &str,
        worker_id: &str,
        expected_epoch: i64,
        tool_execution_id: &str,
        succeeded: bool,
        result_json: Option<Value>,
        evidence_meta: Option<&EvidenceMeta>,
        error_message: Option<&str>,
        duration_ms: i64,
        pdf_snapshot: Option<PdfSnapshotInput>,
    ) -> Result<(), DomainError> {
        let task_id = task_id.to_string();
        let worker_id = worker_id.to_string();
        let tool_execution_id = tool_execution_id.to_string();
        let evidence_str = evidence_meta
            .map(serde_json::to_string)
            .transpose()
            .map_err(map_json)?;
        let result_str = result_json
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(map_json)?;
        let clean_err = error_message.map(redact_text);
        let clock = self.clock.clone();
        let metrics = self.metrics.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let now = clock.now();
                let now_sql = format_sqlite_utc(now);
                fenced_task_update(
                    tx,
                    LeaseFence {
                        task_id: &task_id,
                        worker_id: &worker_id,
                        expected_epoch,
                    },
                    &now_sql,
                    &[],
                    &[],
                    &metrics,
                )?;

                let status = if succeeded {
                    ToolExecutionStatus::Succeeded
                } else {
                    ToolExecutionStatus::Failed
                };
                tx.execute(
                    "UPDATE tool_executions
                     SET status = ?1,
                         result_json = ?2,
                         evidence_meta_json = ?3,
                         error_message = ?4,
                         duration_ms = ?5,
                         finished_at = ?6
                     WHERE id = ?7",
                    rusqlite::params![
                        status.as_str(),
                        result_str,
                        evidence_str,
                        clean_err,
                        duration_ms,
                        now_sql,
                        tool_execution_id,
                    ],
                )
                .map_err(map_sql)?;

                if let Some(snap) = pdf_snapshot {
                    let exists: bool = tx
                        .query_row(
                            "SELECT EXISTS(
                                SELECT 1 FROM document_snapshots
                                WHERE task_id = ?1 AND source_path = ?2
                                  AND file_sha256 = ?3 AND extractor_version = ?4
                             )",
                            rusqlite::params![
                                task_id,
                                snap.source_path,
                                snap.file_sha256,
                                snap.extractor_version
                            ],
                            |r| r.get(0),
                        )
                        .map_err(map_sql)?;
                    if !exists {
                        let snap_id = ratm_domain::ids::new_ulid(Some(clock.now_ms()));
                        let pages_str =
                            serde_json::to_string(&snap.page_lines).map_err(map_json)?;
                        tx.execute(
                            "INSERT INTO document_snapshots
                             (id, task_id, source_path, file_sha256, extractor_version, page_lines_json, created_at)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                            rusqlite::params![
                                snap_id,
                                task_id,
                                snap.source_path,
                                snap.file_sha256,
                                snap.extractor_version,
                                pages_str,
                                now_sql,
                            ],
                        )
                        .map_err(map_sql)?;
                    }
                }

                let tool_name: String = tx
                    .query_row(
                        "SELECT tool_name FROM tool_executions WHERE id = ?1",
                        rusqlite::params![tool_execution_id],
                        |r| r.get(0),
                    )
                    .map_err(map_sql)?;
                insert_audit_event(
                    tx,
                    &task_id,
                    expected_epoch,
                    AuditEventType::ToolExecuted,
                    &worker_id,
                    &json!({
                        "tool_name": tool_name,
                        "status": status.as_str(),
                        "duration_ms": duration_ms,
                    }),
                    now,
                )?;
                Ok(())
            })
            .await
    }

    /// Mark a step `STEP_COMPLETED` once all its tool calls have settled.
    pub async fn mark_step_completed(
        &self,
        task_id: &str,
        worker_id: &str,
        expected_epoch: i64,
        step_id: &str,
    ) -> Result<(), DomainError> {
        let task_id = task_id.to_string();
        let worker_id = worker_id.to_string();
        let step_id = step_id.to_string();
        let clock = self.clock.clone();
        let metrics = self.metrics.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let now_sql = format_sqlite_utc(clock.now());
                fenced_task_update(
                    tx,
                    LeaseFence {
                        task_id: &task_id,
                        worker_id: &worker_id,
                        expected_epoch,
                    },
                    &now_sql,
                    &[],
                    &[],
                    &metrics,
                )?;
                tx.execute(
                    "UPDATE task_steps SET phase = ?1, completed_at = ?2 WHERE id = ?3",
                    rusqlite::params![StepPhase::StepCompleted.as_str(), now_sql, step_id],
                )
                .map_err(map_sql)?;
                Ok(())
            })
            .await
    }

    /// Load cached PDF virtual page-lines keyed by `(source_path, file_sha256)`.
    pub async fn load_pdf_snapshots(
        &self,
        task_id: &str,
    ) -> Result<HashMap<(String, String), BTreeMap<i64, Vec<String>>>, DomainError> {
        let task_id = task_id.to_string();
        self.pool
            .with_read(move |conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT source_path, file_sha256, page_lines_json
                         FROM document_snapshots
                         WHERE task_id = ?1",
                    )
                    .map_err(map_sql)?;
                let mut rows = stmt.query(rusqlite::params![task_id]).map_err(map_sql)?;
                let mut map = HashMap::new();
                while let Some(r) = rows.next().map_err(map_sql)? {
                    let source_path: String = r.get(0).map_err(map_sql)?;
                    let file_sha: String = r.get(1).map_err(map_sql)?;
                    let raw_pages: String = r.get(2).map_err(map_sql)?;
                    let parsed_str_map: BTreeMap<String, Vec<String>> =
                        serde_json::from_str(&raw_pages).map_err(map_json)?;
                    let mut int_map = BTreeMap::new();
                    for (k, v) in parsed_str_map {
                        if let Ok(page_no) = k.parse::<i64>() {
                            int_map.insert(page_no, v);
                        }
                    }
                    map.insert((source_path, file_sha), int_map);
                }
                Ok(map)
            })
            .await
    }

    /// Fenced terminal transition `RUNNING -> COMPLETED` persisting `final_output_json`.
    pub async fn complete_task(
        &self,
        task_id: &str,
        worker_id: &str,
        expected_epoch: i64,
        report: &ResearchReport,
    ) -> Result<TaskSummary, DomainError> {
        let task_id = task_id.to_string();
        let worker_id = worker_id.to_string();
        let report_str = serde_json::to_string(report).map_err(map_json)?;
        let finding_count = report.findings.len();
        let clock = self.clock.clone();
        let metrics = self.metrics.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let now = clock.now();
                let now_sql = format_sqlite_utc(now);
                let completed_str = TaskStatus::Completed.as_str().to_string();

                fenced_task_update(
                    tx,
                    LeaseFence {
                        task_id: &task_id,
                        worker_id: &worker_id,
                        expected_epoch,
                    },
                    &now_sql,
                    &[
                        "status = ?",
                        "lease_owner = NULL",
                        "lease_expires_at = NULL",
                        "final_output_json = ?",
                        "finished_at = ?",
                    ],
                    &[&completed_str, &report_str, &now_sql],
                    &metrics,
                )?;
                insert_audit_event(
                    tx,
                    &task_id,
                    expected_epoch,
                    AuditEventType::TaskCompleted,
                    &worker_id,
                    &json!({ "finding_count": finding_count }),
                    now,
                )?;
                metrics.inc("tasks_completed_total", 1);
                let updated =
                    fetch_task_by_id(tx, &task_id)?.ok_or(DomainError::TaskNotFound(task_id))?;
                Ok(updated.summary)
            })
            .await
    }

    /// Fenced terminal transition `RUNNING -> FAILED`.
    pub async fn fail_task(
        &self,
        task_id: &str,
        worker_id: &str,
        expected_epoch: i64,
        error_code: &str,
        error_message: &str,
    ) -> Result<TaskSummary, DomainError> {
        let task_id = task_id.to_string();
        let worker_id = worker_id.to_string();
        let error_code = error_code.to_string();
        let clean_msg = redact_text(error_message);
        let clock = self.clock.clone();
        let metrics = self.metrics.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let now = clock.now();
                let now_sql = format_sqlite_utc(now);
                let failed_str = TaskStatus::Failed.as_str().to_string();

                fenced_task_update(
                    tx,
                    LeaseFence {
                        task_id: &task_id,
                        worker_id: &worker_id,
                        expected_epoch,
                    },
                    &now_sql,
                    &[
                        "status = ?",
                        "lease_owner = NULL",
                        "lease_expires_at = NULL",
                        "last_error_code = ?",
                        "last_error_message = ?",
                        "finished_at = ?",
                    ],
                    &[&failed_str, &error_code, &clean_msg, &now_sql],
                    &metrics,
                )?;
                insert_audit_event(
                    tx,
                    &task_id,
                    expected_epoch,
                    AuditEventType::TaskFailed,
                    &worker_id,
                    &json!({ "error_code": error_code, "error_message": clean_msg }),
                    now,
                )?;
                let rat: String = clean_msg.chars().take(400).collect();
                insert_decision_entry(
                    tx,
                    &task_id,
                    0,
                    expected_epoch,
                    "terminal",
                    &format!("Task failed with {error_code}"),
                    &rat,
                    &format!("error_code={error_code}"),
                    "FAILED",
                    now,
                )?;
                metrics.inc("tasks_failed_total", 1);
                let updated =
                    fetch_task_by_id(tx, &task_id)?.ok_or(DomainError::TaskNotFound(task_id))?;
                Ok(updated.summary)
            })
            .await
    }

    /// Atomically persist an updated `ResearchPlan` and settle the `update_plan` tool call.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_research_plan(
        &self,
        task_id: &str,
        worker_id: &str,
        expected_epoch: i64,
        step_id: &str,
        tool_execution_id: &str,
        plan: &ResearchPlan,
        duration_ms: i64,
    ) -> Result<ResearchPlan, DomainError> {
        let task_id = task_id.to_string();
        let worker_id = worker_id.to_string();
        let step_id = step_id.to_string();
        let tool_execution_id = tool_execution_id.to_string();
        let plan = plan.clone();
        let clock = self.clock.clone();
        let metrics = self.metrics.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let now = clock.now();
                let now_sql = format_sqlite_utc(now);
                let plan_str = serde_json::to_string(&plan).map_err(map_json)?;

                fenced_task_update(
                    tx,
                    LeaseFence {
                        task_id: &task_id,
                        worker_id: &worker_id,
                        expected_epoch,
                    },
                    &now_sql,
                    &["research_plan_json = ?"],
                    &[&plan_str],
                    &metrics,
                )?;
                tx.execute(
                    "UPDATE task_steps SET phase = ?1 WHERE id = ?2",
                    rusqlite::params![StepPhase::ExecutingTools.as_str(), step_id],
                )
                .map_err(map_sql)?;

                let verified_count = plan
                    .sub_questions
                    .iter()
                    .filter(|sq| sq.status == PlanItemStatus::Verified)
                    .count();
                let result_payload = json!({
                    "updated": true,
                    "objective": plan.objective,
                    "sub_question_count": plan.sub_questions.len(),
                    "verified_count": verified_count,
                    "updated_at_step": plan.updated_at_step,
                });
                let result_str = serde_json::to_string(&result_payload).map_err(map_json)?;
                tx.execute(
                    "UPDATE tool_executions
                     SET status = ?1,
                         attempt_count = attempt_count + 1,
                         result_json = ?2,
                         error_message = NULL,
                         duration_ms = ?3,
                         finished_at = ?4
                     WHERE id = ?5",
                    rusqlite::params![
                        ToolExecutionStatus::Succeeded.as_str(),
                        result_str,
                        duration_ms,
                        now_sql,
                        tool_execution_id,
                    ],
                )
                .map_err(map_sql)?;

                insert_audit_event(
                    tx,
                    &task_id,
                    expected_epoch,
                    AuditEventType::PlanUpdated,
                    &worker_id,
                    &result_payload,
                    now,
                )?;
                insert_audit_event(
                    tx,
                    &task_id,
                    expected_epoch,
                    AuditEventType::ToolExecuted,
                    &worker_id,
                    &json!({
                        "tool_name": "update_plan",
                        "status": ToolExecutionStatus::Succeeded.as_str(),
                        "duration_ms": duration_ms,
                    }),
                    now,
                )?;
                let pointer: String = plan
                    .sub_questions
                    .iter()
                    .take(6)
                    .map(|sq| format!("{}:{}", sq.id, sq.status.as_str()))
                    .collect::<Vec<_>>()
                    .join("; ");
                let obj_snip: String = plan.objective.chars().take(300).collect();
                insert_decision_entry(
                    tx,
                    &task_id,
                    plan.updated_at_step,
                    expected_epoch,
                    "plan",
                    &format!(
                        "Updated research plan ({verified_count}/{} verified)",
                        plan.sub_questions.len()
                    ),
                    &obj_snip,
                    &pointer,
                    "plan_pinned",
                    now,
                )?;
                Ok(plan)
            })
            .await
    }

    /// Single-transaction W6 commit for `submit_report` verdict, critic check, and task transition.
    pub async fn finalize_submit_report(
        &self,
        params: FinalizeSubmitParams,
    ) -> Result<Option<TaskSummary>, DomainError> {
        let clock = self.clock.clone();
        let metrics = self.metrics.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let Some(task_row) = fetch_task_by_id(tx, &params.task_id)? else {
                    return Err(DomainError::TaskNotFound(params.task_id));
                };
                let now = clock.now();
                let now_sql = format_sqlite_utc(now);
                let fence = LeaseFence {
                    task_id: &params.task_id,
                    worker_id: &params.worker_id,
                    expected_epoch: params.expected_epoch,
                };
                // First assert lease ownership atomically under BEGIN IMMEDIATE
                fenced_task_update(tx, fence, &now_sql, &[], &[], &metrics)?;

                let step_seq = fetch_step_seq(tx, &params.step_id)?;

                if !params.verifier_enabled {
                    let Some(parsed_report) = params.parsed_report else {
                        let clean_err = redact_text(
                            params
                                .error_feedback
                                .as_deref()
                                .unwrap_or("Invalid ResearchReport schema"),
                        );
                        tx.execute(
                            "UPDATE tool_executions
                             SET status = ?1, attempt_count = attempt_count + 1,
                                 result_json = NULL, error_message = ?2,
                                 duration_ms = 0, finished_at = ?3
                             WHERE id = ?4",
                            rusqlite::params![
                                ToolExecutionStatus::Failed.as_str(),
                                clean_err,
                                now_sql,
                                params.tool_execution_id,
                            ],
                        )
                        .map_err(map_sql)?;
                        insert_audit_event(
                            tx,
                            &params.task_id,
                            params.expected_epoch,
                            AuditEventType::ToolExecuted,
                            &params.worker_id,
                            &json!({
                                "tool_name": "submit_report",
                                "status": ToolExecutionStatus::Failed.as_str(),
                                "duration_ms": 0,
                            }),
                            now,
                        )?;
                        return Ok(None);
                    };

                    assert_transition(task_row.summary.status, TaskStatus::Completed)?;
                    let tool_res =
                        serde_json::to_string(&json!({ "accepted": true, "verifier_enabled": false }))
                            .map_err(map_json)?;
                    tx.execute(
                        "UPDATE tool_executions
                         SET status = ?1, attempt_count = attempt_count + 1,
                             result_json = ?2, error_message = NULL,
                             duration_ms = 0, finished_at = ?3
                         WHERE id = ?4",
                        rusqlite::params![
                            ToolExecutionStatus::Succeeded.as_str(),
                            tool_res,
                            now_sql,
                            params.tool_execution_id,
                        ],
                    )
                    .map_err(map_sql)?;
                    tx.execute(
                        "UPDATE task_steps SET phase = ?1, completed_at = ?2 WHERE id = ?3",
                        rusqlite::params![
                            StepPhase::StepCompleted.as_str(),
                            now_sql,
                            params.step_id
                        ],
                    )
                    .map_err(map_sql)?;

                    let completed_str = TaskStatus::Completed.as_str().to_string();
                    let report_str = serde_json::to_string(&parsed_report).map_err(map_json)?;
                    fenced_task_update(
                        tx,
                        fence,
                        &now_sql,
                        &[
                            "status = ?",
                            "lease_owner = NULL",
                            "lease_expires_at = NULL",
                            "final_output_json = ?",
                            "finished_at = ?",
                        ],
                        &[&completed_str, &report_str, &now_sql],
                        &metrics,
                    )?;
                    insert_audit_event(
                        tx,
                        &params.task_id,
                        params.expected_epoch,
                        AuditEventType::ToolExecuted,
                        &params.worker_id,
                        &json!({
                            "tool_name": "submit_report",
                            "status": ToolExecutionStatus::Succeeded.as_str(),
                            "duration_ms": 0,
                        }),
                        now,
                    )?;
                    insert_audit_event(
                        tx,
                        &params.task_id,
                        params.expected_epoch,
                        AuditEventType::TaskCompleted,
                        &params.worker_id,
                        &json!({ "finding_count": parsed_report.findings.len() }),
                        now,
                    )?;
                    metrics.inc("tasks_completed_total", 1);
                    let updated = fetch_task_by_id(tx, &params.task_id)?
                        .ok_or(DomainError::TaskNotFound(params.task_id))?;
                    return Ok(Some(updated.summary));
                }

                let verdict = params.verdict.ok_or_else(|| {
                    DomainError::Storage("verifier_enabled requires ValidationVerdict".to_string())
                })?;
                let critic_passed = params
                    .critic_verdict
                    .as_ref()
                    .is_none_or(CriticVerdict::passed);
                let combined_passed =
                    verdict.passed() && critic_passed && params.parsed_report.is_some();

                let existing_retry: Option<i64> = tx
                    .query_row(
                        "SELECT retry_seq FROM validation_records WHERE task_id = ?1 AND step_id = ?2",
                        rusqlite::params![params.task_id, params.step_id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(map_sql)?;

                let retry_count = if let Some(existing) = existing_retry {
                    existing
                } else {
                    let rc = if combined_passed {
                        task_row.summary.validation_retry_count
                    } else {
                        task_row.summary.validation_retry_count + 1
                    };
                    fenced_task_update(
                        tx,
                        fence,
                        &now_sql,
                        &["validation_retry_count = ?"],
                        &[&rc],
                        &metrics,
                    )?;
                    let val_id = ratm_domain::ids::new_ulid(Some(clock.now_ms()));
                    let viol_str =
                        serde_json::to_string(&verdict.violations).map_err(map_json)?;
                    tx.execute(
                        "INSERT INTO validation_records
                         (id, task_id, step_id, retry_seq, schema_passed, provenance_passed,
                          anchor_passed, violations_json, created_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                        rusqlite::params![
                            val_id,
                            params.task_id,
                            params.step_id,
                            rc,
                            verdict.schema_passed,
                            verdict.provenance_passed,
                            verdict.anchor_passed,
                            viol_str,
                            now_sql,
                        ],
                    )
                    .map_err(map_sql)?;

                    if verdict.passed() {
                        insert_audit_event(
                            tx,
                            &params.task_id,
                            params.expected_epoch,
                            AuditEventType::ValidationPassed,
                            &params.worker_id,
                            &json!({ "retry_seq": rc }),
                            now,
                        )?;
                    } else {
                        metrics.inc("citation_violations_total", verdict.violations.len() as u64);
                        let codes: Vec<&str> =
                            verdict.violations.iter().map(|v| v.code.as_str()).collect();
                        insert_audit_event(
                            tx,
                            &params.task_id,
                            params.expected_epoch,
                            AuditEventType::ValidationFailed,
                            &params.worker_id,
                            &json!({ "retry_seq": rc, "violation_codes": codes }),
                            now,
                        )?;
                        let rat: String = verdict
                            .violations
                            .iter()
                            .take(5)
                            .map(|v| v.code.as_str())
                            .collect::<Vec<_>>()
                            .join("; ");
                        insert_decision_entry(
                            tx,
                            &params.task_id,
                            step_seq,
                            params.expected_epoch,
                            "verification",
                            &format!("Rejected submit_report draft (retry #{rc})"),
                            &rat,
                            &format!("violations={}", verdict.violations.len()),
                            "self_repair_requested",
                            now,
                        )?;
                    }
                    rc
                };

                if let Some(ref cv) = params.critic_verdict {
                    let cv_str = serde_json::to_string(cv).map_err(map_json)?;
                    fenced_task_update(
                        tx,
                        fence,
                        &now_sql,
                        &["critic_verdict_json = ?", "critic_model_name = ?"],
                        &[&cv_str, &cv.critic_model],
                        &metrics,
                    )?;
                    insert_audit_event(
                        tx,
                        &params.task_id,
                        params.expected_epoch,
                        if cv.passed() {
                            AuditEventType::CriticPassed
                        } else {
                            AuditEventType::CriticRejected
                        },
                        &format!("critic:{}", cv.critic_model),
                        &json!({
                            "verdict": cv.verdict.as_str(),
                            "issue_count": cv.issues.len(),
                            "discarded_unverified_issues": cv.discarded_unverified_issues,
                        }),
                        now,
                    )?;
                    let sum_snip: String = cv.summary.chars().take(300).collect();
                    insert_decision_entry(
                        tx,
                        &params.task_id,
                        step_seq,
                        params.expected_epoch,
                        "critic",
                        &format!("Layer-4 critic verdict: {}", cv.verdict.as_str()),
                        &sum_snip,
                        &format!("critic={};issues={}", cv.critic_model, cv.issues.len()),
                        cv.verdict.as_str(),
                        now,
                    )?;
                }

                if combined_passed
                    && let Some(parsed_report) = params.parsed_report
                {
                    assert_transition(task_row.summary.status, TaskStatus::Completed)?;
                    let tool_res =
                        serde_json::to_string(&json!({ "accepted": true })).map_err(map_json)?;
                    tx.execute(
                        "UPDATE tool_executions
                         SET status = ?1, attempt_count = attempt_count + 1,
                             result_json = ?2, error_message = NULL,
                             duration_ms = 0, finished_at = ?3
                         WHERE id = ?4",
                        rusqlite::params![
                            ToolExecutionStatus::Succeeded.as_str(),
                            tool_res,
                            now_sql,
                            params.tool_execution_id,
                        ],
                    )
                    .map_err(map_sql)?;
                    tx.execute(
                        "UPDATE task_steps SET phase = ?1, completed_at = ?2 WHERE id = ?3",
                        rusqlite::params![
                            StepPhase::StepCompleted.as_str(),
                            now_sql,
                            params.step_id
                        ],
                    )
                    .map_err(map_sql)?;

                    let completed_str = TaskStatus::Completed.as_str().to_string();
                    let report_str = serde_json::to_string(&parsed_report).map_err(map_json)?;
                    fenced_task_update(
                        tx,
                        fence,
                        &now_sql,
                        &[
                            "status = ?",
                            "lease_owner = NULL",
                            "lease_expires_at = NULL",
                            "final_output_json = ?",
                            "finished_at = ?",
                        ],
                        &[&completed_str, &report_str, &now_sql],
                        &metrics,
                    )?;
                    insert_audit_event(
                        tx,
                        &params.task_id,
                        params.expected_epoch,
                        AuditEventType::ToolExecuted,
                        &params.worker_id,
                        &json!({
                            "tool_name": "submit_report",
                            "status": ToolExecutionStatus::Succeeded.as_str(),
                            "duration_ms": 0,
                        }),
                        now,
                    )?;
                    insert_audit_event(
                        tx,
                        &params.task_id,
                        params.expected_epoch,
                        AuditEventType::TaskCompleted,
                        &params.worker_id,
                        &json!({ "finding_count": parsed_report.findings.len() }),
                        now,
                    )?;
                    let sum_snip: String = parsed_report.summary.chars().take(300).collect();
                    insert_decision_entry(
                        tx,
                        &params.task_id,
                        step_seq,
                        params.expected_epoch,
                        "terminal",
                        &format!(
                            "Accepted verified report ({} findings)",
                            parsed_report.findings.len()
                        ),
                        &sum_snip,
                        &format!("validation_retries={retry_count}"),
                        "COMPLETED",
                        now,
                    )?;
                    metrics.inc("tasks_completed_total", 1);
                    let updated = fetch_task_by_id(tx, &params.task_id)?
                        .ok_or(DomainError::TaskNotFound(params.task_id))?;
                    return Ok(Some(updated.summary));
                }

                let clean_feedback = redact_text(
                    params
                        .error_feedback
                        .as_deref()
                        .unwrap_or("Citation Integrity check failed"),
                );
                tx.execute(
                    "UPDATE tool_executions
                     SET status = ?1, attempt_count = attempt_count + 1,
                         result_json = NULL, error_message = ?2,
                         duration_ms = 0, finished_at = ?3
                     WHERE id = ?4",
                    rusqlite::params![
                        ToolExecutionStatus::Failed.as_str(),
                        clean_feedback,
                        now_sql,
                        params.tool_execution_id,
                    ],
                )
                .map_err(map_sql)?;
                insert_audit_event(
                    tx,
                    &params.task_id,
                    params.expected_epoch,
                    AuditEventType::ToolExecuted,
                    &params.worker_id,
                    &json!({
                        "tool_name": "submit_report",
                        "status": ToolExecutionStatus::Failed.as_str(),
                        "duration_ms": 0,
                    }),
                    now,
                )?;

                if retry_count > params.max_validation_retries {
                    assert_transition(task_row.summary.status, TaskStatus::Failed)?;
                    tx.execute(
                        "UPDATE task_steps SET phase = ?1, completed_at = ?2 WHERE id = ?3",
                        rusqlite::params![
                            StepPhase::StepCompleted.as_str(),
                            now_sql,
                            params.step_id
                        ],
                    )
                    .map_err(map_sql)?;

                    let fail_code = if verdict.passed() && !critic_passed {
                        "CRITIC_INTERROGATION_FAILED"
                    } else {
                        "CITATION_INTEGRITY_FAILED"
                    };
                    let fail_msg = redact_text(&format!(
                        "Exhausted max_validation_retries ({}): {clean_feedback}",
                        params.max_validation_retries
                    ));
                    let failed_str = TaskStatus::Failed.as_str().to_string();
                    fenced_task_update(
                        tx,
                        fence,
                        &now_sql,
                        &[
                            "status = ?",
                            "lease_owner = NULL",
                            "lease_expires_at = NULL",
                            "last_error_code = ?",
                            "last_error_message = ?",
                            "finished_at = ?",
                        ],
                        &[&failed_str, &fail_code, &fail_msg, &now_sql],
                        &metrics,
                    )?;
                    insert_audit_event(
                        tx,
                        &params.task_id,
                        params.expected_epoch,
                        AuditEventType::TaskFailed,
                        &params.worker_id,
                        &json!({ "error_code": fail_code, "error_message": fail_msg }),
                        now,
                    )?;
                    let rat: String = fail_msg.chars().take(300).collect();
                    insert_decision_entry(
                        tx,
                        &params.task_id,
                        step_seq,
                        params.expected_epoch,
                        "terminal",
                        &format!("Task failed after validation retry exhaustion ({fail_code})"),
                        &rat,
                        &format!("retry_count={retry_count}"),
                        "FAILED",
                        now,
                    )?;
                    metrics.inc("tasks_failed_total", 1);
                    let updated = fetch_task_by_id(tx, &params.task_id)?
                        .ok_or(DomainError::TaskNotFound(params.task_id))?;
                    return Ok(Some(updated.summary));
                }

                Ok(None)
            })
            .await
    }

    /// TEST-ONLY broken completion helper used exclusively for mutation falsification tests.
    #[cfg(test)]
    pub(crate) async fn complete_task_unfenced_for_falsification(
        &self,
        task_id: &str,
        report: &ResearchReport,
    ) -> Result<TaskSummary, DomainError> {
        let task_id = task_id.to_string();
        let report_str = serde_json::to_string(report).map_err(map_json)?;
        let clock = self.clock.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let now_sql = format_sqlite_utc(clock.now());
                let completed_str = TaskStatus::Completed.as_str().to_string();
                crate::fence::unfenced_task_update_for_falsification(
                    tx,
                    &task_id,
                    &now_sql,
                    &[
                        "status = ?",
                        "lease_owner = NULL",
                        "lease_expires_at = NULL",
                        "final_output_json = ?",
                        "finished_at = ?",
                    ],
                    &[&completed_str, &report_str, &now_sql],
                )?;
                let updated =
                    fetch_task_by_id(tx, &task_id)?.ok_or(DomainError::TaskNotFound(task_id))?;
                Ok(updated.summary)
            })
            .await
    }
}
