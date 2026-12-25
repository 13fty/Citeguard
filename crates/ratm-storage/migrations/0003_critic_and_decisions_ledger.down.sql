DROP INDEX IF EXISTS ix_decision_entries_task_seq;
DROP TABLE IF EXISTS decision_entries;
ALTER TABLE tasks DROP COLUMN critic_verdict_json;
ALTER TABLE tasks DROP COLUMN critic_model_name;
ALTER TABLE tasks DROP COLUMN enable_critic;
