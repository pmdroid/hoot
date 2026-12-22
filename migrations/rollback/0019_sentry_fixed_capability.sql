-- Manual rollback of 0019_sentry_fixed_capability.sql before redeploying a
-- build without it. sqlx ignores this directory. Run as the migration role
-- with every replica of the newer build stopped:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0019_sentry_fixed_capability.sql
-- Restores the 0016 mapping and rebuilds legacy_v1 rows without sentry_fixed.
CREATE OR REPLACE FUNCTION hoot_sync_legacy_grants(p_team text, p_generation bigint) RETURNS void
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


SELECT hoot_sync_legacy_grants(team_id, generation) FROM workspace;
-- Pinned grants of unfinished runs must match the restored live grants.
UPDATE queue_runs r SET grants = (
    SELECT jsonb_agg(CASE WHEN g ->> 'plugin' = 'sentry'
                               AND g -> 'capabilities' = '["sentry","sentry_fixed"]'::jsonb
                          THEN jsonb_set(g, '{capabilities}', '["sentry"]'::jsonb)
                          ELSE g END ORDER BY i)
      FROM jsonb_array_elements(r.grants) WITH ORDINALITY AS e(g, i))
 WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(r.grants) AS e(g)
                WHERE g ->> 'plugin' = 'sentry'
                  AND g -> 'capabilities' = '["sentry","sentry_fixed"]'::jsonb);
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 19;
    END IF;
END $$;
