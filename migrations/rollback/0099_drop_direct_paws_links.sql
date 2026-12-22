-- Recreates the direct Paws tables and column empty, for an older binary.
-- The dropped link attempts, personal Paws grants and notification origins
-- cannot be restored; members link their Paws accounts again on that build.
ALTER TABLE dashboard_login ADD COLUMN paws_ticket uuid;

CREATE TABLE paws_link_attempts (
    id uuid PRIMARY KEY,
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    actor text NOT NULL,
    channel text NOT NULL,
    scope_revision bigint NOT NULL,
    connection_revision bigint NOT NULL,
    plugin_revision bigint NOT NULL,
    origin text NOT NULL,
    browser_session text,
    state_digest text UNIQUE,
    key_id text,
    sealed_verifier bytea,
    claimed boolean NOT NULL DEFAULT false,
    expires_at timestamptz NOT NULL DEFAULT clock_timestamp() + interval '10 minutes',
    CHECK ((browser_session IS NOT NULL) = (state_digest IS NOT NULL)),
    CHECK ((key_id IS NOT NULL) = (sealed_verifier IS NOT NULL))
);
CREATE INDEX paws_link_attempts_expiry ON paws_link_attempts(expires_at);
CREATE INDEX paws_link_attempts_actor ON paws_link_attempts(team_id,generation,actor);

CREATE TABLE paws_member_grants (
    id uuid PRIMARY KEY,
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    actor text NOT NULL,
    connection_revision bigint NOT NULL,
    plugin_revision bigint NOT NULL,
    origin text NOT NULL,
    key_id text NOT NULL,
    sealed_grant bytea NOT NULL,
    expires_at timestamptz NOT NULL,
    UNIQUE(team_id,generation,actor)
);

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
DO $ledger$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 99;
    END IF;
END $ledger$;
