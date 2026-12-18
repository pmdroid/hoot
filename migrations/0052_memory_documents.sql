-- New documents start empty. Old entry tables remain untouched and unused.
CREATE TABLE memory_documents (
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    scope_key bytea NOT NULL CHECK (octet_length(scope_key) = 32),
    revision bigint NOT NULL CHECK (revision > 0 AND revision <= 9007199254740991),
    sealed_markdown bytea NOT NULL CHECK (octet_length(sealed_markdown) BETWEEN 40 AND 16424),
    PRIMARY KEY (team_id, generation, scope_key)
);

CREATE TABLE memory_dm_receipts (
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    event_key bytea NOT NULL CHECK (octet_length(event_key) = 32),
    expires_at timestamptz NOT NULL DEFAULT clock_timestamp() + interval '1 day',
    PRIMARY KEY (team_id, generation, event_key)
);
CREATE INDEX memory_dm_receipts_expiration ON memory_dm_receipts (expires_at);
