-- Admin-reviewed external skill bytes, scoped to one live installed connection.
CREATE TABLE mcp_skill_snapshots (
    id uuid PRIMARY KEY,
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    plugin_id text NOT NULL,
    install_revision bigint NOT NULL,
    bundle_digest text NOT NULL,
    setup_revision text NOT NULL,
    settings_revision bigint NOT NULL,
    credential_revision bigint NOT NULL,
    uri text NOT NULL CHECK (octet_length(uri) BETWEEN 1 AND 512),
    name text NOT NULL CHECK (octet_length(name) BETWEEN 1 AND 64),
    description text NOT NULL CHECK (octet_length(description) BETWEEN 1 AND 1024),
    sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    bytes integer NOT NULL CHECK (bytes BETWEEN 1 AND 32768),
    key_id text NOT NULL,
    markdown bytea CHECK (octet_length(markdown) BETWEEN 41 AND 32808),
    actor text NOT NULL,
    session_id text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL DEFAULT (now()+interval '10 minutes'),
    approved_at timestamptz,
    revoked_at timestamptz,
    read_tool text,
    tool_revision text,
    CHECK ((markdown IS NULL) = (revoked_at IS NOT NULL)),
    CHECK ((approved_at IS NULL AND read_tool IS NULL AND tool_revision IS NULL)
      OR (approved_at IS NOT NULL AND read_tool IS NOT NULL AND tool_revision IS NOT NULL))
);
CREATE INDEX mcp_skill_snapshots_team ON mcp_skill_snapshots(team_id, generation, plugin_id);
CREATE UNIQUE INDEX mcp_skill_snapshots_active_uri
ON mcp_skill_snapshots(team_id, generation, plugin_id, uri)
WHERE approved_at IS NOT NULL AND revoked_at IS NULL;

-- Late-bind registry relations so their downgrade/rebuild path can replace
-- them without dropping snapshot storage. Missing relations fail closed.
CREATE FUNCTION mcp_skill_snapshots_current()
RETURNS SETOF mcp_skill_snapshots
LANGUAGE sql STABLE SECURITY INVOKER AS $current$
SELECT p.*
FROM mcp_skill_snapshots p JOIN workspace w ON w.team_id=p.team_id AND w.generation=p.generation
JOIN plugin_installations i ON i.team_id=p.team_id AND i.plugin_id=p.plugin_id
  AND i.state='enabled' AND i.digest=p.bundle_digest AND i.revision=p.install_revision
JOIN plugin_settings s ON s.team_id=p.team_id AND s.plugin_id=p.plugin_id
  AND s.connection_id='shared' AND s.revision=p.settings_revision
  AND s.schema_revision=p.setup_revision AND s.auth_choice=p.plugin_id
WHERE p.revoked_at IS NULL
  AND EXISTS(SELECT FROM plugin_credentials c WHERE c.team_id=p.team_id
    AND c.plugin_id=p.plugin_id AND c.connection_id='shared')
  AND NOT EXISTS(SELECT FROM plugin_credentials c WHERE c.team_id=p.team_id
    AND c.plugin_id=p.plugin_id AND c.connection_id='shared' AND c.revision<>p.credential_revision);
$current$;
