ALTER TABLE tasks ADD COLUMN enable_critic BOOLEAN NOT NULL DEFAULT 0;
ALTER TABLE tasks ADD COLUMN critic_model_name VARCHAR(128);
ALTER TABLE tasks ADD COLUMN critic_verdict_json JSON;

CREATE TABLE decision_entries (
    id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    task_id VARCHAR(26) NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    step_seq INTEGER NOT NULL DEFAULT 0,
    lease_epoch INTEGER NOT NULL DEFAULT 0,
    phase VARCHAR(64) NOT NULL,
    decision VARCHAR(300) NOT NULL,
    rationale TEXT NOT NULL DEFAULT '',
    evidence_pointer VARCHAR(500) NOT NULL DEFAULT '',
    outcome VARCHAR(120) NOT NULL DEFAULT 'recorded',
    created_at DATETIME NOT NULL
);

CREATE INDEX ix_decision_entries_task_seq ON decision_entries (task_id, id);
