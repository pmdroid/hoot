-- Provider-independent plugin broker state (PAS-3896). Existing
-- connection_credentials, plugin_credentials and dashboard_session OAuth
-- columns are unchanged, so current Linear and GitHub grants keep working.

-- Single-use OAuth state. Only a SHA-256 digest of the state is stored, and
-- any replica can consume it, so consent may start and finish on different
-- servers. The session reference removes pending consents on sign-out.
CREATE TABLE plugin_oauth_state (
    state_digest text PRIMARY KEY CHECK (length(state_digest) = 64),
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    plugin_id text NOT NULL CHECK (plugin_id <> ''),
    connection_id text NOT NULL CHECK (connection_id <> ''),
    session_id text NOT NULL REFERENCES dashboard_session(id) ON DELETE CASCADE,
    writes boolean NOT NULL,
    verifier text,
    expires_at timestamptz NOT NULL
);
CREATE INDEX plugin_oauth_state_expiry ON plugin_oauth_state(expires_at);

-- Encrypted OAuth grants, bound to the workspace, plugin and connection by
-- the encryption context. Refresh locks the row, so one replica rotates.
CREATE TABLE plugin_grants (
    team_id text NOT NULL REFERENCES workspace,
    plugin_id text NOT NULL CHECK (plugin_id <> ''),
    connection_id text NOT NULL CHECK (connection_id <> ''),
    revision bigint NOT NULL CHECK (revision > 0),
    key_id text NOT NULL,
    nonce bytea NOT NULL CHECK (octet_length(nonce) = 24),
    ciphertext bytea NOT NULL CHECK (octet_length(ciphertext) >= 16),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (team_id, plugin_id, connection_id)
);

-- One row per confirmed write, created before the request is sent. The
-- primary key makes each confirmation single-use. 'started' or 'uncertain'
-- rows are reconciliation work and are never retried automatically.
CREATE TABLE plugin_write_receipts (
    team_id text NOT NULL REFERENCES workspace,
    receipt_id text NOT NULL CHECK (receipt_id <> ''),
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    operation text NOT NULL,
    request_digest text NOT NULL CHECK (length(request_digest) = 64),
    status text NOT NULL DEFAULT 'started'
        CHECK (status IN ('started', 'succeeded', 'failed', 'uncertain')),
    created_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    PRIMARY KEY (team_id, receipt_id)
);
CREATE INDEX plugin_write_receipts_open ON plugin_write_receipts(team_id)
    WHERE status IN ('started', 'uncertain');
