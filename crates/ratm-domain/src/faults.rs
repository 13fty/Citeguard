//! Named crash-window fault injection hooks matching the W1-W7 recovery matrix.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::errors::DomainError;

/// Named engine instrumentation points corresponding to W1-W7 in ARCHITECTURE.md.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CrashPoint {
    #[serde(rename = "before_llm_mark")]
    W1BeforeLlmMark,
    #[serde(rename = "in_flight_llm_before_cp1")]
    W2InFlightLlmBeforeCp1,
    #[serde(rename = "after_cp1_before_tool_start")]
    W3AfterCp1BeforeToolStart,
    #[serde(rename = "during_tool_1_before_cp2")]
    W4DuringTool1BeforeCp2,
    #[serde(rename = "after_tool_1_cp2_before_tool_2")]
    W5AfterTool1Cp2BeforeTool2,
    #[serde(rename = "during_submit_verify_before_commit")]
    W6DuringSubmitVerifyBeforeCommit,
    #[serde(rename = "zombie_pause_sigstop_before_write")]
    W7ZombiePauseBeforeWrite,
}

impl CrashPoint {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::W1BeforeLlmMark => "before_llm_mark",
            Self::W2InFlightLlmBeforeCp1 => "in_flight_llm_before_cp1",
            Self::W3AfterCp1BeforeToolStart => "after_cp1_before_tool_start",
            Self::W4DuringTool1BeforeCp2 => "during_tool_1_before_cp2",
            Self::W5AfterTool1Cp2BeforeTool2 => "after_tool_1_cp2_before_tool_2",
            Self::W6DuringSubmitVerifyBeforeCommit => "during_submit_verify_before_commit",
            Self::W7ZombiePauseBeforeWrite => "zombie_pause_sigstop_before_write",
        }
    }
}

impl fmt::Display for CrashPoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

pub type BoxFaultFuture = Pin<Box<dyn Future<Output = ()> + Send>>;
pub type FaultCallback = Arc<dyn Fn(CrashPoint) -> BoxFaultFuture + Send + Sync>;

#[derive(Default)]
struct FaultState {
    one_shot_crashes: HashSet<CrashPoint>,
    hard_process_exit: bool,
    callbacks: HashMap<CrashPoint, FaultCallback>,
}

/// Deterministic hook controller for Track A chaos tests.
#[derive(Default, Clone)]
pub struct FaultInjector {
    state: Arc<Mutex<FaultState>>,
}

impl fmt::Debug for FaultInjector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FaultInjector").finish_non_exhaustive()
    }
}

impl FaultInjector {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Arm a single crash at `point` (triggers `DomainError::SimulatedCrash` or `process::exit(99)`).
    pub fn arm_crash_once(&self, point: CrashPoint, hard_process_exit: bool) {
        let mut guard = self.state.lock().expect("FaultInjector mutex poisoned");
        guard.one_shot_crashes.insert(point);
        guard.hard_process_exit = hard_process_exit;
    }

    /// Attach an async callback (e.g., `FakeClock` lease-expiry + Worker-2 takeover for W7).
    pub fn register_hook(&self, point: CrashPoint, callback: FaultCallback) {
        let mut guard = self.state.lock().expect("FaultInjector mutex poisoned");
        guard.callbacks.insert(point, callback);
    }

    /// Invoked by `AgentExecutionEngine` at each named crash boundary.
    pub async fn hit(&self, point: CrashPoint) -> Result<(), DomainError> {
        let callback = {
            let guard = self.state.lock().expect("FaultInjector mutex poisoned");
            guard.callbacks.get(&point).cloned()
        };
        if let Some(cb) = callback {
            cb(point).await;
        }

        let (should_crash, hard_exit) = {
            let mut guard = self.state.lock().expect("FaultInjector mutex poisoned");
            let removed = guard.one_shot_crashes.remove(&point);
            (removed, guard.hard_process_exit)
        };
        if should_crash {
            if hard_exit {
                std::process::exit(99);
            }
            return Err(DomainError::SimulatedCrash(point));
        }
        Ok(())
    }
}
