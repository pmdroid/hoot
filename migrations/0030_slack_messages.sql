CREATE TABLE slack_messages (
    id uuid PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES queue_runs (id) ON DELETE CASCADE,
    channel text NOT NULL,
    root text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('interim')),
    ts text,
    version integer NOT NULL DEFAULT 1,
    content_hash bytea NOT NULL,
    first_hash bytea NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    edited_at timestamptz,
    changed_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    UNIQUE (run_id, first_hash)
);
CREATE INDEX slack_messages_channel ON slack_messages (channel, changed_at DESC);
