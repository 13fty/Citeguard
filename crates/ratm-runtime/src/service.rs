//! `TaskService` application facade shared across CLI and HTTP API.

use std::path::Path;

use ratm_domain::config::Settings;
use ratm_domain::errors::DomainError;
use ratm_domain::models::{TaskCreate, TaskSummary};
use ratm_storage::{AuditEventRecord, TaskRepository};
use serde_json::Value;

/// Validates workspace whitelist boundaries and coordinates repository operations.
#[derive(Clone)]
pub struct TaskService {
    settings: Settings,
    repository: TaskRepository,
}

impl TaskService {
    #[must_use]
    pub fn new(settings: Settings, repository: TaskRepository) -> Self {
        Self {
            settings,
            repository,
        }
    }

    pub async fn submit_task(
        &self,
        payload: TaskCreate,
        actor: &str,
    ) -> Result<TaskSummary, DomainError> {
        let is_cli_local = actor == "cli";
        self.submit_task_with_trust(payload, actor, is_cli_local)
            .await
    }

    pub async fn submit_task_with_trust(
        &self,
        mut payload: TaskCreate,
        actor: &str,
        trust_workspace: bool,
    ) -> Result<TaskSummary, DomainError> {
        let candidate = Path::new(&payload.workspace_root)
            .canonicalize()
            .map_err(|_| {
                DomainError::SandboxViolation(format!(
                    "workspace_root '{}' is not an existing directory",
                    payload.workspace_root
                ))
            })?;
        if candidate.parent().is_none() {
            return Err(DomainError::SandboxViolation(
                "Filesystem root '/' cannot be used as workspace_root".to_string(),
            ));
        }

        if !trust_workspace && !self.settings.is_workspace_allowed(&candidate) {
            return Err(DomainError::SandboxViolation(format!(
                "workspace_root '{}' is outside RATM_ALLOWED_WORKSPACE_ROOTS",
                candidate.display()
            )));
        }
        if !candidate.is_dir() {
            return Err(DomainError::SandboxViolation(format!(
                "workspace_root '{}' is not an existing directory",
                candidate.display()
            )));
        }

        payload.workspace_root = candidate.to_string_lossy().into_owned();
        payload.workspace_trusted = trust_workspace;
        self.repository.create_task(payload, actor).await
    }

    pub async fn get_task(&self, task_id: &str) -> Result<Option<TaskSummary>, DomainError> {
        self.repository.get_task(task_id).await
    }

    pub async fn get_final_report(&self, task_id: &str) -> Result<Option<Value>, DomainError> {
        self.repository.get_final_report(task_id).await
    }

    pub async fn list_tasks(&self, limit: i64) -> Result<Vec<TaskSummary>, DomainError> {
        self.repository.list_tasks(limit).await
    }

    pub async fn cancel_task(
        &self,
        task_id: &str,
        actor: &str,
        reason: &str,
    ) -> Result<TaskSummary, DomainError> {
        self.repository.request_cancel(task_id, actor, reason).await
    }

    pub async fn list_events(
        &self,
        task_id: &str,
        after_id: i64,
        limit: i64,
    ) -> Result<Vec<AuditEventRecord>, DomainError> {
        self.repository
            .list_audit_events(task_id, after_id, limit)
            .await
    }
}
