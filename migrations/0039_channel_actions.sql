-- Approval exceptions never confer a write grant.
CREATE TABLE channel_action_policy (
 team_id text NOT NULL, generation bigint NOT NULL, channel text NOT NULL,
 snapshot text NOT NULL, version uuid NOT NULL, tools text[] NOT NULL,
 actor text NOT NULL, updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(team_id,generation,channel)
);
-- Reserve before committing. Even a reclaimed job cannot issue the write twice.
CREATE TABLE channel_action_runs (
 run_id uuid REFERENCES queue_runs(id) ON DELETE CASCADE,
 fingerprint bytea NOT NULL, receipt uuid NOT NULL UNIQUE,
 PRIMARY KEY(run_id,fingerprint)
);
ALTER TABLE queue_runs ADD COLUMN continuation_reply bytea;
