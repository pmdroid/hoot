-- One write setting per channel: 'off', 'ask' (the requester confirms each
-- write) or 'allow' (writes run without asking). It replaces the exception
-- lists in channel_action_policy and the per-connection write switch in
-- native_mcp_channel_reads.writes. Both are left in place, unused, so that a
-- replica running the previous build keeps working during an update.
ALTER TABLE channel_settings ADD COLUMN writes text NOT NULL DEFAULT 'ask'
    CHECK (writes IN ('off','ask','allow'));
ALTER TABLE workspace ADD COLUMN new_channel_writes text NOT NULL DEFAULT 'ask'
    CHECK (new_channel_writes IN ('off','ask','allow'));

-- No channel starts on 'allow': that setting now also covers hosted MCP
-- tools and runs that have read something, which the earlier opt-in did not.
-- A channel whose shared connections could only read stays read-only.
UPDATE channel_settings c SET writes='off'
WHERE EXISTS(SELECT FROM native_mcp_channel_reads r
        WHERE (r.team_id,r.generation,r.channel)=(c.team_id,c.generation,c.channel))
  AND NOT EXISTS(SELECT FROM native_mcp_channel_reads r
        WHERE (r.team_id,r.generation,r.channel)=(c.team_id,c.generation,c.channel) AND r.writes)
  AND NOT EXISTS(SELECT FROM channel_grants g
        WHERE (g.team_id,g.generation,g.channel)=(c.team_id,c.generation,c.channel)
          AND g.operation='write' AND g.approved);

-- A connection's tool list is a saved copy that Hoot refreshes by itself.
-- Existing lists are due at once.
ALTER TABLE native_mcp_catalog_approvals
    ADD COLUMN checked_at timestamptz NOT NULL DEFAULT 'epoch';
ALTER TABLE native_mcp_catalog_approvals ALTER COLUMN checked_at SET DEFAULT now();
-- The saved list now holds every tool of the server, not a selection.
ALTER TABLE native_mcp_catalog_approvals
    DROP CONSTRAINT native_mcp_catalog_approvals_snapshot_check,
    ADD CONSTRAINT native_mcp_catalog_approvals_snapshot_check
        CHECK (octet_length(snapshot) BETWEEN 40 AND 2600000);

-- With writes off, no write grant of the channel counts as approved.
CREATE OR REPLACE VIEW channel_workspace AS
 SELECT w.team_id,w.generation,w.active AND c.active AS active,c.channel,c.scope_revision,
        w.model_revision,w.model,w.tools,w.org,w.project,w.project_id,w.environment,w.revision,
        w.linear_scope,w.linear_oauth,w.linear_writes,c.reply_mode,w.github_owner,w.datadog_site,c.pending_sources,
        COALESCE((SELECT jsonb_agg(jsonb_build_object(
                    'plugin', g.plugin_id, 'connection', g.connection_id,
                    'operation', g.operation, 'resource', g.resource,
                    'capabilities', to_jsonb(g.capabilities),
                    'revision', g.connection_revision, 'approved', g.approved AND (g.operation='read' OR c.writes<>'off'))
                    ORDER BY g.plugin_id, g.connection_id, g.operation)
                    FROM channel_grants g
                   WHERE g.team_id = c.team_id AND g.generation = c.generation
                     AND g.channel = c.channel AND g.scope_revision = c.scope_revision),
                 '[]'::jsonb) AS grants
 FROM workspace w JOIN channel_settings c USING(team_id,generation);

-- A server without any read tool can be shared too.
CREATE OR REPLACE FUNCTION hoot_native_mcp_live_read(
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
  AND a.oauth_actor IS NULL AND c.auth->>'kind' IN ('headers','none');
$live$;

CREATE OR REPLACE FUNCTION hoot_native_mcp_live_write(
    attempt uuid, claim uuid, expected_grant uuid, with_headers boolean
) RETURNS TABLE(
    grant_id uuid, approval_id uuid, connection_id uuid, revision bigint, endpoint text,
    credential_instance text, fingerprint text, read_count integer, key_id text, snapshot bytea,
    display_name text, auth jsonb, credential_key_id text, credential_nonce bytea, credential_ciphertext bytea
)
LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $live$
SELECT l.* FROM public.hoot_native_mcp_live_read(attempt,claim,'read',expected_grant,with_headers) l
JOIN public.native_mcp_channel_reads g ON g.id=l.grant_id
JOIN public.channel_settings c ON (c.team_id,c.generation,c.channel)=(g.team_id,g.generation,g.channel)
    AND c.writes<>'off';
$live$;
