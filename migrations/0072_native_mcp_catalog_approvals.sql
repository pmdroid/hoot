-- Inventory review is deliberately separate from channel grants and dispatch.
CREATE TABLE native_mcp_catalog_approvals (
    id uuid PRIMARY KEY,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    connection_id uuid NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    endpoint text NOT NULL CHECK (endpoint LIKE 'https://%' AND octet_length(endpoint) <= 2048),
    credential_instance text NOT NULL CHECK (credential_instance ~ '^[0-9a-f]{64}$'),
    fingerprint text NOT NULL CHECK (fingerprint ~ '^[0-9a-f]{64}$'),
    tool_count integer NOT NULL CHECK (tool_count BETWEEN 1 AND 512),
    read_count integer NOT NULL CHECK (read_count BETWEEN 0 AND tool_count),
    actor text NOT NULL,
    key_id text NOT NULL,
    snapshot bytea NOT NULL CHECK (octet_length(snapshot) BETWEEN 40 AND 550000),
    approved_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY(team_id,generation,connection_id) REFERENCES native_mcp_connections ON DELETE CASCADE,
    UNIQUE(team_id,generation,connection_id)
);

-- The instance commits to credential metadata, not to the credential. An
-- expired grant, changed revision/actor/resource, or new credential instance
-- cannot revive a prior approval. No client may invoke a tool from this view.
CREATE VIEW native_mcp_catalog_current_connections WITH (security_invoker=true) AS
SELECT c.team_id,c.generation,c.id,c.revision,c.endpoint,g.actor AS oauth_actor,
    encode(sha256(convert_to(CASE c.auth->>'kind'
        WHEN 'none' THEN jsonb_build_array('none')
        WHEN 'headers' THEN jsonb_build_array('headers',c.auth,c.key_id,encode(c.nonce,'hex'))
        WHEN 'oauth_app' THEN jsonb_build_array('oauth_app',g.app_id,g.app_revision,g.actor,g.key_id,encode(g.nonce,'hex'))
    END::text,'UTF8')),'hex') AS credential_instance
FROM native_mcp_connections c
JOIN workspace w USING(team_id,generation)
LEFT JOIN native_mcp_oauth_grants g
    ON (g.team_id,g.generation,g.connection_id,g.connection_revision)=(c.team_id,c.generation,c.id,c.revision)
    AND c.auth->>'kind'='oauth_app' AND c.auth->>'app_id'=g.app_id::text
    AND g.expires_at>clock_timestamp()
LEFT JOIN native_mcp_oauth_apps o
    ON (o.team_id,o.generation,o.id,o.revision,o.resource)=(g.team_id,g.generation,g.app_id,g.app_revision,c.endpoint)
-- Admin review is possible before activating a Slack channel, and while the
-- workspace is paused. Any later execution must check the active channel.
WHERE c.auth->>'kind' IN ('headers','none') OR o.id IS NOT NULL;

CREATE VIEW native_mcp_catalog_current_approvals WITH (security_invoker=true) AS
SELECT a.*, c.oauth_actor
FROM native_mcp_catalog_approvals a
JOIN native_mcp_catalog_current_connections c
    ON (a.team_id,a.generation,a.connection_id,a.revision,a.endpoint,a.credential_instance)
       =(c.team_id,c.generation,c.id,c.revision,c.endpoint,c.credential_instance)
WHERE c.oauth_actor IS NULL OR c.oauth_actor=a.actor;
