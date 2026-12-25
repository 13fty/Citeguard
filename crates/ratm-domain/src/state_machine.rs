//! Canonical task lifecycle state machine.

use crate::enums::TaskStatus;
use crate::errors::DomainError;

/// Allowed transitions for a given canonical `TaskStatus`.
#[must_use]
pub const fn allowed_targets(current: TaskStatus) -> &'static [TaskStatus] {
    match current {
        TaskStatus::Pending => &[TaskStatus::Running, TaskStatus::Cancelled],
        TaskStatus::Running => &[
            TaskStatus::Completed,
            TaskStatus::Failed,
            TaskStatus::Cancelled,
            TaskStatus::Pending,
        ],
        TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled => &[],
    }
}

/// Complete list of all valid `(source, target)` transitions.
#[must_use]
pub fn all_allowed_edges() -> Vec<(TaskStatus, TaskStatus)> {
    let mut edges = Vec::new();
    for src in TaskStatus::all() {
        for &dst in allowed_targets(src) {
            edges.push((src, dst));
        }
    }
    edges
}

/// Return `true` iff transitioning from `current` to `target` is permitted.
#[must_use]
pub fn can_transition(current: TaskStatus, target: TaskStatus) -> bool {
    allowed_targets(current).contains(&target)
}

/// Validate `current -> target` or return `DomainError::InvalidStateTransition`.
pub fn assert_transition(current: TaskStatus, target: TaskStatus) -> Result<(), DomainError> {
    if !can_transition(current, target) {
        return Err(DomainError::InvalidStateTransition { current, target });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_states_have_no_outgoing_transitions() {
        for terminal in [
            TaskStatus::Completed,
            TaskStatus::Failed,
            TaskStatus::Cancelled,
        ] {
            assert!(terminal.is_terminal());
            for target in TaskStatus::all() {
                assert!(!can_transition(terminal, target));
                assert!(assert_transition(terminal, target).is_err());
            }
        }
    }

    #[test]
    fn valid_lifecycle_transitions_succeed() {
        assert!(can_transition(TaskStatus::Pending, TaskStatus::Running));
        assert!(can_transition(TaskStatus::Pending, TaskStatus::Cancelled));
        assert!(!can_transition(TaskStatus::Pending, TaskStatus::Completed));
        assert!(can_transition(TaskStatus::Running, TaskStatus::Completed));
        assert!(can_transition(TaskStatus::Running, TaskStatus::Failed));
        assert!(can_transition(TaskStatus::Running, TaskStatus::Cancelled));
        assert!(can_transition(TaskStatus::Running, TaskStatus::Pending));
    }
}
