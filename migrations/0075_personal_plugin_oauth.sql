-- Personal OAuth is intentionally separate from connection-wide plugin grants.
-- Unlink nulls the sealed grant but preserves its fencing generation.
CREATE TABLE personal_plugin_grants (
    team_id text NOT NULL REFERENCES workspace(team_id),
    workspace_generation bigint NOT NULL,
    actor text NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    connection_revision bigint NOT NULL CHECK (connection_revision > 0),
    grant_generation bigint NOT NULL DEFAULT 0 CHECK (grant_generation >= 0),
    key_id text,
    nonce bytea,
    ciphertext bytea,
    PRIMARY KEY(team_id, workspace_generation, actor, plugin_id, connection_id),
    CHECK (
        (key_id IS NULL AND nonce IS NULL AND ciphertext IS NULL) OR
        (key_id IS NOT NULL AND nonce IS NOT NULL AND octet_length(nonce) = 24
         AND ciphertext IS NOT NULL AND octet_length(ciphertext) >= 16)
    )
);

CREATE TABLE personal_plugin_oauth_pending (
    state_digest text PRIMARY KEY CHECK (state_digest ~ '^[0-9a-f]{64}$'),
    team_id text NOT NULL REFERENCES workspace(team_id),
    workspace_generation bigint NOT NULL,
    actor text NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    browser_session text NOT NULL REFERENCES dashboard_session(id) ON DELETE CASCADE,
    connection_revision bigint NOT NULL CHECK (connection_revision > 0),
    grant_generation bigint NOT NULL CHECK (grant_generation >= 0),
    expires_at timestamptz NOT NULL,
    key_id text NOT NULL,
    nonce bytea NOT NULL CHECK (octet_length(nonce) = 24),
    ciphertext bytea NOT NULL CHECK (octet_length(ciphertext) >= 16)
);
CREATE INDEX personal_plugin_oauth_pending_expiry ON personal_plugin_oauth_pending(expires_at);
