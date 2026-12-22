-- Include enablement epochs so removing and reinstalling a plugin cannot
-- revive a snapshot, even if the channel settings look identical.
WITH thread_access AS (
SELECT w.team_id,w.generation,w.channel,w.scope_revision,
       jsonb_build_array(g.grants,g.epochs) AS access_scope
 FROM channel_workspace w CROSS JOIN LATERAL (
    SELECT coalesce(jsonb_agg(item ORDER BY n),'[]'::jsonb) AS grants,
           coalesce(jsonb_object_agg(i.plugin_id,i.epoch),'{}'::jsonb) AS epochs
      FROM jsonb_array_elements(w.grants) WITH ORDINALITY AS a(item,n)
      JOIN plugin_installations i ON i.team_id=w.team_id
        AND i.plugin_id=item->>'plugin' AND i.state='enabled'
     WHERE (item->>'approved')::boolean
 ) g
 WHERE w.active
),

authorized_thread_runs AS (
 SELECT r.*,a.access_scope FROM queue_runs r
 JOIN thread_access a USING(team_id,generation,channel,scope_revision)
 WHERE r.grants=a.access_scope->0 AND a.access_scope->1=(
    SELECT coalesce(jsonb_object_agg(p.plugin_id,p.epoch),'{}'::jsonb)
      FROM plugin_pins p WHERE p.run_id=r.id))
