-- Generic Apps settings for plugin setup entries (PAS-3916). Non-secret
-- values only: secret and file fields and API keys stay in
-- plugin_credentials, encrypted by the vault. Every replica reads and writes
-- these rows directly, so no restart or sticky session is needed.
CREATE TABLE plugin_settings (
    team_id text NOT NULL REFERENCES workspace,
    plugin_id text NOT NULL CHECK (plugin_id ~ '^[a-z][a-z0-9_]{0,47}$'),
    connection_id text NOT NULL CHECK (connection_id ~ '^[a-z0-9][a-z0-9_-]{0,47}$'),
    revision bigint NOT NULL CHECK (revision > 0),
    -- The setup entry revision these values were validated against.
    schema_revision text NOT NULL CHECK (schema_revision ~ '^[0-9a-f]{64}$'),
    auth_choice text,
    settings jsonb NOT NULL CHECK (jsonb_typeof(settings) = 'object'),
    updated_by text NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (team_id, plugin_id, connection_id)
);

-- Unsaved credentials under test, shared by every replica for a few minutes.
-- The fields are sealed with the installation key and bound to the session.
CREATE TABLE plugin_setup_candidates (
    id uuid PRIMARY KEY,
    team_id text NOT NULL REFERENCES workspace,
    session_id text NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    auth_choice text NOT NULL,
    schema_revision text NOT NULL,
    expires_at timestamptz NOT NULL,
    key_id text NOT NULL,
    nonce bytea NOT NULL CHECK (octet_length(nonce) = 24),
    ciphertext bytea NOT NULL CHECK (octet_length(ciphertext) >= 16)
);
CREATE INDEX plugin_setup_candidates_session ON plugin_setup_candidates (team_id, session_id);

-- Option discovery and connection tests per admin per minute, across replicas.
CREATE TABLE plugin_setup_reads (
    team_id text NOT NULL REFERENCES workspace,
    actor text NOT NULL,
    window_start timestamptz NOT NULL,
    reads integer NOT NULL,
    PRIMARY KEY (team_id, actor, window_start)
);
