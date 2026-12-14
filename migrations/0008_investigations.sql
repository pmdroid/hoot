ALTER TABLE workspace ADD COLUMN linear_writes boolean NOT NULL DEFAULT false;
ALTER TABLE queue_runs
    ADD COLUMN proposal jsonb,
    ADD COLUMN proposal_until timestamptz,
    ADD COLUMN consumed_at timestamptz,
    ADD COLUMN watch jsonb,
    ADD COLUMN next_poll timestamptz,
    ADD COLUMN watch_parent uuid;
CREATE INDEX queue_watch_due ON queue_runs(next_poll) WHERE next_poll IS NOT NULL;
ALTER TABLE workspace ADD COLUMN reply_mode text NOT NULL DEFAULT 'threads' CHECK(reply_mode IN ('threads','mentions','all'));
ALTER TABLE queue_threads ADD COLUMN muted boolean NOT NULL DEFAULT false;
