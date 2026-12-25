//! Lightweight thread-safe in-process metrics registry.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, Mutex};

const DEFAULT_COUNTERS: &[&str] = &[
    "tasks_submitted_total",
    "tasks_completed_total",
    "tasks_failed_total",
    "tasks_cancelled_total",
    "lease_recoveries_total",
    "stale_lease_fenced_total",
    "citation_violations_total",
    "uncertain_llm_calls_total",
    "llm_prompt_tokens_total",
    "llm_completion_tokens_total",
];

/// Counter registry exposed via `GET /metrics` and CLI diagnostics.
#[derive(Debug, Clone)]
pub struct MetricsRegistry {
    counters: Arc<Mutex<BTreeMap<String, u64>>>,
}

impl Default for MetricsRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl MetricsRegistry {
    #[must_use]
    pub fn new() -> Self {
        let mut map = BTreeMap::new();
        for &key in DEFAULT_COUNTERS {
            map.insert(key.to_string(), 0);
        }
        Self {
            counters: Arc::new(Mutex::new(map)),
        }
    }

    pub fn inc(&self, name: &str, amount: u64) {
        let mut guard = self
            .counters
            .lock()
            .expect("MetricsRegistry mutex poisoned");
        *guard.entry(name.to_string()).or_insert(0) += amount;
    }

    #[must_use]
    pub fn get(&self, name: &str) -> u64 {
        let guard = self
            .counters
            .lock()
            .expect("MetricsRegistry mutex poisoned");
        *guard.get(name).unwrap_or(&0)
    }

    #[must_use]
    pub fn snapshot(&self) -> BTreeMap<String, u64> {
        let guard = self
            .counters
            .lock()
            .expect("MetricsRegistry mutex poisoned");
        guard.clone()
    }
}

static DEFAULT_METRICS: LazyLock<MetricsRegistry> = LazyLock::new(MetricsRegistry::new);

/// Global process-wide default metrics registry.
#[must_use]
pub fn default_metrics() -> MetricsRegistry {
    DEFAULT_METRICS.clone()
}
