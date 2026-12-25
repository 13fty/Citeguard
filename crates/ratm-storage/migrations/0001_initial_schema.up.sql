CREATE TABLE tasks (
    id VARCHAR(26) NOT NULL PRIMARY KEY,
    client_idempotency_key VARCHAR(128) UNIQUE,
    status VARCHAR(16) NOT NULL,
    cancel_requested BOOLEAN NOT NULL,
    goal_prompt TEXT NOT NULL,
    workspace_root TEXT NOT NULL,
    available_at DATETIME NOT NULL,
    lease_owner VARCHAR(128),
    lease_epoch INTEGER NOT NULL,
    lease_expires_at DATETIME,
    attempt_count INTEGER NOT NULL,
    max_attempts INTEGER NOT NULL,
    resume_count INTEGER NOT NULL,
    uncertain_llm_calls INTEGER NOT NULL,
    validation_retry_count INTEGER NOT NULL,
    max_validation_retries INTEGER NOT NULL,
    max_steps INTEGER NOT NULL,
    max_context_tokens INTEGER NOT NULL,
    max_total_tokens INTEGER NOT NULL,
    prompt_tokens INTEGER NOT NULL,
    completion_tokens INTEGER NOT NULL,
    prompt_version VARCHAR(64) NOT NULL,
    model_name VARCHAR(128) NOT NULL,
    final_output_json JSON,
    last_error_code VARCHAR(64),
    last_error_message TEXT,
    created_at DATETIME NOT NULL,
    updated_at DATETIME NOT NULL,
    started_at DATETIME,
    finished_at DATETIME
);

CREATE INDEX ix_tasks_queue_poll ON tasks (status, available_at, id);
CREATE INDEX ix_tasks_lease_expiry ON tasks (status, lease_expires_at);

CREATE TABLE task_steps (
    id VARCHAR(26) NOT NULL PRIMARY KEY,
    task_id VARCHAR(26) NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    step_seq INTEGER NOT NULL,
    phase VARCHAR(32) NOT NULL,
    llm_response_json JSON,
    model_name VARCHAR(128),
    prompt_tokens INTEGER NOT NULL,
    completion_tokens INTEGER NOT NULL,
    latency_ms INTEGER,
    created_at DATETIME NOT NULL,
    completed_at DATETIME,
    CONSTRAINT uq_task_steps_task_seq UNIQUE (task_id, step_seq)
);

CREATE TABLE tool_executions (
    id VARCHAR(26) NOT NULL PRIMARY KEY,
    task_id VARCHAR(26) NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    step_id VARCHAR(26) NOT NULL REFERENCES task_steps(id) ON DELETE CASCADE,
    tool_index INTEGER NOT NULL,
    tool_call_id VARCHAR(128) NOT NULL,
    tool_name VARCHAR(64) NOT NULL,
    status VARCHAR(16) NOT NULL,
    attempt_count INTEGER NOT NULL,
    arguments_json JSON NOT NULL,
    result_json JSON,
    evidence_meta_json JSON,
    error_message TEXT,
    duration_ms INTEGER,
    created_at DATETIME NOT NULL,
    finished_at DATETIME,
    CONSTRAINT uq_tool_executions_step_idx UNIQUE (step_id, tool_index)
);

CREATE INDEX ix_tool_executions_task_status ON tool_executions (task_id, status);

CREATE TABLE document_snapshots (
    id VARCHAR(26) NOT NULL PRIMARY KEY,
    task_id VARCHAR(26) NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    source_path TEXT NOT NULL,
    file_sha256 VARCHAR(64) NOT NULL,
    extractor_version VARCHAR(32) NOT NULL,
    page_lines_json JSON NOT NULL,
    created_at DATETIME NOT NULL,
    CONSTRAINT uq_doc_snapshots_key UNIQUE (task_id, source_path, file_sha256, extractor_version)
);

CREATE TABLE validation_records (
    id VARCHAR(26) NOT NULL PRIMARY KEY,
    task_id VARCHAR(26) NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    step_id VARCHAR(26) NOT NULL REFERENCES task_steps(id) ON DELETE CASCADE,
    retry_seq INTEGER NOT NULL,
    schema_passed BOOLEAN NOT NULL,
    provenance_passed BOOLEAN NOT NULL,
    anchor_passed BOOLEAN NOT NULL,
    violations_json JSON NOT NULL,
    created_at DATETIME NOT NULL
);

CREATE TABLE audit_events (
    id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    task_id VARCHAR(26) NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    lease_epoch INTEGER NOT NULL,
    event_type VARCHAR(64) NOT NULL,
    actor VARCHAR(128) NOT NULL,
    payload_json JSON NOT NULL,
    created_at DATETIME NOT NULL
);

CREATE INDEX ix_audit_events_task_cursor ON audit_events (task_id, id);
