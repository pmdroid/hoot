-- An authenticated observation belongs to the pinned connection of a run.
-- Only projected metadata and argument-free route names are encrypted here.
CREATE TABLE mcp_context (
    id uuid PRIMARY KEY,
    run_id uuid NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('catalog','route')),
    sealed bytea NOT NULL CHECK (octet_length(sealed) BETWEEN 41 AND 32768),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    expires_at timestamptz NOT NULL,
    FOREIGN KEY (run_id,plugin_id) REFERENCES plugin_pins ON DELETE CASCADE
);
CREATE INDEX mcp_context_run ON mcp_context(run_id,plugin_id);
CREATE INDEX mcp_context_recent ON mcp_context(kind,created_at DESC);
CREATE INDEX mcp_context_expiry ON mcp_context(expires_at);
-- Discard pre-login discovery, including in-flight observations on another worker.
ALTER TABLE plugin_installations ADD COLUMN discovery_since timestamptz NOT NULL DEFAULT '-infinity';
