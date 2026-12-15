-- Durable plugin connection grants. One row grants one operation class
-- (read or write) of one plugin connection to one channel scope, limited to
-- a resource scope the host compares exactly. Access checks, tool offers
-- and credential loads read only these rows, never provider columns, and a
-- new plugin needs no migration. New rows stay unapproved until an admin
-- approves them for the channel.
CREATE TABLE channel_grants (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    scope_revision bigint NOT NULL,
    plugin_id text NOT NULL CHECK (plugin_id ~ '^[a-z][a-z0-9_-]{0,63}$'),
    connection_id text NOT NULL CHECK (connection_id ~ '^[a-z][a-z0-9_-]{0,63}$'),
    operation text NOT NULL CHECK (operation IN ('read','write')),
    resource jsonb NOT NULL CHECK (jsonb_typeof(resource) = 'object'),
    capabilities text[] NOT NULL DEFAULT '{}',
    connection_revision bigint NOT NULL CHECK (connection_revision >= 0),
    approved boolean NOT NULL DEFAULT false,
    -- legacy_v1 rows mirror the pre-grant workspace columns (see below).
    origin text NOT NULL DEFAULT 'plugin' CHECK (origin IN ('legacy_v1','plugin')),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (team_id, generation, channel, plugin_id, connection_id, operation),
    FOREIGN KEY (team_id, generation, channel) REFERENCES channel_settings ON DELETE CASCADE
);

-- Versioned mapping for the four providers that predate grants. Settings
-- still write the legacy workspace columns until the settings API moves to
-- grants, and replicas running the previous build write them too. Deriving
-- legacy_v1 rows inside the writing transaction keeps every replica on the
-- same grants. Rows with origin 'plugin' are never touched here.
CREATE FUNCTION hoot_sync_legacy_grants(p_team text, p_generation bigint) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    -- Serialize with other settings writers, so a concurrent channel update
    -- recomputes from the committed workspace instead of an older snapshot.
    PERFORM 1 FROM workspace WHERE team_id = p_team AND generation = p_generation FOR UPDATE;
    DELETE FROM channel_grants
     WHERE team_id = p_team AND generation = p_generation AND origin = 'legacy_v1';
    INSERT INTO channel_grants (team_id, generation, channel, scope_revision, plugin_id,
        connection_id, operation, resource, capabilities, connection_revision, approved, origin)
    SELECT c.team_id, c.generation, c.channel, c.scope_revision, l.plugin_id, 'shared',
           l.operation, l.resource, l.capabilities, l.revision,
           NOT (l.plugin_id = ANY (c.pending_sources)), 'legacy_v1'
      FROM channel_settings c
      JOIN workspace w ON w.team_id = c.team_id AND w.generation = c.generation
     CROSS JOIN LATERAL (VALUES
        ('sentry', 'read',
         jsonb_build_object('org', w.org, 'project', w.project,
                            'project_id', w.project_id, 'environment', w.environment),
         CASE WHEN w.project_id = '*' THEN ARRAY['sentry','sentry_all'] ELSE ARRAY['sentry'] END,
         w.sentry_key_revision, w.project_id <> ''),
        ('linear', 'read', jsonb_build_object('scope', w.linear_scope),
         ARRAY['linear'], w.linear_key_revision, w.linear_scope <> ''),
        ('linear', 'write', jsonb_build_object('scope', w.linear_scope),
         ARRAY['linear','writer'], w.linear_key_revision, w.linear_scope <> '' AND w.linear_writes),
        ('github', 'read', jsonb_build_object('owner', w.github_owner),
         ARRAY['github'], w.github_key_revision, w.github_owner <> ''),
        ('datadog', 'read', jsonb_build_object('site', w.datadog_site),
         ARRAY['datadog'], w.datadog_key_revision, w.datadog_site <> '')
     ) AS l(plugin_id, operation, resource, capabilities, revision, present)
     WHERE c.team_id = p_team AND c.generation = p_generation AND l.present;
END
$$;

CREATE FUNCTION hoot_legacy_grants_trigger() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM hoot_sync_legacy_grants(NEW.team_id, NEW.generation);
    RETURN NULL;
END
$$;

CREATE TRIGGER workspace_legacy_grants AFTER INSERT OR UPDATE ON workspace
    FOR EACH ROW EXECUTE FUNCTION hoot_legacy_grants_trigger();
CREATE TRIGGER channel_settings_legacy_grants AFTER INSERT OR UPDATE ON channel_settings
    FOR EACH ROW EXECUTE FUNCTION hoot_legacy_grants_trigger();

-- Backfill. Existing approvals carry over exactly. Pending sources stay
-- pending, and nothing is approved that the channel did not already have.
SELECT hoot_sync_legacy_grants(team_id, generation) FROM workspace;

-- Remove the fixed provider lists. Plugin IDs are validated by format only.
ALTER TABLE workspace DROP CONSTRAINT workspace_pending_sources_check;
ALTER TABLE channel_settings DROP CONSTRAINT channel_settings_pending_sources_check;
ALTER TABLE connection_credentials DROP CONSTRAINT connection_credentials_provider_check,
    ADD CONSTRAINT connection_credentials_provider_check
        CHECK (provider ~ '^[a-z][a-z0-9_-]{0,63}$');

-- The live grants of each channel scope, appended so that `SELECT *` in a
-- replica running the previous build still decodes.
CREATE OR REPLACE VIEW channel_workspace AS
 SELECT w.team_id,w.generation,w.active AND c.active AS active,c.channel,c.scope_revision,
        w.model_revision,w.model,w.tools,w.org,w.project,w.project_id,w.environment,w.revision,
        w.linear_scope,w.linear_oauth,w.linear_writes,c.reply_mode,w.github_owner,w.datadog_site,c.pending_sources,
        COALESCE((SELECT jsonb_agg(jsonb_build_object(
                    'plugin', g.plugin_id, 'connection', g.connection_id,
                    'operation', g.operation, 'resource', g.resource,
                    'capabilities', to_jsonb(g.capabilities),
                    'revision', g.connection_revision, 'approved', g.approved)
                    ORDER BY g.plugin_id, g.connection_id, g.operation)
                    FROM channel_grants g
                   WHERE g.team_id = c.team_id AND g.generation = c.generation
                     AND g.channel = c.channel AND g.scope_revision = c.scope_revision),
                 '[]'::jsonb) AS grants
 FROM workspace w JOIN channel_settings c USING(team_id,generation);

-- Each run keeps the approved grants it was admitted with. A worker may use
-- only grants that are still live and unchanged, so a widened or revoked
-- grant never reaches a stale job. The trigger also covers inserts from a
-- replica running the previous build.
ALTER TABLE queue_runs ADD COLUMN grants jsonb;

CREATE FUNCTION hoot_run_grants() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.grants IS NULL THEN
        SELECT COALESCE(jsonb_agg(g.item) FILTER (WHERE (g.item ->> 'approved')::boolean), '[]'::jsonb)
          INTO NEW.grants
          FROM channel_workspace w, jsonb_array_elements(w.grants) AS g(item)
         WHERE w.team_id = NEW.team_id AND w.generation = NEW.generation
           AND w.channel = NEW.channel AND w.scope_revision = NEW.scope_revision;
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER queue_runs_grants BEFORE INSERT ON queue_runs
    FOR EACH ROW EXECUTE FUNCTION hoot_run_grants();

-- Unfinished runs adopt the grants of their own scope. A run whose scope is
-- gone gets none and is denied.
UPDATE queue_runs r SET grants = COALESCE((
    SELECT jsonb_agg(g.item) FILTER (WHERE (g.item ->> 'approved')::boolean)
      FROM channel_workspace w, jsonb_array_elements(w.grants) AS g(item)
     WHERE (w.team_id, w.generation, w.channel, w.scope_revision)
         = (r.team_id, r.generation, r.channel, r.scope_revision)), '[]'::jsonb)
 WHERE r.grants IS NULL;

-- Access decisions name the plugin connection and grant they relied on.
ALTER TABLE audit_log
    ADD COLUMN plugin_id text,
    ADD COLUMN connection_id text,
    ADD COLUMN grant_revision bigint;
