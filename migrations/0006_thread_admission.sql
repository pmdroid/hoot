-- Slack expects its acknowledgement before a potentially slow membership
-- check. An inbox reservation is not enough to authorize later follow-ups.
ALTER TABLE queue_runs
    ADD COLUMN mention boolean NOT NULL DEFAULT false,
    ADD COLUMN admitted boolean NOT NULL DEFAULT false,
    ADD COLUMN received_at timestamptz NOT NULL DEFAULT clock_timestamp();

CREATE INDEX queue_admission ON queue_runs
    (team_id, generation, channel, root, scope_revision, cutoff)
    WHERE stage='read' AND NOT admitted;
