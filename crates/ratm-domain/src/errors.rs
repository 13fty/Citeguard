//! Three-tier runtime error hierarchy, fencing errors, and chaos crash signals.

use thiserror::Error;

use crate::enums::{ErrorCategory, TaskStatus};
use crate::faults::CrashPoint;

/// Canonical domain error carrying machine-readable code and category.
#[derive(Debug, Error)]
pub enum DomainError {
    #[error("Illegal task state transition: {current} -> {target}")]
    InvalidStateTransition {
        current: TaskStatus,
        target: TaskStatus,
    },

    #[error("{0}")]
    IdempotencyConflict(String),

    #[error("{0}")]
    StaleLeaseFencing(String),

    #[error("Task not found: {0}")]
    TaskNotFound(String),

    #[error("{message}")]
    TransientRetryable { code: String, message: String },

    #[error("{0}")]
    ToolValidation(String),

    #[error("{0}")]
    CitationIntegrity(String),

    #[error("{0}")]
    ContextLengthExceeded(String),

    #[error("{0}")]
    SandboxViolation(String),

    #[error("{0}")]
    BudgetExceeded(String),

    #[error("{message}")]
    FatalTask { code: String, message: String },

    #[error("{0}")]
    TaskCancelled(String),

    #[error("Storage error: {0}")]
    Storage(String),

    #[error("Simulated process crash at {0}")]
    SimulatedCrash(CrashPoint),
}

impl DomainError {
    #[must_use]
    pub fn provider_rate_limited(msg: impl Into<String>) -> Self {
        Self::TransientRetryable {
            code: "PROVIDER_RATE_LIMITED".to_string(),
            message: msg.into(),
        }
    }

    #[must_use]
    pub fn provider_unavailable(msg: impl Into<String>) -> Self {
        Self::TransientRetryable {
            code: "PROVIDER_UNAVAILABLE".to_string(),
            message: msg.into(),
        }
    }

    #[must_use]
    pub fn transient(code: impl Into<String>, msg: impl Into<String>) -> Self {
        Self::TransientRetryable {
            code: code.into(),
            message: msg.into(),
        }
    }

    #[must_use]
    pub fn fatal(code: impl Into<String>, msg: impl Into<String>) -> Self {
        Self::FatalTask {
            code: code.into(),
            message: msg.into(),
        }
    }

    #[must_use]
    pub fn code(&self) -> &str {
        match self {
            Self::InvalidStateTransition { .. } => "INVALID_STATE_TRANSITION",
            Self::IdempotencyConflict(_) => "IDEMPOTENCY_KEY_CONFLICT",
            Self::StaleLeaseFencing(_) => "STALE_LEASE_FENCED",
            Self::TaskNotFound(_) => "TASK_NOT_FOUND",
            Self::TransientRetryable { code, .. } => code.as_str(),
            Self::ToolValidation(_) => "TOOL_VALIDATION_ERROR",
            Self::CitationIntegrity(_) => "CITATION_INTEGRITY_FAILED",
            Self::ContextLengthExceeded(_) => "CONTEXT_LENGTH_EXCEEDED",
            Self::SandboxViolation(_) => "SANDBOX_VIOLATION",
            Self::BudgetExceeded(_) => "BUDGET_EXCEEDED",
            Self::FatalTask { code, .. } => code.as_str(),
            Self::TaskCancelled(_) => "TASK_CANCELLED",
            Self::Storage(_) => "STORAGE_ERROR",
            Self::SimulatedCrash(_) => "SIMULATED_CRASH",
        }
    }

    #[must_use]
    pub const fn category(&self) -> ErrorCategory {
        match self {
            Self::InvalidStateTransition { .. }
            | Self::IdempotencyConflict(_)
            | Self::TaskNotFound(_)
            | Self::TaskCancelled(_) => ErrorCategory::ClientProtocol,
            Self::StaleLeaseFencing(_) => ErrorCategory::FencingConflict,
            Self::TransientRetryable { .. } => ErrorCategory::TransientRetryable,
            Self::ToolValidation(_)
            | Self::CitationIntegrity(_)
            | Self::ContextLengthExceeded(_) => ErrorCategory::AgentRecoverable,
            Self::SandboxViolation(_)
            | Self::BudgetExceeded(_)
            | Self::FatalTask { .. }
            | Self::Storage(_)
            | Self::SimulatedCrash(_) => ErrorCategory::Fatal,
        }
    }

    #[must_use]
    pub const fn is_stale_fencing(&self) -> bool {
        matches!(self, Self::StaleLeaseFencing(_))
    }

    #[must_use]
    pub const fn is_simulated_crash(&self) -> bool {
        matches!(self, Self::SimulatedCrash(_))
    }
}
