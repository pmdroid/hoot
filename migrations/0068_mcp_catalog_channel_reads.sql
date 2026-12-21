-- Independent opt-in: a normal read grant does not expose a tool catalog.
CREATE TABLE mcp_catalog_channel_reads (
    id uuid PRIMARY KEY,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    scope_revision bigint NOT NULL,
    approval_id uuid NOT NULL REFERENCES mcp_tool_catalog_approvals ON DELETE CASCADE,
    actor text NOT NULL,
    UNIQUE(team_id,generation,channel,approval_id),
    FOREIGN KEY(team_id,generation,channel) REFERENCES channel_settings ON DELETE CASCADE
);

-- No backfill: turns admitted before the opt-in cannot acquire it later.
CREATE TABLE mcp_catalog_run_reads (
    run_id uuid NOT NULL REFERENCES queue_runs ON DELETE CASCADE,
    opt_in_id uuid NOT NULL REFERENCES mcp_catalog_channel_reads ON DELETE CASCADE,
    PRIMARY KEY(run_id,opt_in_id)
);
CREATE FUNCTION hoot_pin_mcp_catalog_reads() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    INSERT INTO public.mcp_catalog_run_reads(run_id,opt_in_id)
    SELECT NEW.id,o.id FROM public.mcp_catalog_channel_reads o
    WHERE o.team_id=NEW.team_id AND o.generation=NEW.generation
      AND o.channel=NEW.channel AND o.scope_revision=NEW.scope_revision;
    RETURN NEW;
END
$$;
REVOKE ALL ON FUNCTION public.hoot_pin_mcp_catalog_reads() FROM PUBLIC;
CREATE TRIGGER pin_mcp_catalog_reads AFTER INSERT ON queue_runs
    FOR EACH ROW EXECUTE FUNCTION hoot_pin_mcp_catalog_reads();

-- Keep receipts even when opt-in rows are revoked. Pending delivery can
-- then distinguish no catalog read from a revoked catalog dependency.
CREATE TABLE mcp_catalog_delivery_reads (
    run_id uuid NOT NULL REFERENCES queue_runs ON DELETE CASCADE,
    opt_in_id uuid NOT NULL,
    PRIMARY KEY(run_id,opt_in_id)
);


-- The restricted worker has no direct access to catalog tables. The queue
-- already gives it access to the active attempt's token. Expose only its
-- current pins or one selected encrypted snapshot, not admin operations.
CREATE FUNCTION hoot_mcp_catalog_run_pins(attempt uuid, claim uuid, phase text, selected uuid)
RETURNS TABLE(opt_in uuid, approval uuid, plugin text, connection text, fingerprint text,
    endpoint text, credential_revision bigint, key_id text, snapshot bytea)
-- The earlier invoker-mode current-approval helper uses unqualified static
-- table names. Resolve those in public, never in the worker's search path.
LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,public,pg_temp AS $pins$
    SELECT o.id,a.id,a.plugin_id,a.connection_id,a.fingerprint,a.endpoint,a.credential_revision,
           CASE WHEN selected IS NOT NULL AND phase='read' THEN a.key_id END,
           CASE WHEN selected IS NOT NULL AND phase='read' THEN a.snapshot END
    FROM public.queue_runs r
    JOIN public.mcp_catalog_run_reads p ON p.run_id=r.id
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
      AND (selected IS NULL OR p.opt_in_id=selected)
      AND EXISTS (SELECT FROM public.channel_grants g
          WHERE (g.team_id,g.generation,g.channel,g.scope_revision)
              =(r.team_id,r.generation,r.channel,r.scope_revision)
            AND g.approved AND g.plugin_id=a.plugin_id AND g.connection_id=a.connection_id
            AND g.operation='read' AND g.resource='{}'::jsonb
            AND g.connection_revision=a.credential_revision)
    ORDER BY a.plugin_id LIMIT 33;
$pins$;

CREATE FUNCTION hoot_record_mcp_catalog_read(attempt uuid, claim uuid, selected uuid)
RETURNS boolean
LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $record$
    WITH saved AS (
        INSERT INTO public.mcp_catalog_delivery_reads(run_id,opt_in_id)
        SELECT attempt,p.opt_in FROM public.hoot_mcp_catalog_run_pins(attempt,claim,'read',selected) p
        WHERE p.opt_in=selected
        ON CONFLICT(run_id,opt_in_id) DO UPDATE SET opt_in_id=excluded.opt_in_id
        RETURNING 1
    )
    SELECT EXISTS(SELECT FROM saved);
$record$;

-- Null indicates a stale/mismatched lease, not an empty valid receipt set.
CREATE FUNCTION hoot_mcp_catalog_delivery_reads(attempt uuid, claim uuid, phase text)
RETURNS uuid[]
LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $used$
    SELECT ARRAY(SELECT d.opt_in_id FROM public.mcp_catalog_delivery_reads d WHERE d.run_id=r.id)
    FROM public.queue_runs r
    WHERE r.id=attempt AND r.token=claim AND r.stage=phase
      AND r.lease_until>clock_timestamp() AND r.expires_at>clock_timestamp();
$used$;
