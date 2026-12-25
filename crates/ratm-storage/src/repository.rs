//! Public `TaskRepository` facade bundling SQLite WAL pool, clock, and metrics.

use std::sync::Arc;

use ratm_domain::clock::{Clock, SystemClock};
use ratm_domain::metrics::{MetricsRegistry, default_metrics};

use crate::connection::SqlitePool;

/// Fenced durable SQLite task queue, checkpoint ledger, and audit store.
#[derive(Clone)]
pub struct TaskRepository {
    pub(crate) pool: SqlitePool,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) metrics: MetricsRegistry,
}

impl std::fmt::Debug for TaskRepository {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskRepository")
            .field("pool", &self.pool)
            .finish_non_exhaustive()
    }
}

impl TaskRepository {
    #[must_use]
    pub fn new(
        pool: SqlitePool,
        clock: Option<Arc<dyn Clock>>,
        metrics: Option<MetricsRegistry>,
    ) -> Self {
        Self {
            pool,
            clock: clock.unwrap_or_else(|| Arc::new(SystemClock)),
            metrics: metrics.unwrap_or_else(default_metrics),
        }
    }

    #[must_use]
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    #[must_use]
    pub fn metrics(&self) -> &MetricsRegistry {
        &self.metrics
    }
}
