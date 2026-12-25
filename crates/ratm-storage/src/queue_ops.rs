//! Queue polling, lease lifecycle, cancellation, and backoff retry operations.

use chrono::Duration;
use ratm_domain::enums::{AuditEventType, TaskStatus};
use ratm_domain::errors::DomainError;
use ratm_domain::models::{TaskBudget, TaskCreate, TaskSummary};
use ratm_domain::redaction::redact_text;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};

use crate::connection::{format_sqlite_utc, parse_sqlite_utc};
use crate::fence::{
    LeaseFence, apply_client_cancel_row, claim_pending_task_row, fenced_task_update,
    reap_expired_task_row,
};
use crate::records::{
    AuditEventRecord, CANONICAL_POLL_SQL, ClaimedLease, TASK_SELECT_COLUMNS, fetch_task_by_id,
    fetch_task_by_idempotency_key, insert_audit_event, insert_decision_entry, map_json, map_sql,
    row_to_full_task,
};
use crate::repository::TaskRepository;

impl TaskRepository {
    /// Idempotently enqueue a new `PENDING` task inside a `BEGIN IMMEDIATE` transaction.
    pub async fn create_task(
        &self,
        payload: TaskCreate,
        actor: &str,
    ) -> Result<TaskSummary, DomainError> {
        payload
            .validate()
            .map_err(|msg| DomainError::fatal("VALIDATION_ERROR", msg))?;
        let actor = actor.to_string();
        let clock = self.clock.clone();
        let metrics = self.metrics.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                if let Some(ref key) = payload.client_idempotency_key
                    && let Some(existing) = fetch_task_by_idempotency_key(tx, key)?
                {
                    let same_params = existing.summary.goal_prompt == payload.goal_prompt
                        && existing.summary.workspace_root == payload.workspace_root
                        && existing.summary.model_name == payload.model_name
                        && existing.summary.prompt_version == payload.prompt_version
                        && existing.summary.enable_critic == payload.enable_critic
                        && existing.summary.critic_model_name == payload.critic_model_name;
                    if !same_params {
                        return Err(DomainError::IdempotencyConflict(format!(
                            "Idempotency-Key '{key}' already used with different task parameters"
                        )));
                    }
                    return Ok(existing.summary);
                }

                let now = clock.now();
                let now_sql = format_sqlite_utc(now);
                let task_id = ratm_domain::ids::new_ulid(Some(clock.now_ms()));

                tx.execute(
                    "INSERT INTO tasks (
                        id, client_idempotency_key, status, cancel_requested,
                        goal_prompt, workspace_root, workspace_trusted,
                        enable_critic, critic_model_name, critic_verdict_json, research_plan_json,
                        available_at, lease_owner, lease_epoch, lease_expires_at,
                        attempt_count, max_attempts, resume_count, uncertain_llm_calls,
                        validation_retry_count, max_validation_retries,
                        max_steps, max_context_tokens, max_total_tokens,
                        prompt_tokens, completion_tokens,
                        prompt_version, model_name,
                        final_output_json, last_error_code, last_error_message,
                        created_at, updated_at, started_at, finished_at
                    ) VALUES (
                        ?1, ?2, ?3, 0,
                        ?4, ?5, ?6,
                        ?7, ?8, NULL, NULL,
                        ?9, NULL, 0, NULL,
                        0, ?10, 0, 0,
                        0, ?11,
                        ?12, ?13, ?14,
                        0, 0,
                        ?15, ?16,
                        NULL, NULL, NULL,
                        ?9, ?9, NULL, NULL
                    )",
                    rusqlite::params![
                        task_id,
                        payload.client_idempotency_key,
                        TaskStatus::Pending.as_str(),
                        payload.goal_prompt,
                        payload.workspace_root,
                        payload.workspace_trusted,
                        payload.enable_critic,
                        payload.critic_model_name,
                        now_sql,
                        payload.budget.max_attempts,
                        payload.budget.max_validation_retries,
                        payload.budget.max_steps,
                        payload.budget.max_context_tokens,
                        payload.budget.max_total_tokens,
                        payload.prompt_version,
                        payload.model_name,
                    ],
                )
                .map_err(map_sql)?;

                insert_audit_event(
                    tx,
                    &task_id,
                    0,
                    AuditEventType::TaskCreated,
                    &actor,
                    &json!({
                        "model_name": payload.model_name,
                        "prompt_version": payload.prompt_version,
                        "workspace_root": payload.workspace_root,
                        "enable_critic": payload.enable_critic,
                    }),
                    now,
                )?;
                metrics.inc("tasks_submitted_total", 1);

                let row =
                    fetch_task_by_id(tx, &task_id)?.ok_or(DomainError::TaskNotFound(task_id))?;
                Ok(row.summary)
            })
            .await
    }

    /// Fetch a single task summary by ULID.
    pub async fn get_task(&self, task_id: &str) -> Result<Option<TaskSummary>, DomainError> {
        let task_id = task_id.to_string();
        self.pool
            .with_read(move |conn| Ok(fetch_task_by_id(conn, &task_id)?.map(|r| r.summary)))
            .await
    }

    /// Fetch configured budget guardrails for a task.
    pub async fn get_task_budget(&self, task_id: &str) -> Result<Option<TaskBudget>, DomainError> {
        let task_id = task_id.to_string();
        self.pool
            .with_read(move |conn| Ok(fetch_task_by_id(conn, &task_id)?.map(|r| r.budget)))
            .await
    }

    /// Return `final_output_json` for a completed task.
    pub async fn get_final_report(&self, task_id: &str) -> Result<Option<Value>, DomainError> {
        let task_id = task_id.to_string();
        self.pool
            .with_read(move |conn| {
                Ok(fetch_task_by_id(conn, &task_id)?.and_then(|r| r.final_output_json))
            })
            .await
    }

    /// Return recent tasks ordered newest-first.
    pub async fn list_tasks(&self, limit: i64) -> Result<Vec<TaskSummary>, DomainError> {
        self.pool
            .with_read(move |conn| {
                let sql = format!(
                    "SELECT {TASK_SELECT_COLUMNS} FROM tasks ORDER BY created_at DESC, id DESC LIMIT ?1"
                );
                let mut stmt = conn.prepare(&sql).map_err(map_sql)?;
                let mut rows = stmt.query(rusqlite::params![limit]).map_err(map_sql)?;
                let mut out = Vec::new();
                while let Some(row) = rows.next().map_err(map_sql)? {
                    out.push(row_to_full_task(row)?.summary);
                }
                Ok(out)
            })
            .await
    }

    /// Fetch audit stream events after monotonic SSE cursor `after_id`.
    pub async fn list_audit_events(
        &self,
        task_id: &str,
        after_id: i64,
        limit: i64,
    ) -> Result<Vec<AuditEventRecord>, DomainError> {
        let task_id = task_id.to_string();
        self.pool
            .with_read(move |conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT id, task_id, lease_epoch, event_type, actor, payload_json, created_at
                         FROM audit_events
                         WHERE task_id = ?1 AND id > ?2
                         ORDER BY id ASC
                         LIMIT ?3",
                    )
                    .map_err(map_sql)?;
                let mut rows = stmt
                    .query(rusqlite::params![task_id, after_id, limit])
                    .map_err(map_sql)?;
                let mut out = Vec::new();
                while let Some(row) = rows.next().map_err(map_sql)? {
                    let payload_raw: String = row.get(5).map_err(map_sql)?;
                    let created_raw: String = row.get(6).map_err(map_sql)?;
                    out.push(AuditEventRecord {
                        id: row.get(0).map_err(map_sql)?,
                        task_id: row.get(1).map_err(map_sql)?,
                        lease_epoch: row.get(2).map_err(map_sql)?,
                        event_type: row.get(3).map_err(map_sql)?,
                        actor: row.get(4).map_err(map_sql)?,
                        payload: serde_json::from_str(&payload_raw).map_err(map_json)?,
                        created_at: parse_sqlite_utc(&created_raw)?,
                    });
                }
                Ok(out)
            })
            .await
    }

    /// Atomically claim the next schedulable `PENDING` task using `CANONICAL_POLL_SQL`.
    pub async fn acquire_next_lease(
        &self,
        worker_id: &str,
        lease_seconds: i64,
    ) -> Result<Option<ClaimedLease>, DomainError> {
        let worker_id = worker_id.to_string();
        let clock = self.clock.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let now = clock.now();
                let now_sql = format_sqlite_utc(now);
                let candidate_id: Option<String> = tx
                    .query_row(CANONICAL_POLL_SQL, rusqlite::params![now_sql], |r| r.get(0))
                    .optional()
                    .map_err(map_sql)?;
                let Some(task_id) = candidate_id else {
                    return Ok(None);
                };
                let Some(row) = fetch_task_by_id(tx, &task_id)? else {
                    return Ok(None);
                };
                let new_epoch = row.summary.lease_epoch + 1;
                let expires_at = now + Duration::seconds(lease_seconds);
                let expires_sql = format_sqlite_utc(expires_at);

                claim_pending_task_row(
                    tx,
                    &task_id,
                    &worker_id,
                    new_epoch,
                    &now_sql,
                    &expires_sql,
                )?;
                insert_audit_event(
                    tx,
                    &task_id,
                    new_epoch,
                    AuditEventType::LeaseAcquired,
                    &worker_id,
                    &json!({ "lease_expires_at": expires_at.to_rfc3339() }),
                    now,
                )?;
                let updated =
                    fetch_task_by_id(tx, &task_id)?.ok_or(DomainError::TaskNotFound(task_id))?;
                Ok(Some(ClaimedLease {
                    task: updated.summary,
                    budget: updated.budget,
                    worker_id,
                    lease_epoch: new_epoch,
                    lease_expires_at: expires_at,
                }))
            })
            .await
    }

    /// Atomically claim a specific `PENDING` task iff `available_at <= now`.
    pub async fn acquire_lease_for_task(
        &self,
        task_id: &str,
        worker_id: &str,
        lease_seconds: i64,
    ) -> Result<Option<ClaimedLease>, DomainError> {
        let task_id = task_id.to_string();
        let worker_id = worker_id.to_string();
        let clock = self.clock.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let now = clock.now();
                let Some(row) = fetch_task_by_id(tx, &task_id)? else {
                    return Ok(None);
                };
                if row.summary.status != TaskStatus::Pending || row.available_at > now {
                    return Ok(None);
                }
                let new_epoch = row.summary.lease_epoch + 1;
                let expires_at = now + Duration::seconds(lease_seconds);
                let now_sql = format_sqlite_utc(now);
                let expires_sql = format_sqlite_utc(expires_at);

                claim_pending_task_row(
                    tx,
                    &task_id,
                    &worker_id,
                    new_epoch,
                    &now_sql,
                    &expires_sql,
                )?;
                insert_audit_event(
                    tx,
                    &task_id,
                    new_epoch,
                    AuditEventType::LeaseAcquired,
                    &worker_id,
                    &json!({ "lease_expires_at": expires_at.to_rfc3339() }),
                    now,
                )?;
                let updated =
                    fetch_task_by_id(tx, &task_id)?.ok_or(DomainError::TaskNotFound(task_id))?;
                Ok(Some(ClaimedLease {
                    task: updated.summary,
                    budget: updated.budget,
                    worker_id,
                    lease_epoch: new_epoch,
                    lease_expires_at: expires_at,
                }))
            })
            .await
    }

    /// Extend `lease_expires_at` iff `(worker_id, expected_epoch)` still owns the lease.
    /// Returns current `cancel_requested` flag.
    pub async fn renew_lease(
        &self,
        task_id: &str,
        worker_id: &str,
        expected_epoch: i64,
        lease_seconds: i64,
    ) -> Result<bool, DomainError> {
        let task_id = task_id.to_string();
        let worker_id = worker_id.to_string();
        let clock = self.clock.clone();
        let metrics = self.metrics.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let now = clock.now();
                let now_sql = format_sqlite_utc(now);
                let expires_sql = format_sqlite_utc(now + Duration::seconds(lease_seconds));
                fenced_task_update(
                    tx,
                    LeaseFence {
                        task_id: &task_id,
                        worker_id: &worker_id,
                        expected_epoch,
                    },
                    &now_sql,
                    &["lease_expires_at = ?"],
                    &[&expires_sql],
                    &metrics,
                )?;
                let cancel_requested: bool = tx
                    .query_row(
                        "SELECT cancel_requested FROM tasks WHERE id = ?1",
                        rusqlite::params![task_id],
                        |r| r.get(0),
                    )
                    .map_err(map_sql)?;
                Ok(cancel_requested)
            })
            .await
    }

    /// Recover `RUNNING` tasks whose `lease_expires_at < clock.now()`.
    pub async fn reap_expired_leases(&self, actor: &str) -> Result<usize, DomainError> {
        let actor = actor.to_string();
        let clock = self.clock.clone();
        let metrics = self.metrics.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let now = clock.now();
                let now_sql = format_sqlite_utc(now);
                let sql = format!(
                    "SELECT {TASK_SELECT_COLUMNS}
                     FROM tasks
                     WHERE status = ?1
                       AND lease_expires_at IS NOT NULL
                       AND lease_expires_at < ?2"
                );
                let expired = {
                    let mut stmt = tx.prepare(&sql).map_err(map_sql)?;
                    let mut rows = stmt
                        .query(rusqlite::params![TaskStatus::Running.as_str(), now_sql])
                        .map_err(map_sql)?;
                    let mut list = Vec::new();
                    while let Some(r) = rows.next().map_err(map_sql)? {
                        list.push(row_to_full_task(r)?);
                    }
                    list
                };

                for item in &expired {
                    let s = &item.summary;
                    let stale_owner = s.lease_owner.as_deref().unwrap_or("unknown");
                    if s.cancel_requested {
                        reap_expired_task_row(tx, &s.id, true, s.resume_count, &now_sql)?;
                        insert_audit_event(
                            tx,
                            &s.id,
                            s.lease_epoch,
                            AuditEventType::TaskCancelled,
                            &actor,
                            &json!({ "reason": "expired_lease_with_cancel_requested" }),
                            now,
                        )?;
                        insert_decision_entry(
                            tx,
                            &s.id,
                            0,
                            s.lease_epoch,
                            "reaper",
                            "Cancelled expired task with pending cancel_requested",
                            &format!("Lease owned by {stale_owner} expired after cancel request."),
                            &format!("epoch={}", s.lease_epoch),
                            "CANCELLED",
                            now,
                        )?;
                        metrics.inc("tasks_cancelled_total", 1);
                    } else {
                        let next_resume = s.resume_count + 1;
                        reap_expired_task_row(tx, &s.id, false, next_resume, &now_sql)?;
                        insert_audit_event(
                            tx,
                            &s.id,
                            s.lease_epoch,
                            AuditEventType::LeaseRecovered,
                            &actor,
                            &json!({
                                "previous_owner": s.lease_owner,
                                "resume_count": next_resume,
                            }),
                            now,
                        )?;
                        insert_decision_entry(
                            tx,
                            &s.id,
                            0,
                            s.lease_epoch,
                            "reaper",
                            &format!("Requeued expired lease for resume #{next_resume}"),
                            &format!(
                                "Worker '{stale_owner}' stopped renewing before lease expiry."
                            ),
                            &format!("previous_epoch={}", s.lease_epoch),
                            "PENDING",
                            now,
                        )?;
                        metrics.inc("lease_recoveries_total", 1);
                    }
                }
                Ok(expired.len())
            })
            .await
    }

    /// Cancel immediately if `PENDING`, or set `cancel_requested = true` if `RUNNING`.
    pub async fn request_cancel(
        &self,
        task_id: &str,
        actor: &str,
        reason: &str,
    ) -> Result<TaskSummary, DomainError> {
        let task_id = task_id.to_string();
        let actor = actor.to_string();
        let reason = reason.to_string();
        let clock = self.clock.clone();
        let metrics = self.metrics.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let Some(row) = fetch_task_by_id(tx, &task_id)? else {
                    return Err(DomainError::TaskNotFound(task_id));
                };
                let current = row.summary.status;
                if current.is_terminal() {
                    return Ok(row.summary);
                }

                let now = clock.now();
                let now_sql = format_sqlite_utc(now);
                apply_client_cancel_row(tx, &task_id, current, &now_sql)?;

                if current == TaskStatus::Pending {
                    let msg = if reason.is_empty() {
                        "cancelled_while_pending"
                    } else {
                        &reason
                    };
                    insert_audit_event(
                        tx,
                        &task_id,
                        row.summary.lease_epoch,
                        AuditEventType::TaskCancelled,
                        &actor,
                        &json!({ "reason": msg }),
                        now,
                    )?;
                    metrics.inc("tasks_cancelled_total", 1);
                } else {
                    let msg = if reason.is_empty() {
                        "cooperative_cancel_requested"
                    } else {
                        &reason
                    };
                    insert_audit_event(
                        tx,
                        &task_id,
                        row.summary.lease_epoch,
                        AuditEventType::CancelRequested,
                        &actor,
                        &json!({ "reason": msg }),
                        now,
                    )?;
                }

                let updated =
                    fetch_task_by_id(tx, &task_id)?.ok_or(DomainError::TaskNotFound(task_id))?;
                Ok(updated.summary)
            })
            .await
    }

    /// Fenced transition `RUNNING -> CANCELLED` when worker observes `cancel_requested`.
    pub async fn confirm_cancelled(
        &self,
        task_id: &str,
        worker_id: &str,
        expected_epoch: i64,
    ) -> Result<TaskSummary, DomainError> {
        let task_id = task_id.to_string();
        let worker_id = worker_id.to_string();
        let clock = self.clock.clone();
        let metrics = self.metrics.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let now = clock.now();
                let now_sql = format_sqlite_utc(now);
                let cancelled_str = TaskStatus::Cancelled.as_str().to_string();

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
                        "finished_at = ?",
                    ],
                    &[&cancelled_str, &now_sql],
                    &metrics,
                )?;
                insert_audit_event(
                    tx,
                    &task_id,
                    expected_epoch,
                    AuditEventType::TaskCancelled,
                    &worker_id,
                    &json!({ "reason": "worker_cooperative_exit" }),
                    now,
                )?;
                insert_decision_entry(
                    tx,
                    &task_id,
                    0,
                    expected_epoch,
                    "cancel",
                    "Worker exited cooperatively after cancel_requested",
                    "Observed cancel_requested flag and released lease cleanly.",
                    &format!("worker={worker_id}"),
                    "CANCELLED",
                    now,
                )?;
                metrics.inc("tasks_cancelled_total", 1);

                let updated =
                    fetch_task_by_id(tx, &task_id)?.ok_or(DomainError::TaskNotFound(task_id))?;
                Ok(updated.summary)
            })
            .await
    }

    /// Fenced transition `RUNNING -> PENDING` with `available_at = now + backoff_seconds`.
    pub async fn schedule_retry(
        &self,
        task_id: &str,
        worker_id: &str,
        expected_epoch: i64,
        backoff_seconds: f64,
        error_code: &str,
        error_message: &str,
    ) -> Result<TaskSummary, DomainError> {
        let task_id = task_id.to_string();
        let worker_id = worker_id.to_string();
        let error_code = error_code.to_string();
        let error_message = error_message.to_string();
        let clock = self.clock.clone();
        let metrics = self.metrics.clone();

        self.pool
            .with_immediate_tx(move |tx| {
                let Some(row) = fetch_task_by_id(tx, &task_id)? else {
                    return Err(DomainError::TaskNotFound(task_id));
                };
                let now = clock.now();
                let now_sql = format_sqlite_utc(now);
                let micros = (backoff_seconds * 1_000_000.0).round() as i64;
                let next_available = now + Duration::microseconds(micros);
                let next_avail_sql = format_sqlite_utc(next_available);
                let new_attempts = row.summary.attempt_count + 1;
                let pending_str = TaskStatus::Pending.as_str().to_string();
                let clean_err = redact_text(&error_message);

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
                        "available_at = ?",
                        "lease_owner = NULL",
                        "lease_expires_at = NULL",
                        "attempt_count = ?",
                        "last_error_code = ?",
                        "last_error_message = ?",
                    ],
                    &[
                        &pending_str,
                        &next_avail_sql,
                        &new_attempts,
                        &error_code,
                        &clean_err,
                    ],
                    &metrics,
                )?;
                insert_audit_event(
                    tx,
                    &task_id,
                    expected_epoch,
                    AuditEventType::RetryScheduled,
                    &worker_id,
                    &json!({
                        "attempt_count": new_attempts,
                        "available_at": next_available.to_rfc3339(),
                        "error_code": error_code,
                    }),
                    now,
                )?;
                let snippet: String = error_message.chars().take(200).collect();
                insert_decision_entry(
                    tx,
                    &task_id,
                    0,
                    expected_epoch,
                    "retry",
                    &format!("Scheduled exponential-backoff retry #{new_attempts}"),
                    &format!("Transient error [{error_code}]: {snippet}"),
                    &format!("backoff={backoff_seconds:.1}s"),
                    "PENDING",
                    now,
                )?;

                let updated =
                    fetch_task_by_id(tx, &task_id)?.ok_or(DomainError::TaskNotFound(task_id))?;
                Ok(updated.summary)
            })
            .await
    }
}
