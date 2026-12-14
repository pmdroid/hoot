-- Keep retry identifiers after the short-lived conversation content expires.
-- Slack may emit different event IDs for the same app_mention and message.
CREATE TABLE queue_inbox (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    event_id text NOT NULL,
    channel text NOT NULL,
    ts text NOT NULL,
    received_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (team_id, generation, event_id),
    UNIQUE (team_id, generation, channel, ts)
);
CREATE INDEX queue_inbox_age ON queue_inbox (received_at);

-- Admission and confirmation both allocate a position on this timeline.
-- Changing the shared scope also closes the earlier conversation window.
CREATE TABLE queue_threads (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    scope_revision bigint NOT NULL,
    seq bigint NOT NULL DEFAULT 0,
    active_until timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (team_id, generation, channel, root, scope_revision)
);

-- One row holds both the queued read and its one possible outbox entry.
-- 'reconcile' is durable *before* dispatch, so a crash cannot invite a resend.
CREATE TABLE queue_runs (
    id uuid PRIMARY KEY,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    scope_revision bigint NOT NULL,
    actor text NOT NULL,
    ts text NOT NULL,
    text text NOT NULL,
    cutoff bigint NOT NULL,
    model_revision bigint NOT NULL,
    model text NOT NULL,
    tools boolean NOT NULL,
    org text NOT NULL,
    project text NOT NULL,
    project_id text NOT NULL,
    environment text NOT NULL,
    stage text NOT NULL DEFAULT 'read'
        CHECK (stage IN ('read', 'send', 'reconcile', 'sent', 'cancelled')),
    token uuid,
    lease_until timestamptz,
    attempts integer NOT NULL DEFAULT 0,
    ready_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL DEFAULT now() + interval '24 hours',
    answer text,
    reply_ts text,
    reply_seq bigint,
    FOREIGN KEY (team_id, generation, channel, root, scope_revision)
        REFERENCES queue_threads,
    UNIQUE (team_id, generation, channel, ts),
    CHECK ((stage = 'sent') = (reply_ts IS NOT NULL)),
    CHECK ((stage = 'sent') = (reply_seq IS NOT NULL)),
    CHECK (stage IN ('read','cancelled') OR answer IS NOT NULL)
);
CREATE INDEX queue_ready ON queue_runs (team_id, generation, ready_at)
    WHERE stage IN ('read','send','reconcile');
CREATE INDEX queue_history ON queue_runs
    (team_id, generation, channel, root, scope_revision, reply_seq DESC);
CREATE INDEX queue_expiration ON queue_runs (expires_at);
