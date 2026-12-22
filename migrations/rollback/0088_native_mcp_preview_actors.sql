-- Rollback of 0088_native_mcp_preview_actors.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0088_native_mcp_preview_actors.sql
-- Data loss: the older schema holds one OAuth sign-in, one grant, one catalog
-- approval and one discovery result per connection. Pending sign-ins are
-- removed. Where a connection has grants, approvals or discovery results for
-- more than one person, all of them are removed for that connection, together
-- with the channel reads that depend on those approvals, so that nobody's
-- personal preview becomes the shared one. Connect and review again afterwards.
DELETE FROM native_mcp_oauth_pending;
DELETE FROM native_mcp_oauth_grants g WHERE EXISTS (
    SELECT FROM native_mcp_oauth_grants o
    WHERE (o.team_id,o.generation,o.connection_id)=(g.team_id,g.generation,g.connection_id)
      AND o.actor<>g.actor);
DELETE FROM native_mcp_catalog_approvals a WHERE EXISTS (
    SELECT FROM native_mcp_catalog_approvals o
    WHERE (o.team_id,o.generation,o.connection_id)=(a.team_id,a.generation,a.connection_id)
      AND o.id<>a.id);
DELETE FROM native_mcp_discovery_status d WHERE EXISTS (
    SELECT FROM native_mcp_discovery_status o
    WHERE (o.team_id,o.generation,o.connection_id)=(d.team_id,d.generation,d.connection_id)
      AND o.preview_actor<>d.preview_actor);

CREATE OR REPLACE VIEW native_mcp_catalog_current_approvals WITH (security_invoker=true) AS
SELECT a.id,a.team_id,a.generation,a.connection_id,a.revision,a.endpoint,a.credential_instance,
       a.fingerprint,a.tool_count,a.read_count,a.actor,a.key_id,a.snapshot,a.approved_at,c.oauth_actor
FROM native_mcp_catalog_approvals a
JOIN native_mcp_catalog_current_connections c
    ON (a.team_id,a.generation,a.connection_id,a.revision,a.endpoint,a.credential_instance)
       =(c.team_id,c.generation,c.id,c.revision,c.endpoint,c.credential_instance)
WHERE c.oauth_actor IS NULL OR c.oauth_actor=a.actor;

ALTER TABLE native_mcp_discovery_status DROP CONSTRAINT native_mcp_discovery_status_pkey,
    DROP COLUMN preview_actor,
    ADD PRIMARY KEY (team_id, generation, connection_id);
-- Dropping the column also drops its check and the unique constraint over it.
ALTER TABLE native_mcp_catalog_approvals DROP COLUMN preview_actor,
    ADD UNIQUE(team_id,generation,connection_id);
ALTER TABLE native_mcp_oauth_grants DROP CONSTRAINT native_mcp_oauth_grants_pkey,
    ADD PRIMARY KEY(team_id,generation,connection_id);
ALTER TABLE native_mcp_oauth_pending DROP CONSTRAINT native_mcp_oauth_pending_pkey,
    ADD PRIMARY KEY(team_id,generation,connection_id);
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 88;
    END IF;
END $$;
