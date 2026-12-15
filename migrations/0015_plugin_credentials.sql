-- App configuration is independent of the connected OAuth grant. Preserve
-- existing connection_credentials rows and their encryption contexts.
CREATE TABLE plugin_credentials (
    team_id text NOT NULL REFERENCES workspace,
    plugin_id text NOT NULL CHECK (plugin_id <> ''),
    connection_id text NOT NULL,
    field_name text NOT NULL CHECK (field_name <> ''),
    revision bigint NOT NULL CHECK (revision > 0),
    key_id text NOT NULL,
    nonce bytea NOT NULL CHECK (octet_length(nonce) = 24),
    ciphertext bytea NOT NULL CHECK (octet_length(ciphertext) >= 16),
    PRIMARY KEY (team_id, plugin_id, connection_id, field_name)
);
