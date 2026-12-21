-- Only host-owned, stable tool hashes, never inputs, output, names or credentials.
ALTER TABLE public.native_mcp_delivery_reads
    ADD COLUMN tool_hashes text[] NOT NULL DEFAULT '{}',
    ADD CONSTRAINT native_mcp_tool_hashes_bounded CHECK (cardinality(tool_hashes) <= 3);

CREATE FUNCTION public.hoot_native_mcp_record_tool(attempt uuid, claim uuid, selected uuid, tool_hash text)
RETURNS boolean
LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $record$
WITH saved AS (
    UPDATE public.native_mcp_delivery_reads d SET tool_hashes=CASE
        WHEN $4 = ANY(d.tool_hashes) THEN d.tool_hashes
        ELSE (ARRAY[$4] || d.tool_hashes)[1:3] END
    FROM public.hoot_native_mcp_live_read($1,$2,'read',$3,false) p
    WHERE d.run_id=$1 AND d.grant_id=p.grant_id AND p.grant_id=$3
      AND $4 ~ '^[0-9a-f]{64}$'
    RETURNING 1
)
SELECT EXISTS(SELECT FROM saved);
$record$;

CREATE FUNCTION public.hoot_native_mcp_recent_tools(attempt uuid, claim uuid, selected uuid)
RETURNS text[]
LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $recent$
SELECT ARRAY(
    SELECT items.hash FROM (
        SELECT p.tool_hashes,r.reply_seq
        FROM public.queue_runs c
        JOIN public.queue_threads t USING(team_id,generation,channel,root,scope_revision)
        JOIN public.queue_runs r USING(team_id,generation,channel,root,scope_revision)
        JOIN public.native_mcp_delivery_reads p ON p.run_id=r.id AND p.grant_id=$3
        JOIN public.thread_turns h ON h.run_id=r.id AND (h.expires_at IS NULL OR h.expires_at>clock_timestamp())
        WHERE c.id=$1 AND c.token=$2 AND c.stage='read'
          AND c.admitted AND r.admitted AND r.stage='sent' AND r.handoff_evidence
          AND r.actor=c.actor AND r.grants IS NOT DISTINCT FROM c.grants
          AND (SELECT jsonb_object_agg(pins.plugin_id,pins.epoch) FROM public.plugin_pins pins WHERE pins.run_id=r.id)
            IS NOT DISTINCT FROM
              (SELECT jsonb_object_agg(pins.plugin_id,pins.epoch) FROM public.plugin_pins pins WHERE pins.run_id=c.id)
          AND (c.mention OR NOT t.muted)
          AND r.reply_seq<c.cutoff AND r.reply_seq>t.forgotten_through
          AND r.expires_at>clock_timestamp()
          AND r.proposal IS NULL AND r.edit_of IS NULL AND r.watch_parent IS NULL
          AND EXISTS(SELECT FROM public.hoot_native_mcp_live_read($1,$2,'read',$3,false))
        ORDER BY r.reply_seq DESC LIMIT 3
    ) prior CROSS JOIN LATERAL unnest(prior.tool_hashes) WITH ORDINALITY AS items(hash, ordinal)
    ORDER BY prior.reply_seq DESC, items.ordinal
    LIMIT 9
);
$recent$;

REVOKE EXECUTE ON FUNCTION public.hoot_native_mcp_record_tool(uuid,uuid,uuid,text) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION public.hoot_native_mcp_recent_tools(uuid,uuid,uuid) FROM PUBLIC;
