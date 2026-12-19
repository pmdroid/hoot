-- Local provenance only. No Hoot actor identifiers are accepted from Paws.
CREATE TABLE paws_notification_origins (
    receipt uuid PRIMARY KEY,
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    subscription text NOT NULL,
    actor text NOT NULL,
    channel text NOT NULL,
    scope_revision bigint NOT NULL,
    grant_id uuid NOT NULL,
    connection_revision bigint NOT NULL,
    plugin_revision bigint NOT NULL,
    origin text NOT NULL,
    issue_id uuid,
    expires_at timestamptz NOT NULL DEFAULT clock_timestamp() + interval '90 days',
    UNIQUE (team_id, generation, subscription, issue_id)
);
CREATE TABLE paws_notification_events (
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    subscription text NOT NULL,
    event_id text NOT NULL,
    issue_id uuid NOT NULL,
    scope_tag char(64) NOT NULL,
    kind text NOT NULL CHECK (kind IN ('pull_request.ready','question.opened')),
    link text NOT NULL,
    state text NOT NULL DEFAULT 'pending'
        CHECK (state IN ('pending','reserved','sent','discarded','uncertain')),
    attempts int NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 3),
    retry_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    expires_at timestamptz NOT NULL DEFAULT clock_timestamp() + interval '10 minutes',
    retain_until timestamptz NOT NULL DEFAULT clock_timestamp() + interval '90 days',
    PRIMARY KEY(team_id,generation,subscription,event_id)
);
CREATE INDEX paws_notification_pending ON paws_notification_events(team_id,generation,subscription,retry_at,expires_at)
    WHERE state='pending';
