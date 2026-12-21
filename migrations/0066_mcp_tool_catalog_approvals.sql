-- Each enabled shared connection has at most one approved, exact catalog selection.
CREATE TABLE mcp_tool_catalog_approvals (
    id uuid PRIMARY KEY,
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL CHECK (connection_id = 'shared'),
    install_revision bigint NOT NULL,
    bundle_digest text NOT NULL,
    setup_revision text NOT NULL,
    settings_revision bigint NOT NULL,
    credential_revision bigint NOT NULL,
    settings_instance text NOT NULL,
    credential_instance text NOT NULL CHECK (credential_instance ~ '^[0-9a-f]{64}$'),
    endpoint text NOT NULL CHECK (endpoint LIKE 'https://%' AND octet_length(endpoint) <= 2048),
    fingerprint text NOT NULL CHECK (fingerprint ~ '^[0-9a-f]{64}$'),
    tool_count integer NOT NULL CHECK (tool_count BETWEEN 1 AND 512),
    read_count integer NOT NULL CHECK (read_count BETWEEN 0 AND tool_count),
    key_id text NOT NULL,
    snapshot bytea NOT NULL CHECK (octet_length(snapshot) BETWEEN 1 AND 550000),
    actor text NOT NULL,
    approved_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE(team_id, generation, plugin_id, connection_id)
);

-- Late binding leaves registry rollback/rebuild possible. Losing any live
-- scope before a later lookup makes the old approval unavailable.
CREATE FUNCTION mcp_tool_catalog_approvals_current()
RETURNS SETOF mcp_tool_catalog_approvals
LANGUAGE sql STABLE SECURITY INVOKER AS $current$
SELECT a.*
FROM mcp_tool_catalog_approvals a
JOIN workspace w ON w.team_id=a.team_id AND w.generation=a.generation
JOIN plugin_installations i ON i.team_id=a.team_id AND i.plugin_id=a.plugin_id
    AND i.state='enabled' AND i.revision=a.install_revision AND i.digest=a.bundle_digest
JOIN plugin_settings s ON s.team_id=a.team_id AND s.plugin_id=a.plugin_id
    AND s.connection_id=a.connection_id AND s.revision=a.settings_revision
    AND s.schema_revision=a.setup_revision AND s.auth_choice=a.plugin_id
    AND extract(epoch FROM s.updated_at)::text=a.settings_instance
JOIN LATERAL (
    SELECT min(c.revision) AS revision,
        encode(sha256(convert_to(jsonb_agg(jsonb_build_array(c.field_name,c.key_id,encode(c.nonce,'hex'))
          ORDER BY c.field_name)::text,'UTF8')),'hex') AS instance
    FROM plugin_credentials c
    WHERE c.team_id=a.team_id AND c.plugin_id=a.plugin_id AND c.connection_id=a.connection_id
    HAVING min(c.revision)=max(c.revision)
) credential ON credential.revision=a.credential_revision AND credential.instance=a.credential_instance;
$current$;
