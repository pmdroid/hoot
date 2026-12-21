-- Native MCP inventory approval alone never enables a channel.
CREATE TABLE native_mcp_channel_reads (
    id uuid UNIQUE NOT NULL,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    scope_revision bigint NOT NULL,
    approval_id uuid NOT NULL REFERENCES native_mcp_catalog_approvals ON DELETE CASCADE,
    actor text NOT NULL,
    PRIMARY KEY(team_id,generation,channel),
    FOREIGN KEY(team_id,generation,channel) REFERENCES channel_settings ON DELETE CASCADE
);
CREATE INDEX native_mcp_channel_reads_approval ON native_mcp_channel_reads(approval_id);

CREATE TABLE native_mcp_run_reads (
    run_id uuid PRIMARY KEY REFERENCES queue_runs ON DELETE CASCADE,
    grant_id uuid NOT NULL REFERENCES native_mcp_channel_reads(id) ON DELETE CASCADE
);
CREATE INDEX native_mcp_run_reads_grant ON native_mcp_run_reads(grant_id);

-- Keep the fact of access even after grant/approval revocation, so queued
-- result delivery cannot silently proceed just because the live pin is gone.
CREATE TABLE native_mcp_delivery_reads (
    run_id uuid PRIMARY KEY REFERENCES queue_runs ON DELETE CASCADE,
    grant_id uuid NOT NULL
);

CREATE FUNCTION hoot_pin_native_mcp_reads() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $pin$
BEGIN
    INSERT INTO public.native_mcp_run_reads(run_id,grant_id)
    SELECT NEW.id,g.id FROM public.native_mcp_channel_reads g
    WHERE (g.team_id,g.generation,g.channel,g.scope_revision)
        =(NEW.team_id,NEW.generation,NEW.channel,NEW.scope_revision)
      AND NEW.tools AND NEW.stage='read';
    RETURN NEW;
END;
$pin$;
REVOKE ALL ON FUNCTION public.hoot_pin_native_mcp_reads() FROM PUBLIC;
CREATE TRIGGER hoot_pin_native_mcp_reads AFTER INSERT ON queue_runs
    FOR EACH ROW EXECUTE FUNCTION public.hoot_pin_native_mcp_reads();

-- Workers do not receive SELECT privileges on credential or approval tables.
-- Admission, a live lease, exact scopes and the current reviewed approval are
-- all required. The encrypted header bundle is returned only for explicit
-- reads of this precise grant, never on delivery or inventory scans.
CREATE FUNCTION hoot_native_mcp_live_read(
    attempt uuid, claim uuid, phase text, expected_grant uuid, with_headers boolean
) RETURNS TABLE(
    grant_id uuid, approval_id uuid, connection_id uuid, revision bigint, endpoint text,
    credential_instance text, fingerprint text, read_count integer, key_id text, snapshot bytea,
    display_name text, auth jsonb, credential_key_id text, credential_nonce bytea, credential_ciphertext bytea
)
LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $live$
SELECT g.id,a.id,a.connection_id,a.revision,a.endpoint,a.credential_instance,a.fingerprint,
       a.read_count,
       CASE WHEN phase='read' THEN a.key_id END,
       CASE WHEN phase='read' THEN a.snapshot END,
       c.display_name,c.auth,
       CASE WHEN phase='read' AND with_headers AND expected_grant=g.id THEN c.key_id END,
       CASE WHEN phase='read' AND with_headers AND expected_grant=g.id THEN c.nonce END,
       CASE WHEN phase='read' AND with_headers AND expected_grant=g.id THEN c.ciphertext END
FROM public.queue_runs r
JOIN public.native_mcp_run_reads p ON p.run_id=r.id
JOIN public.native_mcp_channel_reads g ON g.id=p.grant_id
    AND (g.team_id,g.generation,g.channel,g.scope_revision)
        =(r.team_id,r.generation,r.channel,r.scope_revision)
JOIN public.native_mcp_catalog_current_approvals a ON a.id=g.approval_id
    AND (a.team_id,a.generation)=(r.team_id,r.generation)
JOIN public.native_mcp_connections c ON (c.team_id,c.generation,c.id,c.revision,c.endpoint)
    =(a.team_id,a.generation,a.connection_id,a.revision,a.endpoint)
JOIN public.channel_settings cs ON (cs.team_id,cs.generation,cs.channel,cs.scope_revision)
    =(r.team_id,r.generation,r.channel,r.scope_revision) AND cs.active
JOIN public.workspace w ON (w.team_id,w.generation)=(r.team_id,r.generation) AND w.active
WHERE r.id=attempt AND r.token=claim AND r.stage=phase AND phase IN ('read','send')
  AND r.tools AND r.lease_until>clock_timestamp() AND r.expires_at>clock_timestamp()
  AND (expected_grant IS NULL OR expected_grant=g.id)
  AND a.oauth_actor IS NULL AND c.auth->>'kind' IN ('headers','none') AND a.read_count > 0;
$live$;

CREATE FUNCTION hoot_native_mcp_record_read(attempt uuid, claim uuid, selected uuid)
RETURNS boolean
LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $record$
WITH saved AS (
    INSERT INTO public.native_mcp_delivery_reads(run_id,grant_id)
    SELECT attempt,p.grant_id FROM public.hoot_native_mcp_live_read(attempt,claim,'read',selected,false) p
    WHERE p.grant_id=selected
    ON CONFLICT(run_id) DO UPDATE SET grant_id=excluded.grant_id RETURNING 1
)
SELECT EXISTS(SELECT FROM saved);
$record$;

CREATE FUNCTION hoot_native_mcp_delivery_read(attempt uuid, claim uuid)
RETURNS uuid[]
LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $receipt$
SELECT ARRAY(SELECT p.grant_id FROM public.native_mcp_delivery_reads p WHERE p.run_id=r.id)
FROM public.queue_runs r
WHERE r.id=attempt AND r.token=claim AND r.stage='send'
  AND r.lease_until>clock_timestamp() AND r.expires_at>clock_timestamp();
$receipt$;
