-- A workspace has one shared connection per provider in the pilot.
-- A restored old bundle must not validate against a newer settings revision.
ALTER TABLE workspace
    ADD COLUMN openrouter_key_revision bigint NOT NULL DEFAULT 0,
    ADD COLUMN sentry_key_revision bigint NOT NULL DEFAULT 0;

CREATE TABLE connection_credentials (
    team_id text NOT NULL REFERENCES workspace(team_id),
    provider text NOT NULL CHECK (provider IN ('openrouter', 'sentry')),
    revision bigint NOT NULL CHECK (revision > 0),
    key_id text NOT NULL,
    nonce bytea NOT NULL CHECK (octet_length(nonce) = 24),
    ciphertext bytea NOT NULL CHECK (octet_length(ciphertext) > 16),
    PRIMARY KEY (team_id, provider)
);
