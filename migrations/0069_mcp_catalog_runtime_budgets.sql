-- Keep the 8-per-model-request BM25 budget separate from tool admission.
-- FK-side indexes keep opt-out/replacement cheap even with many historical turns.
CREATE INDEX mcp_catalog_run_reads_opt_in_idx ON mcp_catalog_run_reads(opt_in_id);
CREATE INDEX mcp_catalog_channel_reads_approval_idx ON mcp_catalog_channel_reads(approval_id);

-- Admin mutation stays invoker-only: the caller must already hold table
-- privileges and the application checks workspace/channel ownership.
CREATE FUNCTION hoot_enable_mcp_catalog(
    scope_team text, scope_generation bigint, scope_channel text,
    selected uuid, new_pin uuid, requested_by text
) RETURNS boolean
LANGUAGE plpgsql VOLATILE SECURITY INVOKER SET search_path=pg_catalog,public,pg_temp AS $enable$
DECLARE
    scope_revision_now bigint;
    enabled_tools bigint;
    enabled_connections bigint;
    enabled_bytes bigint;
BEGIN
    -- All enables for this scope serialize; a fresh read after acquiring the
    -- lock sees a concurrent winner. A scope change also takes this row lock.
    SELECT s.scope_revision INTO scope_revision_now
    FROM public.channel_settings s JOIN public.workspace w USING(team_id,generation)
    WHERE s.team_id=scope_team AND s.generation=scope_generation AND s.channel=scope_channel
      AND s.active AND w.active
    FOR NO KEY UPDATE OF s;
    IF NOT FOUND THEN RETURN false; END IF;

    DELETE FROM public.mcp_catalog_channel_reads o
    WHERE o.team_id=scope_team AND o.generation=scope_generation AND o.channel=scope_channel
      AND o.approval_id=selected AND o.scope_revision<>scope_revision_now;

    -- Count even if temporarily unavailable (e.g. a read grant can come
    -- back): the reservation lasts until disabled, replaced, or scope changes.
    SELECT coalesce(sum(a.read_count),0),count(*),coalesce(sum(octet_length(a.snapshot)),0)
    INTO enabled_tools,enabled_connections,enabled_bytes
    FROM public.mcp_catalog_channel_reads o
    JOIN public.mcp_tool_catalog_approvals a ON a.id=o.approval_id
    WHERE o.team_id=scope_team AND o.generation=scope_generation AND o.channel=scope_channel
      AND o.scope_revision=scope_revision_now;

    IF enabled_connections>=16 THEN RETURN false; END IF;

    INSERT INTO public.mcp_catalog_channel_reads
        (id,team_id,generation,channel,scope_revision,approval_id,actor)
    SELECT new_pin,scope_team,scope_generation,scope_channel,scope_revision_now,a.id,requested_by
    FROM public.mcp_tool_catalog_approvals_current() a
    WHERE a.team_id=scope_team AND a.generation=scope_generation AND a.id=selected
      AND a.read_count BETWEEN 1 AND (512-enabled_tools)
      AND octet_length(a.snapshot)<=2097152-enabled_bytes
      AND EXISTS(SELECT FROM public.channel_grants g
        WHERE g.team_id=scope_team AND g.generation=scope_generation AND g.channel=scope_channel
          AND g.scope_revision=scope_revision_now AND g.plugin_id=a.plugin_id
          AND g.connection_id='shared' AND g.operation='read' AND g.resource='{}'::jsonb
          AND g.connection_revision=a.credential_revision AND g.approved)
    ON CONFLICT(team_id,generation,channel,approval_id) DO NOTHING;
    RETURN FOUND;
END;
$enable$;

-- Full startup inventory is bounded to one over the connection budget so the
-- worker rejects an oversized inventory rather than silently hiding tools.
-- An individual recheck uses the existing (run_id,opt_in_id) primary key.
CREATE FUNCTION hoot_mcp_catalog_run_inventory(attempt uuid, claim uuid, phase text, selected uuid, include_snapshot boolean)
RETURNS TABLE(opt_in uuid, approval uuid, plugin text, connection text, fingerprint text,
    endpoint text, credential_revision bigint, read_count integer, snapshot_bytes integer, key_id text, snapshot bytea)
-- The earlier invoker-mode current-approval helper uses unqualified static
-- table names. Resolve those in public, never in the worker's search path.
LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,public,pg_temp AS $pins$
    SELECT o.id,a.id,a.plugin_id,a.connection_id,a.fingerprint,a.endpoint,a.credential_revision,a.read_count,octet_length(a.snapshot),
           CASE WHEN include_snapshot AND selected IS NOT NULL AND phase='read' THEN a.key_id END,
           CASE WHEN include_snapshot AND selected IS NOT NULL AND phase='read' THEN a.snapshot END
    FROM public.queue_runs r
    JOIN LATERAL (
        SELECT x.opt_in_id FROM public.mcp_catalog_run_reads x
        WHERE selected IS NULL AND x.run_id=r.id
        UNION ALL
        SELECT x.opt_in_id FROM public.mcp_catalog_run_reads x
        WHERE selected IS NOT NULL AND x.run_id=r.id AND x.opt_in_id=selected
    ) p ON true
    JOIN public.mcp_catalog_channel_reads o ON o.id=p.opt_in_id
        AND (o.team_id,o.generation,o.channel,o.scope_revision)
            =(r.team_id,r.generation,r.channel,r.scope_revision)
    JOIN public.mcp_tool_catalog_approvals_current() a ON a.id=o.approval_id
    JOIN public.channel_settings cs
        ON (cs.team_id,cs.generation,cs.channel,cs.scope_revision)
           =(r.team_id,r.generation,r.channel,r.scope_revision) AND cs.active
    JOIN public.workspace w ON (w.team_id,w.generation)=(r.team_id,r.generation) AND w.active
    WHERE r.id=attempt AND r.token=claim AND r.stage=phase
      AND r.lease_until>clock_timestamp() AND r.expires_at>clock_timestamp()
      AND EXISTS (SELECT FROM public.channel_grants g
          WHERE (g.team_id,g.generation,g.channel,g.scope_revision)
              =(r.team_id,r.generation,r.channel,r.scope_revision)
            AND g.approved AND g.plugin_id=a.plugin_id AND g.connection_id=a.connection_id
            AND g.operation='read' AND g.resource='{}'::jsonb
            AND g.connection_revision=a.credential_revision)
    ORDER BY a.plugin_id LIMIT 17;
$pins$;
