//! Canonical domain enumerations matching REST API, SQLite, and Web UI schemas.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Canonical external task lifecycle states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TaskStatus {
    Pending,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl TaskStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "PENDING",
            Self::Running => "RUNNING",
            Self::Completed => "COMPLETED",
            Self::Failed => "FAILED",
            Self::Cancelled => "CANCELLED",
        }
    }

    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    #[must_use]
    pub const fn all() -> [Self; 5] {
        [
            Self::Pending,
            Self::Running,
            Self::Completed,
            Self::Failed,
            Self::Cancelled,
        ]
    }
}

impl fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TaskStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "PENDING" => Ok(Self::Pending),
            "RUNNING" => Ok(Self::Running),
            "COMPLETED" => Ok(Self::Completed),
            "FAILED" => Ok(Self::Failed),
            "CANCELLED" => Ok(Self::Cancelled),
            other => Err(format!("Unknown TaskStatus: '{other}'")),
        }
    }
}

/// Two-phase step checkpoint states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum StepPhase {
    PlanningLlm,
    StepPlanned,
    ExecutingTools,
    StepCompleted,
}

impl StepPhase {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PlanningLlm => "PLANNING_LLM",
            Self::StepPlanned => "STEP_PLANNED",
            Self::ExecutingTools => "EXECUTING_TOOLS",
            Self::StepCompleted => "STEP_COMPLETED",
        }
    }
}

impl fmt::Display for StepPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for StepPhase {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "PLANNING_LLM" => Ok(Self::PlanningLlm),
            "STEP_PLANNED" => Ok(Self::StepPlanned),
            "EXECUTING_TOOLS" => Ok(Self::ExecutingTools),
            "STEP_COMPLETED" => Ok(Self::StepCompleted),
            other => Err(format!("Unknown StepPhase: '{other}'")),
        }
    }
}

/// Per-tool execution ledger states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ToolExecutionStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
}

impl ToolExecutionStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "PENDING",
            Self::Running => "RUNNING",
            Self::Succeeded => "SUCCEEDED",
            Self::Failed => "FAILED",
        }
    }
}

impl fmt::Display for ToolExecutionStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ToolExecutionStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "PENDING" => Ok(Self::Pending),
            "RUNNING" => Ok(Self::Running),
            "SUCCEEDED" => Ok(Self::Succeeded),
            "FAILED" => Ok(Self::Failed),
            other => Err(format!("Unknown ToolExecutionStatus: '{other}'")),
        }
    }
}

/// Three-tier runtime failure classification plus fencing/protocol guards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCategory {
    TransientRetryable,
    AgentRecoverable,
    Fatal,
    FencingConflict,
    ClientProtocol,
}

/// Pre-tuned resource budget profiles for research tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskProfile {
    Standard,
    Deep,
}

impl TaskProfile {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Deep => "deep",
        }
    }
}

impl fmt::Display for TaskProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TaskProfile {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "standard" => Ok(Self::Standard),
            "deep" => Ok(Self::Deep),
            other => Err(format!(
                "Unknown TaskProfile: '{other}' (expected 'standard' or 'deep')"
            )),
        }
    }
}

/// Immutable audit log event types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AuditEventType {
    TaskCreated,
    LeaseAcquired,
    LeaseRecovered,
    StaleLeaseFenced,
    StepPlanned,
    PlanUpdated,
    ToolExecuted,
    ValidationFailed,
    ValidationPassed,
    CriticPassed,
    CriticRejected,
    DecisionRecorded,
    RetryScheduled,
    CancelRequested,
    TaskCancelled,
    TaskCompleted,
    TaskFailed,
}

impl AuditEventType {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TaskCreated => "TASK_CREATED",
            Self::LeaseAcquired => "LEASE_ACQUIRED",
            Self::LeaseRecovered => "LEASE_RECOVERED",
            Self::StaleLeaseFenced => "STALE_LEASE_FENCED",
            Self::StepPlanned => "STEP_PLANNED",
            Self::PlanUpdated => "PLAN_UPDATED",
            Self::ToolExecuted => "TOOL_EXECUTED",
            Self::ValidationFailed => "VALIDATION_FAILED",
            Self::ValidationPassed => "VALIDATION_PASSED",
            Self::CriticPassed => "CRITIC_PASSED",
            Self::CriticRejected => "CRITIC_REJECTED",
            Self::DecisionRecorded => "DECISION_RECORDED",
            Self::RetryScheduled => "RETRY_SCHEDULED",
            Self::CancelRequested => "CANCEL_REQUESTED",
            Self::TaskCancelled => "TASK_CANCELLED",
            Self::TaskCompleted => "TASK_COMPLETED",
            Self::TaskFailed => "TASK_FAILED",
        }
    }
}

impl fmt::Display for AuditEventType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
