//! Sole authorized boundary for all `UPDATE tasks` statements.
//!
//! Hard Invariant #2 (enforced by architecture guardrails):
//! - Every worker-originated write to `tasks` MUST flow through `fenced_task_update`,
//!   which enforces `WHERE id = ? AND status = 'RUNNING' AND lease_owner = ? AND lease_epoch = ?`
//!   inside a `BEGIN IMMEDIATE` transaction and returns `StaleLeaseFencing` on `rowcount != 1`.

use ratm_domain::enums::TaskStatus;
use ratm_domain::errors::DomainError;
use ratm_domain::metrics::MetricsRegistry;
use ratm_domain::state_machine::assert_transition;
use rusqlite::{ToSql, Transaction};

/// Explicit worker lease credential required by `fenced_task_update`.
#[derive(Debug, Clone, Copy)]
pub struct LeaseFence<'a> {
    pub task_id: &'a str,
    pub worker_id: &'a str,
    pub expected_epoch: i64,
}

/// Single fenced worker mutation primitive over `tasks`.
///
/// `extra_set_clauses` are column assignments such as `&["lease_expires_at = ?"]` and
/// `extra_params` supply the corresponding bound values in identical order.
pub(crate) fn fenced_task_update(
    tx: &Transaction<'_>,
    fence: LeaseFence<'_>,
    now_sql: &str,
    extra_set_clauses: &[&str],
    extra_params: &[&dyn ToSql],
    metrics: &MetricsRegistry,
) -> Result<(), DomainError> {
    let mut set_parts: Vec<&str> = Vec::with_capacity(1 + extra_set_clauses.len());
    set_parts.push("updated_at = ?");
    set_parts.extend_from_slice(extra_set_clauses);

    let sql = format!(
        "UPDATE tasks SET {} WHERE id = ? AND status = ? AND lease_owner = ? AND lease_epoch = ?",
        set_parts.join(", ")
    );

    let now_owned = now_sql.to_string();
    let running_str = TaskStatus::Running.as_str().to_string();
    let task_id_owned = fence.task_id.to_string();
    let worker_id_owned = fence.worker_id.to_string();
    let expected_epoch = fence.expected_epoch;

    let mut params_vec: Vec<&dyn ToSql> = Vec::with_capacity(5 + extra_params.len());
    params_vec.push(&now_owned);
    params_vec.extend_from_slice(extra_params);
    params_vec.push(&task_id_owned);
    params_vec.push(&running_str);
    params_vec.push(&worker_id_owned);
    params_vec.push(&expected_epoch);

    let affected = tx
        .execute(&sql, rusqlite::params_from_iter(params_vec))
        .map_err(|e| DomainError::Storage(e.to_string()))?;

    if affected != 1 {
        metrics.inc("stale_lease_fenced_total", 1);
        return Err(DomainError::StaleLeaseFencing(format!(
            "Fencing rejected write for task={} (worker={}, expected_epoch={})",
            fence.task_id, fence.worker_id, fence.expected_epoch
        )));
    }
    Ok(())
}

/// Authorized transition `PENDING -> RUNNING` when claiming a lease.
pub(crate) fn claim_pending_task_row(
    tx: &Transaction<'_>,
    task_id: &str,
    worker_id: &str,
    new_epoch: i64,
    now_sql: &str,
    expires_sql: &str,
) -> Result<(), DomainError> {
    assert_transition(TaskStatus::Pending, TaskStatus::Running)?;
    let affected = tx
        .execute(
            "UPDATE tasks
             SET status = ?1,
                 lease_owner = ?2,
                 lease_epoch = ?3,
                 lease_expires_at = ?4,
                 updated_at = ?5,
                 started_at = COALESCE(started_at, ?5)
             WHERE id = ?6 AND status = ?7",
            rusqlite::params![
                TaskStatus::Running.as_str(),
                worker_id,
                new_epoch,
                expires_sql,
                now_sql,
                task_id,
                TaskStatus::Pending.as_str(),
            ],
        )
        .map_err(|e| DomainError::Storage(e.to_string()))?;
    if affected != 1 {
        return Err(DomainError::Storage(format!(
            "Failed to claim PENDING task '{task_id}' (rowcount={affected})"
        )));
    }
    Ok(())
}

/// Authorized reaper transition for an expired `RUNNING` lease.
pub(crate) fn reap_expired_task_row(
    tx: &Transaction<'_>,
    task_id: &str,
    cancel_requested: bool,
    new_resume_count: i64,
    now_sql: &str,
) -> Result<(), DomainError> {
    if cancel_requested {
        assert_transition(TaskStatus::Running, TaskStatus::Cancelled)?;
        tx.execute(
            "UPDATE tasks
             SET status = ?1,
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 finished_at = ?2,
                 updated_at = ?2
             WHERE id = ?3 AND status = ?4",
            rusqlite::params![
                TaskStatus::Cancelled.as_str(),
                now_sql,
                task_id,
                TaskStatus::Running.as_str(),
            ],
        )
        .map_err(|e| DomainError::Storage(e.to_string()))?;
    } else {
        assert_transition(TaskStatus::Running, TaskStatus::Pending)?;
        tx.execute(
            "UPDATE tasks
             SET status = ?1,
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 resume_count = ?2,
                 available_at = ?3,
                 updated_at = ?3
             WHERE id = ?4 AND status = ?5",
            rusqlite::params![
                TaskStatus::Pending.as_str(),
                new_resume_count,
                now_sql,
                task_id,
                TaskStatus::Running.as_str(),
            ],
        )
        .map_err(|e| DomainError::Storage(e.to_string()))?;
    }
    Ok(())
}

/// Authorized client cancellation request (`PENDING -> CANCELLED` or `RUNNING` cooperative flag).
pub(crate) fn apply_client_cancel_row(
    tx: &Transaction<'_>,
    task_id: &str,
    current_status: TaskStatus,
    now_sql: &str,
) -> Result<(), DomainError> {
    if current_status == TaskStatus::Pending {
        assert_transition(TaskStatus::Pending, TaskStatus::Cancelled)?;
        tx.execute(
            "UPDATE tasks
             SET status = ?1,
                 cancel_requested = 1,
                 finished_at = ?2,
                 updated_at = ?2
             WHERE id = ?3",
            rusqlite::params![TaskStatus::Cancelled.as_str(), now_sql, task_id],
        )
        .map_err(|e| DomainError::Storage(e.to_string()))?;
    } else {
        tx.execute(
            "UPDATE tasks
             SET cancel_requested = 1,
                 updated_at = ?1
             WHERE id = ?2",
            rusqlite::params![now_sql, task_id],
        )
        .map_err(|e| DomainError::Storage(e.to_string()))?;
    }
    Ok(())
}

/// Authorized post-hoc adversarial critic verdict persistence (`ratm audit` / `POST /audit`).
pub(crate) fn save_post_hoc_critic_row(
    tx: &Transaction<'_>,
    task_id: &str,
    critic_model: &str,
    critic_verdict_json: &str,
    now_sql: &str,
) -> Result<(), DomainError> {
    tx.execute(
        "UPDATE tasks
         SET critic_verdict_json = ?1,
             critic_model_name = ?2,
             updated_at = ?3
         WHERE id = ?4",
        rusqlite::params![critic_verdict_json, critic_model, now_sql, task_id],
    )
    .map_err(|e| DomainError::Storage(e.to_string()))?;
    Ok(())
}

/// TEST-ONLY unfenced helper strictly for mutation falsification tests proving that
/// bypassing `lease_epoch` checking immediately fails the formal stateful lease suite.
#[cfg(test)]
pub(crate) fn unfenced_task_update_for_falsification(
    tx: &Transaction<'_>,
    task_id: &str,
    now_sql: &str,
    extra_set_clauses: &[&str],
    extra_params: &[&dyn ToSql],
) -> Result<(), DomainError> {
    let mut set_parts: Vec<&str> = Vec::with_capacity(1 + extra_set_clauses.len());
    set_parts.push("updated_at = ?");
    set_parts.extend_from_slice(extra_set_clauses);
    let sql = format!("UPDATE tasks SET {} WHERE id = ?", set_parts.join(", "));
    let now_owned = now_sql.to_string();
    let task_id_owned = task_id.to_string();
    let mut params_vec: Vec<&dyn ToSql> = Vec::with_capacity(2 + extra_params.len());
    params_vec.push(&now_owned);
    params_vec.extend_from_slice(extra_params);
    params_vec.push(&task_id_owned);
    tx.execute(&sql, rusqlite::params_from_iter(params_vec))
        .map_err(|e| DomainError::Storage(e.to_string()))?;
    Ok(())
}
