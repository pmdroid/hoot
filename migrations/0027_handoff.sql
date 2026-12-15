-- Only authenticated Slack interactions supply a picker selection.
CREATE TABLE handoff_selections (
    run_id uuid PRIMARY KEY REFERENCES queue_runs ON DELETE CASCADE,
    permalink text NOT NULL,
    expires_at timestamptz NOT NULL DEFAULT now() + interval '5 minutes'
);

CREATE TABLE handoff_destinations (
    id uuid PRIMARY KEY,
    run_id uuid NOT NULL UNIQUE REFERENCES queue_runs ON DELETE CASCADE,
    requester text NOT NULL,
    source_revision bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    question text NOT NULL,
    target_revision bigint NOT NULL,
    fingerprint bytea NOT NULL,
    expires_at timestamptz NOT NULL DEFAULT now() + interval '5 minutes'
);
