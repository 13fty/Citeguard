ALTER TABLE tasks ADD COLUMN workspace_trusted BOOLEAN NOT NULL DEFAULT 0;
ALTER TABLE tasks ADD COLUMN research_plan_json JSON;
