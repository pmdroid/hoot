-- The fixed-channel Sentry lookup (sentry_issues) and the all-project
-- lookup (sentry_project_issues) bind one plugin operation behind distinct
-- tool gates. Grants of a channel fixed to one project and environment now
-- also carry the sentry_fixed capability, so a channel is offered exactly
-- one of the two lookups. The mapping is otherwise unchanged from 0016.
-- Approvals and pending sources carry over: the resync rebuilds only
-- legacy_v1 rows from the same workspace columns.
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
         CASE WHEN w.project_id = '*' THEN ARRAY['sentry','sentry_all'] ELSE ARRAY['sentry','sentry_fixed'] END,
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

-- A worker uses a pinned grant only while it equals a live one, so runs
-- admitted before this migration would otherwise be denied. Give their
-- pinned fixed-channel Sentry grants the same capability. Nothing widens:
-- sentry_fixed gates a lookup the sentry capability already allowed.
UPDATE queue_runs r SET grants = (
    SELECT jsonb_agg(CASE WHEN g ->> 'plugin' = 'sentry' AND g -> 'capabilities' = '["sentry"]'::jsonb
                          THEN jsonb_set(g, '{capabilities}', '["sentry","sentry_fixed"]'::jsonb)
                          ELSE g END ORDER BY i)
      FROM jsonb_array_elements(r.grants) WITH ORDINALITY AS e(g, i))
 WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(r.grants) AS e(g)
                WHERE g ->> 'plugin' = 'sentry' AND g -> 'capabilities' = '["sentry"]'::jsonb);
