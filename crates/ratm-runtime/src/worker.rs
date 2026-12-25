//! Background `WorkerRunner` polling SQLite leases and maintaining concurrent heartbeats.

use std::sync::Arc;
use std::time::Duration;

use ratm_domain::config::Settings;
use ratm_domain::errors::DomainError;
use ratm_storage::{ClaimedLease, TaskRepository};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::engine::AgentExecutionEngine;

/// Polls `acquire_next_lease`, maintains `renew_lease` heartbeats, and reaps stale leases.
pub struct WorkerRunner {
    worker_id: String,
    settings: Settings,
    repository: TaskRepository,
    engine: Arc<AgentExecutionEngine>,
}

impl WorkerRunner {
    #[must_use]
    pub fn new(
        worker_id: impl Into<String>,
        settings: Settings,
        repository: TaskRepository,
        engine: Arc<AgentExecutionEngine>,
    ) -> Self {
        Self {
            worker_id: worker_id.into(),
            settings,
            repository,
            engine,
        }
    }

    #[must_use]
    pub fn worker_id(&self) -> &str {
        &self.worker_id
    }

    async fn run_claimed_lease(&self, lease: ClaimedLease) -> Result<(), DomainError> {
        let cancel_observed = CancellationToken::new();
        let fence_lost = CancellationToken::new();
        let hb_stop = CancellationToken::new();

        let repo_hb = self.repository.clone();
        let worker_id = self.worker_id.clone();
        let task_id = lease.task.id.clone();
        let epoch = lease.lease_epoch;
        let lease_seconds = self.settings.lease_seconds;
        let hb_interval = Duration::from_secs(self.settings.heartbeat_interval_seconds.max(1));
        let cancel_hb = cancel_observed.clone();
        let fence_hb = fence_lost.clone();
        let stop_hb = hb_stop.clone();

        let hb_handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = stop_hb.cancelled() => break,
                    () = tokio::time::sleep(hb_interval) => {
                        match repo_hb.renew_lease(&task_id, &worker_id, epoch, lease_seconds).await {
                            Ok(true) => {
                                info!("Worker heartbeat observed cancel_requested; cancelling in-flight execution");
                                cancel_hb.cancel();
                                break;
                            }
                            Ok(false) => {}
                            Err(DomainError::StaleLeaseFencing(_)) => {
                                warn!("Worker heartbeat lost lease fencing; aborting local execution");
                                fence_hb.cancel();
                                break;
                            }
                            Err(err) => {
                                warn!("Worker heartbeat renewal error: {err}");
                            }
                        }
                    }
                }
            }
        });

        let exec_res = tokio::select! {
            res = self.engine.execute_claimed_lease(&lease) => Some(res),
            () = cancel_observed.cancelled() => None,
            () = fence_lost.cancelled() => None,
        };

        hb_stop.cancel();
        let _ = hb_handle.await;

        if cancel_observed.is_cancelled() {
            let _ = self
                .repository
                .confirm_cancelled(&lease.task.id, &self.worker_id, lease.lease_epoch)
                .await;
            return Ok(());
        }

        if let Some(Err(DomainError::StaleLeaseFencing(_))) = exec_res {
            warn!("Fenced stale worker execution exited without corrupting task state");
            return Ok(());
        }
        if let Some(Err(err)) = exec_res {
            return Err(err);
        }
        Ok(())
    }

    /// Reap expired leases, then claim and execute at most one task. Return `true` if work ran.
    pub async fn run_once(&self) -> Result<bool, DomainError> {
        self.repository
            .reap_expired_leases(&format!("reaper:{}", self.worker_id))
            .await?;
        let Some(lease) = self
            .repository
            .acquire_next_lease(&self.worker_id, self.settings.lease_seconds)
            .await?
        else {
            return Ok(false);
        };
        self.run_claimed_lease(lease).await?;
        Ok(true)
    }

    /// Reap expired leases, then claim and execute specifically `task_id` iff schedulable.
    pub async fn run_task(&self, task_id: &str) -> Result<bool, DomainError> {
        self.repository
            .reap_expired_leases(&format!("reaper:{}", self.worker_id))
            .await?;
        let Some(lease) = self
            .repository
            .acquire_lease_for_task(task_id, &self.worker_id, self.settings.lease_seconds)
            .await?
        else {
            return Ok(false);
        };
        self.run_claimed_lease(lease).await?;
        Ok(true)
    }

    /// Continuously poll and execute tasks until `shutdown` is cancelled.
    pub async fn run_forever(&self, poll_interval_seconds: f64, shutdown: CancellationToken) {
        let sleep_dur = Duration::from_secs_f64(poll_interval_seconds.max(0.05));
        loop {
            if shutdown.is_cancelled() {
                break;
            }
            let did_work = match self.run_once().await {
                Ok(worked) => worked,
                Err(err) => {
                    warn!("Worker poll loop error: {err}");
                    false
                }
            };
            if !did_work {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    () = tokio::time::sleep(sleep_dur) => {}
                }
            }
        }
    }
}
