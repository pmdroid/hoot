-- Dashboard preview identity is personal. Keep the connection revision shared
-- for admin settings, and scope each pending attempt and token to its actor.
ALTER TABLE native_mcp_oauth_pending DROP CONSTRAINT native_mcp_oauth_pending_pkey,
    ADD PRIMARY KEY(team_id,generation,connection_id,actor);
ALTER TABLE native_mcp_oauth_grants DROP CONSTRAINT native_mcp_oauth_grants_pkey,
    ADD PRIMARY KEY(team_id,generation,connection_id,actor);

-- '' is the workspace-shared preview lane for keyless/header connections.
ALTER TABLE native_mcp_catalog_approvals ADD COLUMN preview_actor text NOT NULL DEFAULT ''
    CHECK (preview_actor='' OR preview_actor=actor);
UPDATE native_mcp_catalog_approvals a SET preview_actor=a.actor
FROM native_mcp_connections c
WHERE (c.team_id,c.generation,c.id)=(a.team_id,a.generation,a.connection_id)
  AND c.auth->>'kind'='oauth_app';
DO $migration$
DECLARE old_unique name;
BEGIN
    SELECT conname INTO STRICT old_unique FROM pg_constraint
    WHERE conrelid='native_mcp_catalog_approvals'::regclass AND contype='u'
      AND pg_get_constraintdef(oid)='UNIQUE (team_id, generation, connection_id)';
    EXECUTE format('ALTER TABLE native_mcp_catalog_approvals DROP CONSTRAINT %I',old_unique);
END;
$migration$;
ALTER TABLE native_mcp_catalog_approvals
    ADD UNIQUE(team_id,generation,connection_id,preview_actor);

ALTER TABLE native_mcp_discovery_status ADD COLUMN preview_actor text NOT NULL DEFAULT '';
UPDATE native_mcp_discovery_status d SET preview_actor=c.oauth_actor
FROM native_mcp_catalog_current_connections c
WHERE (c.team_id,c.generation,c.id,c.revision,c.endpoint,c.credential_instance)
    =(d.team_id,d.generation,d.connection_id,d.revision,d.endpoint,d.credential_instance)
  AND c.oauth_actor IS NOT NULL;
ALTER TABLE native_mcp_discovery_status DROP CONSTRAINT native_mcp_discovery_status_pkey,
    ADD PRIMARY KEY(team_id,generation,connection_id,preview_actor);

-- Preserve the old columns and grants. Channel execution still excludes OAuth.
CREATE OR REPLACE VIEW native_mcp_catalog_current_approvals WITH (security_invoker=true) AS
SELECT a.id,a.team_id,a.generation,a.connection_id,a.revision,a.endpoint,a.credential_instance,
       a.fingerprint,a.tool_count,a.read_count,a.actor,a.key_id,a.snapshot,a.approved_at,c.oauth_actor
FROM native_mcp_catalog_approvals a
JOIN native_mcp_catalog_current_connections c
    ON (a.team_id,a.generation,a.connection_id,a.revision,a.endpoint,a.credential_instance)
       =(c.team_id,c.generation,c.id,c.revision,c.endpoint,c.credential_instance)
WHERE a.preview_actor=COALESCE(c.oauth_actor,'');
