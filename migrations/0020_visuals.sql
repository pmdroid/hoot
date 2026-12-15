-- Requested visuals. Each row is one version that a queue run posts inline.
-- The original request, HTML source and PNG are sealed with the installation
-- key. Slack only ever sees the opaque handle. Rows share the run's 24-hour
-- retention and earlier versions stay until they expire.
CREATE TABLE visual_artifacts (
    id uuid PRIMARY KEY,
    handle text NOT NULL UNIQUE,
    run_id uuid NOT NULL UNIQUE REFERENCES queue_runs ON DELETE CASCADE,
    parent uuid REFERENCES visual_artifacts ON DELETE SET NULL,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    scope_revision bigint NOT NULL,
    actor text NOT NULL,
    version integer NOT NULL CHECK (version BETWEEN 1 AND 20),
    key_id text NOT NULL,
    source bytea NOT NULL,
    png bytea NOT NULL,
    title text NOT NULL,
    caption text NOT NULL,
    alt_text text NOT NULL,
    -- Private Slack file reused by every delivery retry of this version.
    file_id text,
    -- The run currently making the next version. One at a time.
    regen_run uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL DEFAULT now() + interval '24 hours'
);
CREATE INDEX visual_artifacts_expiration ON visual_artifacts (expires_at);
CREATE INDEX visual_artifacts_parent ON visual_artifacts (parent);
