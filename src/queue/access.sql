-- Include enablement epochs so removing and reinstalling a plugin cannot
-- revive a snapshot, even if the channel settings look identical.
WITH thread_access AS (
SELECT w.team_id,w.generation,w.channel,w.scope_revision,
       jsonb_build_array(jsonb_agg(g.item ORDER BY g.n),
                         jsonb_object_agg(i.plugin_id,i.epoch)) AS access_scope
 FROM channel_workspace w CROSS JOIN LATERAL
      jsonb_array_elements(w.grants) WITH ORDINALITY AS g(item,n)
 JOIN plugin_installations i ON i.team_id=w.team_id
      AND i.plugin_id=g.item->>'plugin' AND i.state='enabled'
 WHERE w.active AND (g.item->>'approved')::boolean
 GROUP BY w.team_id,w.generation,w.channel,w.scope_revision
),

authorized_thread_runs AS (
 SELECT r.*,a.access_scope FROM queue_runs r
 JOIN thread_access a USING(team_id,generation,channel,scope_revision)
 WHERE r.grants=a.access_scope->0 AND a.access_scope->1=(
    SELECT jsonb_object_agg(p.plugin_id,p.epoch) FROM plugin_pins p WHERE p.run_id=r.id))
