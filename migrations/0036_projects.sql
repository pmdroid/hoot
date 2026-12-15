ALTER TABLE queue_threads
    ADD COLUMN project_version uuid UNIQUE NOT NULL DEFAULT gen_random_uuid(),
    ADD COLUMN project_state text CHECK (project_state IN ('active','paused','ended')),
    ADD COLUMN project_data bytea CHECK (octet_length(project_data)<=8232),
    ADD COLUMN project_scope jsonb,
    ADD COLUMN project_started timestamptz,
    ADD COLUMN project_until timestamptz;
CREATE INDEX thread_projects ON queue_threads(team_id,generation,channel)
    WHERE project_state IS NOT NULL;
ALTER TABLE queue_runs ADD COLUMN project_reply boolean NOT NULL DEFAULT false;
