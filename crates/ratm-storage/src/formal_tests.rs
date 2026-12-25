//! Formal `proptest` stateful lease verification, mutation falsification, query-plan & migration checks.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use proptest::prelude::*;
use ratm_domain::clock::{Clock, FakeClock};
use ratm_domain::enums::TaskStatus;
use ratm_domain::errors::DomainError;
use ratm_domain::models::{
    CitationAnchor, FindingItem, FindingSeverity, ResearchReport, TaskCreate,
};
use ratm_domain::state_machine::can_transition;

use crate::connection::{SqlitePool, format_sqlite_utc};
use crate::migrations;
use crate::records::CANONICAL_POLL_SQL;
use crate::repository::TaskRepository;

const LEASE_SECONDS: i64 = 30;
const WORKERS: [&str; 3] = ["worker-a", "worker-b", "worker-c"];

#[derive(Debug, Clone)]
enum ProtocolOp {
    CreateTask { idx: u8 },
    AcquireNext { worker: u8 },
    RenewActive { task_pick: u8 },
    RenewStale { task_pick: u8 },
    AdvanceClock { secs: u8 },
    ReapExpired,
    RequestCancel { task_pick: u8 },
    ConfirmCancel { task_pick: u8 },
    ScheduleRetry { task_pick: u8, backoff: u8 },
    CompleteTask { task_pick: u8 },
    FailTask { task_pick: u8 },
    ZombieCompleteStale { task_pick: u8 },
}

fn arb_op() -> impl Strategy<Value = ProtocolOp> {
    prop_oneof![
        (0u8..8).prop_map(|idx| ProtocolOp::CreateTask { idx }),
        (0u8..3).prop_map(|worker| ProtocolOp::AcquireNext { worker }),
        (0u8..8).prop_map(|task_pick| ProtocolOp::RenewActive { task_pick }),
        (0u8..8).prop_map(|task_pick| ProtocolOp::RenewStale { task_pick }),
        (1u8..45).prop_map(|secs| ProtocolOp::AdvanceClock { secs }),
        Just(ProtocolOp::ReapExpired),
        (0u8..8).prop_map(|task_pick| ProtocolOp::RequestCancel { task_pick }),
        (0u8..8).prop_map(|task_pick| ProtocolOp::ConfirmCancel { task_pick }),
        (0u8..8, 1u8..20)
            .prop_map(|(task_pick, backoff)| ProtocolOp::ScheduleRetry { task_pick, backoff }),
        (0u8..8).prop_map(|task_pick| ProtocolOp::CompleteTask { task_pick }),
        (0u8..8).prop_map(|task_pick| ProtocolOp::FailTask { task_pick }),
        (0u8..8).prop_map(|task_pick| ProtocolOp::ZombieCompleteStale { task_pick }),
    ]
}

#[derive(Debug, Clone)]
struct ShadowTask {
    status: TaskStatus,
    cancel_requested: bool,
    lease_owner: Option<String>,
    lease_epoch: i64,
    available_at: DateTime<Utc>,
    lease_expires_at: Option<DateTime<Utc>>,
    max_seen_audit_id: i64,
    stale_handles: Vec<(String, i64)>,
}

fn dummy_report() -> ResearchReport {
    ResearchReport {
        summary: "Deterministic shadow-verified report payload for formal lease test.".to_string(),
        detailed_analysis: String::new(),
        findings: vec![FindingItem {
            title: "Verified invariant".to_string(),
            claim: "Task completed under active lease fencing.".to_string(),
            severity: FindingSeverity::Medium,
            citations: vec![CitationAnchor {
                source_path: "spec.py".to_string(),
                page: None,
                start_line: 1,
                end_line: 1,
                quote_excerpt: "lease_epoch fencing invariant holds".to_string(),
            }],
        }],
        limitations: vec![],
    }
}

async fn assert_all_7_invariants(
    repo: &TaskRepository,
    shadows: &mut BTreeMap<String, ShadowTask>,
) {
    for (task_id, shadow) in shadows.iter_mut() {
        let actual = repo
            .get_task(task_id)
            .await
            .expect("get_task")
            .expect("shadow task exists in SQLite");

        // Invariant 1: Exact status parity with canonical state machine shadow
        assert_eq!(actual.status, shadow.status, "status drift on {task_id}");

        // Invariant 2: Monotonic non-decreasing lease_epoch
        assert_eq!(
            actual.lease_epoch, shadow.lease_epoch,
            "lease_epoch drift on {task_id}"
        );

        // Invariant 3: Exclusive owner invariant (RUNNING iff lease_owner is Some)
        if actual.status == TaskStatus::Running {
            assert_eq!(actual.lease_owner, shadow.lease_owner);
            assert!(actual.lease_owner.is_some());
            assert!(actual.lease_epoch >= 1);
        } else {
            assert!(
                actual.lease_owner.is_none(),
                "non-RUNNING task {task_id} must have lease_owner=None"
            );
        }

        // Invariant 4: Terminal immutability + finished_at set iff terminal
        assert_eq!(actual.status.is_terminal(), actual.finished_at.is_some());

        // Invariant 5: cancel_requested monotonicity (never clears once true)
        assert_eq!(actual.cancel_requested, shadow.cancel_requested);

        // Invariant 6: Audit event IDs strictly monotonic
        let events = repo
            .list_audit_events(task_id, shadow.max_seen_audit_id, 500)
            .await
            .expect("list_audit_events");
        for ev in events {
            assert!(ev.id > shadow.max_seen_audit_id);
            shadow.max_seen_audit_id = ev.id;
        }
    }
}

async fn execute_protocol_trace(ops: Vec<ProtocolOp>, broken_zombie_fence: bool) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("formal.db");
    let pool = SqlitePool::from_database_url(&format!("sqlite:///{}", db_path.display()))
        .expect("sqlite pool");
    pool.ensure_ready().expect("migrations");

    let clock = Arc::new(FakeClock::new(None));
    let repo = TaskRepository::new(pool, Some(clock.clone()), None);
    let mut shadows: BTreeMap<String, ShadowTask> = BTreeMap::new();
    let mut task_ids: Vec<String> = Vec::new();
    let report = dummy_report();

    for op in ops {
        match op {
            ProtocolOp::CreateTask { idx } => {
                let mut payload = TaskCreate::new(
                    format!("Formal lease protocol verification task #{idx}"),
                    tmp.path().to_string_lossy().to_string(),
                );
                payload.client_idempotency_key = Some(format!("idem-{idx}"));
                let created = repo.create_task(payload, "formal").await.expect("create");
                if !shadows.contains_key(&created.id) {
                    shadows.insert(
                        created.id.clone(),
                        ShadowTask {
                            status: TaskStatus::Pending,
                            cancel_requested: false,
                            lease_owner: None,
                            lease_epoch: 0,
                            available_at: created.created_at,
                            lease_expires_at: None,
                            max_seen_audit_id: 0,
                            stale_handles: Vec::new(),
                        },
                    );
                    task_ids.push(created.id);
                }
            }
            ProtocolOp::AcquireNext { worker } => {
                let worker_id = WORKERS[(worker as usize) % WORKERS.len()];
                let now = clock.now();
                let expected_id = shadows
                    .iter()
                    .filter(|(_, s)| s.status == TaskStatus::Pending && s.available_at <= now)
                    .min_by(|(id_a, a), (id_b, b)| {
                        (a.available_at, id_a).cmp(&(b.available_at, id_b))
                    })
                    .map(|(id, _)| id.clone());

                let claimed = repo
                    .acquire_next_lease(worker_id, LEASE_SECONDS)
                    .await
                    .expect("acquire_next_lease");

                match (expected_id, claimed) {
                    (None, None) => {}
                    (Some(exp_id), Some(lease)) => {
                        assert_eq!(lease.task.id, exp_id, "FIFO poll order violated");
                        let st = shadows.get_mut(&exp_id).expect("shadow");
                        assert!(can_transition(st.status, TaskStatus::Running));
                        st.status = TaskStatus::Running;
                        st.lease_owner = Some(worker_id.to_string());
                        st.lease_epoch += 1;
                        st.lease_expires_at = Some(now + Duration::seconds(LEASE_SECONDS));
                        st.stale_handles
                            .push((worker_id.to_string(), st.lease_epoch));
                        assert_eq!(lease.lease_epoch, st.lease_epoch);
                    }
                    (exp, got) => {
                        panic!("acquire_next_lease mismatch: expected={exp:?}, got={got:?}")
                    }
                }
            }
            ProtocolOp::RenewActive { task_pick } => {
                if task_ids.is_empty() {
                    continue;
                }
                let tid = &task_ids[(task_pick as usize) % task_ids.len()];
                let st = shadows.get_mut(tid).expect("shadow");
                if st.status == TaskStatus::Running
                    && let Some(owner) = st.lease_owner.clone()
                {
                    let now = clock.now();
                    let cancelled = repo
                        .renew_lease(tid, &owner, st.lease_epoch, LEASE_SECONDS)
                        .await
                        .expect("active renew must succeed");
                    assert_eq!(cancelled, st.cancel_requested);
                    st.lease_expires_at = Some(now + Duration::seconds(LEASE_SECONDS));
                }
            }
            ProtocolOp::RenewStale { task_pick } => {
                if task_ids.is_empty() {
                    continue;
                }
                let tid = &task_ids[(task_pick as usize) % task_ids.len()];
                let st = shadows.get(tid).expect("shadow");
                for (old_owner, old_epoch) in &st.stale_handles {
                    let is_current = st.status == TaskStatus::Running
                        && st.lease_owner.as_deref() == Some(old_owner.as_str())
                        && st.lease_epoch == *old_epoch;
                    if !is_current {
                        // Invariant 7: Stale worker renewal MUST be fenced
                        let res = repo
                            .renew_lease(tid, old_owner, *old_epoch, LEASE_SECONDS)
                            .await;
                        assert!(
                            matches!(res, Err(DomainError::StaleLeaseFencing(_))),
                            "stale renew must be fenced, got {res:?}"
                        );
                    }
                }
            }
            ProtocolOp::AdvanceClock { secs } => {
                clock.advance_secs(f64::from(secs));
            }
            ProtocolOp::ReapExpired => {
                let now = clock.now();
                let mut expected_reaped = 0usize;
                for st in shadows.values_mut() {
                    if st.status == TaskStatus::Running
                        && st.lease_expires_at.is_some_and(|exp| exp < now)
                    {
                        expected_reaped += 1;
                        if st.cancel_requested {
                            // Expired cancelled task MUST go straight to CANCELLED, never PENDING
                            assert!(can_transition(st.status, TaskStatus::Cancelled));
                            st.status = TaskStatus::Cancelled;
                        } else {
                            assert!(can_transition(st.status, TaskStatus::Pending));
                            st.status = TaskStatus::Pending;
                            st.available_at = now;
                        }
                        st.lease_owner = None;
                        st.lease_expires_at = None;
                    }
                }
                let reaped = repo
                    .reap_expired_leases("formal-reaper")
                    .await
                    .expect("reap");
                assert_eq!(reaped, expected_reaped);
            }
            ProtocolOp::RequestCancel { task_pick } => {
                if task_ids.is_empty() {
                    continue;
                }
                let tid = &task_ids[(task_pick as usize) % task_ids.len()];
                let st = shadows.get_mut(tid).expect("shadow");
                repo.request_cancel(tid, "formal", "cancel test")
                    .await
                    .expect("request_cancel");
                if !st.status.is_terminal() {
                    st.cancel_requested = true;
                    if st.status == TaskStatus::Pending {
                        st.status = TaskStatus::Cancelled;
                    }
                }
            }
            ProtocolOp::ConfirmCancel { task_pick } => {
                if task_ids.is_empty() {
                    continue;
                }
                let tid = &task_ids[(task_pick as usize) % task_ids.len()];
                let st = shadows.get_mut(tid).expect("shadow");
                if st.status == TaskStatus::Running
                    && st.cancel_requested
                    && let Some(owner) = st.lease_owner.clone()
                {
                    repo.confirm_cancelled(tid, &owner, st.lease_epoch)
                        .await
                        .expect("confirm_cancelled");
                    st.status = TaskStatus::Cancelled;
                    st.lease_owner = None;
                    st.lease_expires_at = None;
                }
            }
            ProtocolOp::ScheduleRetry { task_pick, backoff } => {
                if task_ids.is_empty() {
                    continue;
                }
                let tid = &task_ids[(task_pick as usize) % task_ids.len()];
                let st = shadows.get_mut(tid).expect("shadow");
                if st.status == TaskStatus::Running
                    && let Some(owner) = st.lease_owner.clone()
                {
                    let now = clock.now();
                    repo.schedule_retry(
                        tid,
                        &owner,
                        st.lease_epoch,
                        f64::from(backoff),
                        "TRANSIENT_ERROR",
                        "transient upstream hiccup",
                    )
                    .await
                    .expect("schedule_retry");
                    st.status = TaskStatus::Pending;
                    st.lease_owner = None;
                    st.lease_expires_at = None;
                    st.available_at = now + Duration::seconds(i64::from(backoff));
                }
            }
            ProtocolOp::CompleteTask { task_pick } => {
                if task_ids.is_empty() {
                    continue;
                }
                let tid = &task_ids[(task_pick as usize) % task_ids.len()];
                let st = shadows.get_mut(tid).expect("shadow");
                if st.status == TaskStatus::Running
                    && let Some(owner) = st.lease_owner.clone()
                {
                    repo.complete_task(tid, &owner, st.lease_epoch, &report)
                        .await
                        .expect("complete_task");
                    st.status = TaskStatus::Completed;
                    st.lease_owner = None;
                    st.lease_expires_at = None;
                }
            }
            ProtocolOp::FailTask { task_pick } => {
                if task_ids.is_empty() {
                    continue;
                }
                let tid = &task_ids[(task_pick as usize) % task_ids.len()];
                let st = shadows.get_mut(tid).expect("shadow");
                if st.status == TaskStatus::Running
                    && let Some(owner) = st.lease_owner.clone()
                {
                    repo.fail_task(tid, &owner, st.lease_epoch, "FATAL", "boom")
                        .await
                        .expect("fail_task");
                    st.status = TaskStatus::Failed;
                    st.lease_owner = None;
                    st.lease_expires_at = None;
                }
            }
            ProtocolOp::ZombieCompleteStale { task_pick } => {
                if task_ids.is_empty() {
                    continue;
                }
                let tid = &task_ids[(task_pick as usize) % task_ids.len()];
                let st = shadows.get(tid).expect("shadow");
                if let Some((old_owner, old_epoch)) = st
                    .stale_handles
                    .iter()
                    .find(|(o, e)| {
                        !(st.status == TaskStatus::Running
                            && st.lease_owner.as_deref() == Some(o.as_str())
                            && st.lease_epoch == *e)
                    })
                    .cloned()
                {
                    let res = if broken_zombie_fence {
                        repo.complete_task_unfenced_for_falsification(tid, &report)
                            .await
                    } else {
                        repo.complete_task(tid, &old_owner, old_epoch, &report)
                            .await
                    };
                    assert!(
                        matches!(res, Err(DomainError::StaleLeaseFencing(_))),
                        "zombie completion MUST be rejected by lease_epoch fence, got {res:?}"
                    );
                }
            }
        }

        assert_all_7_invariants(&repo, &mut shadows).await;
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn stateful_lease_protocol_holds_across_arbitrary_interleavings(
        ops in prop::collection::vec(arb_op(), 5..35)
    ) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(execute_protocol_trace(ops, false));
    }
}

#[test]
fn mutation_falsification_catches_unfenced_zombie_write() {
    let ops = vec![
        ProtocolOp::CreateTask { idx: 0 },
        ProtocolOp::AcquireNext { worker: 0 },
        ProtocolOp::AdvanceClock { secs: 35 },
        ProtocolOp::ReapExpired,
        ProtocolOp::AcquireNext { worker: 1 },
        ProtocolOp::ZombieCompleteStale { task_pick: 0 },
    ];
    let outcome = std::panic::catch_unwind(|| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(execute_protocol_trace(ops, true));
    });
    assert!(
        outcome.is_err(),
        "Mutation falsification MUST catch broken unfenced zombie write"
    );
}

#[test]
fn canonical_poll_query_uses_composite_index_without_temp_btree() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("qplan.db");
    let pool =
        SqlitePool::from_database_url(&format!("sqlite:///{}", db_path.display())).expect("pool");
    pool.ensure_ready().expect("migrate");

    let plan_details = pool
        .with_conn_sync(|conn| {
            let now_sql = format_sqlite_utc(Utc::now());
            let mut stmt = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {CANONICAL_POLL_SQL}"))
                .map_err(|e| DomainError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(rusqlite::params![now_sql], |r| r.get::<_, String>(3))
                .map_err(|e| DomainError::Storage(e.to_string()))?;
            let mut details = Vec::new();
            for row in rows {
                details.push(row.map_err(|e| DomainError::Storage(e.to_string()))?);
            }
            Ok(details)
        })
        .expect("explain query plan");

    let joined = plan_details.join(" | ");
    assert!(
        joined.contains("ix_tasks_queue_poll"),
        "Expected ix_tasks_queue_poll usage, got: {joined}"
    );
    assert!(
        !joined.contains("USE TEMP B-TREE FOR ORDER BY"),
        "Poll query must not sort in temp B-tree, got: {joined}"
    );
}

#[test]
fn reversible_migrations_roundtrip_and_alembic_adoption() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("mig.db");
    let pool =
        SqlitePool::from_database_url(&format!("sqlite:///{}", db_path.display())).expect("pool");

    pool.with_conn_sync(|conn| {
        let applied = migrations::upgrade(conn, None)?;
        assert_eq!(applied.len(), 3);
        let rolled = migrations::downgrade(conn, None)?;
        assert_eq!(rolled.len(), 3);
        let reapplied = migrations::upgrade(conn, None)?;
        assert_eq!(reapplied.len(), 3);
        Ok(())
    })
    .expect("migration roundtrip");

    // Verify Alembic 0003 adoption + SQLAlchemy JSON "null" text compatibility
    let legacy_path = tmp.path().join("legacy_alembic.db");
    let legacy_pool =
        SqlitePool::from_database_url(&format!("sqlite:///{}", legacy_path.display()))
            .expect("legacy pool");
    legacy_pool
        .with_conn_sync(|conn| {
            // Simulate legacy schema created by Alembic 0003 without `_ratm_migrations`
            for m in migrations::MIGRATIONS {
                conn.execute_batch(m.up_sql)
                    .map_err(|e| DomainError::Storage(e.to_string()))?;
            }
            conn.execute_batch(
                "CREATE TABLE alembic_version (version_num VARCHAR(32) NOT NULL PRIMARY KEY);
                 INSERT INTO alembic_version (version_num) VALUES ('0003_critic_and_decisions_ledger');",
            )
            .map_err(|e| DomainError::Storage(e.to_string()))?;
            Ok(())
        })
        .expect("seed legacy alembic");

    legacy_pool.ensure_ready().expect("adopt alembic cleanly");
    let applied = legacy_pool
        .with_conn_sync(migrations::applied_versions)
        .expect("applied_versions");
    assert_eq!(applied.len(), 3);
}
