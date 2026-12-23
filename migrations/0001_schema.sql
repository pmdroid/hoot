-- Hoot's whole schema. Later migrations change it from here.
-- Functions come first, so their bodies are checked when they first run.
SET check_function_bodies = false;

CREATE FUNCTION public.clear_mcp_pause() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
  NEW.mcp_ticket := NULL;
  NEW.mcp_sealed := NULL;
  NEW.mcp_until := NULL;
  NEW.mcp_choice := NULL;
  NEW.mcp_options := NULL;
  NEW.mcp_selected := NULL;
  NEW.mcp_message_ts := NULL;
  NEW.mcp_delivery_channel := NULL;
  RETURN NEW;
END $$;

CREATE FUNCTION public.drop_stale_native_mcp_connections() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $$
BEGIN
    DELETE FROM public.native_mcp_connections
    WHERE team_id=NEW.team_id AND generation<>NEW.generation;
    RETURN NEW;
END;
$$;

CREATE FUNCTION public.drop_stale_native_mcp_oauth_apps() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $$
BEGIN
    DELETE FROM public.native_mcp_oauth_apps
    WHERE team_id=NEW.team_id AND generation<>NEW.generation;
    RETURN NEW;
END;
$$;

CREATE FUNCTION public.hoot_archive_source_digest(publisher text, digest text, evidence jsonb) RETURNS text
    LANGUAGE sql IMMUTABLE
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $_$
    SELECT CASE
        WHEN publisher='Local archive'
          AND evidence=jsonb_build_object('templateDigest', evidence->>'templateDigest')
          AND evidence->>'templateDigest' ~ '^[0-9a-f]{64}$'
        THEN evidence->>'templateDigest'
        ELSE digest
    END
$_$;

CREATE FUNCTION public.hoot_bound_run() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    NEW.expires_at := least(NEW.expires_at, NEW.received_at + interval '24 hours');
    RETURN NEW;
END $$;

CREATE FUNCTION public.hoot_configured_mcp_origins(target_team text, target_generation bigint) RETURNS TABLE(origin text)
    LANGUAGE sql STABLE SECURITY DEFINER
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $_$
    SELECT DISTINCT 'https://' || split_part(c.endpoint, '/', 3)
    FROM public.native_mcp_connections c
    JOIN public.workspace w USING (team_id, generation)
    WHERE c.team_id = target_team AND c.generation = target_generation AND w.active
      AND c.endpoint LIKE 'https://%'
      AND split_part(c.endpoint, '/', 3) ~ '^[a-z0-9][a-z0-9.-]*[a-z0-9]$'
$_$;

CREATE FUNCTION public.hoot_expire_audit_log(keep_days integer, batch integer) RETURNS bigint
    LANGUAGE sql SECURITY DEFINER
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $_$
-- Identifiers follow insertion order, so the oldest rows are the lowest ones.
-- The primary key finds them, and then deletes them, without a scan of the
-- table or an index on the timestamp.
WITH expired AS (
    DELETE FROM public.audit_log WHERE id = ANY(ARRAY(
        SELECT oldest.id FROM (
            SELECT id,created_at FROM public.audit_log
            ORDER BY id LIMIT LEAST(GREATEST($2,1),10000)
        ) oldest
        WHERE oldest.created_at < now() - make_interval(days => GREATEST($1,30))
    ))
    RETURNING 1
)
SELECT count(*) FROM expired;
$_$;

CREATE FUNCTION public.hoot_fence_summary() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF NEW.history_version <> OLD.history_version AND NEW.checkpoint IS NULL THEN
        NEW.evidence_epoch := gen_random_uuid();
        NEW.summary_token := NULL;
        NEW.summary_until := NULL;
        NEW.summary_attempt := 0;
    END IF;
    RETURN NEW;
END $$;

CREATE FUNCTION public.hoot_immutable_plugin() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    RAISE EXCEPTION 'immutable plugin record';
END $$;

CREATE FUNCTION public.hoot_invalidate_history() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    UPDATE queue_threads SET history_version=gen_random_uuid(), checkpoint=NULL,
        checkpoint_format=NULL, checkpoint_seq=NULL, checkpoint_scope=NULL, checkpoint_until=NULL
    WHERE (team_id,generation,channel,root,scope_revision)=
          (OLD.team_id,OLD.generation,OLD.channel,OLD.root,OLD.scope_revision);
    RETURN OLD;
END $$;

CREATE FUNCTION public.hoot_legacy_grants_trigger() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    PERFORM hoot_sync_legacy_grants(NEW.team_id, NEW.generation);
    RETURN NULL;
END
$$;

CREATE FUNCTION public.hoot_native_mcp_delivery_read(attempt uuid, claim uuid) RETURNS uuid[]
    LANGUAGE sql SECURITY DEFINER
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $$
SELECT ARRAY(SELECT p.grant_id FROM public.native_mcp_delivery_reads p WHERE p.run_id=r.id)
FROM public.queue_runs r
WHERE r.id=attempt AND r.token=claim AND r.stage='send'
  AND r.lease_until>clock_timestamp() AND r.expires_at>clock_timestamp();
$$;

CREATE FUNCTION public.hoot_native_mcp_live_read(attempt uuid, claim uuid, phase text, expected_grant uuid, with_headers boolean) RETURNS TABLE(grant_id uuid, approval_id uuid, connection_id uuid, revision bigint, endpoint text, credential_instance text, fingerprint text, read_count integer, key_id text, snapshot bytea, display_name text, auth jsonb, credential_key_id text, credential_nonce bytea, credential_ciphertext bytea)
    LANGUAGE sql SECURITY DEFINER
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $$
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
$$;

CREATE FUNCTION public.hoot_native_mcp_live_write(attempt uuid, claim uuid, expected_grant uuid, with_headers boolean) RETURNS TABLE(grant_id uuid, approval_id uuid, connection_id uuid, revision bigint, endpoint text, credential_instance text, fingerprint text, read_count integer, key_id text, snapshot bytea, display_name text, auth jsonb, credential_key_id text, credential_nonce bytea, credential_ciphertext bytea)
    LANGUAGE sql SECURITY DEFINER
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $$
SELECT l.* FROM public.hoot_native_mcp_live_read(attempt,claim,'read',expected_grant,with_headers) l
JOIN public.native_mcp_channel_reads g ON g.id=l.grant_id
JOIN public.channel_settings c ON (c.team_id,c.generation,c.channel)=(g.team_id,g.generation,g.channel)
    AND c.writes<>'off';
$$;

CREATE FUNCTION public.hoot_native_mcp_recent_tools(attempt uuid, claim uuid, selected uuid) RETURNS text[]
    LANGUAGE sql SECURITY DEFINER
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $_$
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
$_$;

CREATE FUNCTION public.hoot_native_mcp_record_read(attempt uuid, claim uuid, selected uuid) RETURNS boolean
    LANGUAGE sql SECURITY DEFINER
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $$
WITH saved AS (
    INSERT INTO public.native_mcp_delivery_reads(run_id,grant_id)
    SELECT attempt,p.grant_id FROM public.hoot_native_mcp_live_read(attempt,claim,'read',selected,false) p
    WHERE p.grant_id=selected
    ON CONFLICT(run_id,grant_id) DO UPDATE SET grant_id=excluded.grant_id RETURNING 1
)
SELECT EXISTS(SELECT FROM saved);
$$;

CREATE FUNCTION public.hoot_native_mcp_record_tool(attempt uuid, claim uuid, selected uuid, tool_hash text) RETURNS boolean
    LANGUAGE sql SECURITY DEFINER
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $_$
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
$_$;

CREATE FUNCTION public.hoot_pin_native_mcp_reads() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $$
BEGIN
    INSERT INTO public.native_mcp_run_reads(run_id,grant_id)
    SELECT NEW.id,g.id FROM public.native_mcp_channel_reads g
    WHERE (g.team_id,g.generation,g.channel,g.scope_revision)
        =(NEW.team_id,NEW.generation,NEW.channel,NEW.scope_revision)
      AND NEW.tools AND NEW.stage='read';
    RETURN NEW;
END;
$$;

CREATE FUNCTION public.hoot_pin_plugin_release_source() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $$
BEGIN
    -- The dashboard stores host-generated binding evidence first; the
    -- provenance FK is deferred. CLI/plain archives have no template proof.
    NEW.release_source_digest := public.hoot_archive_source_digest(
        NEW.publisher,NEW.digest,
        (SELECT p.evidence FROM public.plugin_provenance p
         WHERE (p.team_id,p.plugin_id,p.digest)=(NEW.team_id,NEW.plugin_id,NEW.digest))
    );
    INSERT INTO public.plugin_release_sources(team_id,plugin_id,release,publisher,source_digest)
    VALUES (NEW.team_id,NEW.plugin_id,NEW.release,NEW.publisher,NEW.release_source_digest)
    ON CONFLICT (team_id,plugin_id,release) DO NOTHING;
    IF NOT EXISTS (
        SELECT FROM public.plugin_release_sources r
        WHERE (r.team_id,r.plugin_id,r.release,r.publisher,r.source_digest)
            = (NEW.team_id,NEW.plugin_id,NEW.release,NEW.publisher,NEW.release_source_digest)
    ) THEN
        RAISE unique_violation USING
            MESSAGE='immutable plugin release source',
            CONSTRAINT='plugin_release_source_immutable';
    END IF;
    RETURN NEW;
END
$$;

CREATE FUNCTION public.hoot_pin_plugins() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF NEW.watch_parent IS NULL THEN
        INSERT INTO plugin_pins
        SELECT NEW.id,team_id,plugin_id,digest,epoch,revision FROM plugin_installations
        WHERE team_id=NEW.team_id AND state='enabled'
          AND NEW.grants @> jsonb_build_array(jsonb_build_object('plugin',plugin_id));
    ELSE
        INSERT INTO plugin_pins
        SELECT NEW.id,team_id,plugin_id,digest,epoch,revision FROM plugin_pins
        WHERE run_id=NEW.watch_parent AND team_id=NEW.team_id;
    END IF;
    RETURN NEW;
END $$;

CREATE FUNCTION public.hoot_queue_notify() RETURNS trigger
    LANGUAGE plpgsql
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $$
BEGIN
    PERFORM pg_notify('hoot_queue', NEW.team_id || ':' || NEW.generation::text);
    RETURN NULL;
END
$$;

CREATE FUNCTION public.hoot_restrict_turn() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    DELETE FROM thread_turns WHERE run_id=NEW.id;
    RETURN NEW;
END $$;

CREATE FUNCTION public.hoot_run_grants() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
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

CREATE FUNCTION public.hoot_sync_legacy_grants(p_team text, p_generation bigint) RETURNS void
    LANGUAGE plpgsql
    AS $$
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
         ARRAY['linear','writer'], w.linear_key_revision, w.linear_scope <> '' AND w.linear_writes)
     ) AS l(plugin_id, operation, resource, capabilities, revision, present)
     WHERE c.team_id = p_team AND c.generation = p_generation AND l.present;
END
$$;

CREATE TABLE public.mcp_skill_snapshots (
    id uuid NOT NULL,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    plugin_id text NOT NULL,
    install_revision bigint NOT NULL,
    bundle_digest text NOT NULL,
    setup_revision text NOT NULL,
    settings_revision bigint NOT NULL,
    credential_revision bigint NOT NULL,
    uri text NOT NULL,
    name text NOT NULL,
    description text NOT NULL,
    sha256 text NOT NULL,
    bytes integer NOT NULL,
    key_id text NOT NULL,
    markdown bytea,
    actor text NOT NULL,
    session_id text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone DEFAULT (now() + '00:10:00'::interval) NOT NULL,
    approved_at timestamp with time zone,
    revoked_at timestamp with time zone,
    read_tool text,
    tool_revision text,
    CONSTRAINT mcp_skill_snapshots_bytes_check CHECK (((bytes >= 1) AND (bytes <= 32768))),
    CONSTRAINT mcp_skill_snapshots_check CHECK (((markdown IS NULL) = (revoked_at IS NOT NULL))),
    CONSTRAINT mcp_skill_snapshots_check1 CHECK ((((approved_at IS NULL) AND (read_tool IS NULL) AND (tool_revision IS NULL)) OR ((approved_at IS NOT NULL) AND (read_tool IS NOT NULL) AND (tool_revision IS NOT NULL)))),
    CONSTRAINT mcp_skill_snapshots_description_check CHECK (((octet_length(description) >= 1) AND (octet_length(description) <= 1024))),
    CONSTRAINT mcp_skill_snapshots_markdown_check CHECK (((octet_length(markdown) >= 41) AND (octet_length(markdown) <= 32808))),
    CONSTRAINT mcp_skill_snapshots_name_check CHECK (((octet_length(name) >= 1) AND (octet_length(name) <= 64))),
    CONSTRAINT mcp_skill_snapshots_sha256_check CHECK ((sha256 ~ '^[0-9a-f]{64}$'::text)),
    CONSTRAINT mcp_skill_snapshots_uri_check CHECK (((octet_length(uri) >= 1) AND (octet_length(uri) <= 512)))
);

CREATE FUNCTION public.mcp_skill_snapshots_current() RETURNS SETOF public.mcp_skill_snapshots
    LANGUAGE sql STABLE
    AS $$
SELECT p.*
FROM mcp_skill_snapshots p JOIN workspace w ON w.team_id=p.team_id AND w.generation=p.generation
JOIN plugin_installations i ON i.team_id=p.team_id AND i.plugin_id=p.plugin_id
  AND i.state='enabled' AND i.digest=p.bundle_digest AND i.revision=p.install_revision
JOIN plugin_settings s ON s.team_id=p.team_id AND s.plugin_id=p.plugin_id
  AND s.connection_id='shared' AND s.revision=p.settings_revision
  AND s.schema_revision=p.setup_revision AND s.auth_choice=p.plugin_id
WHERE p.revoked_at IS NULL
  AND EXISTS(SELECT FROM plugin_credentials c WHERE c.team_id=p.team_id
    AND c.plugin_id=p.plugin_id AND c.connection_id='shared')
  AND NOT EXISTS(SELECT FROM plugin_credentials c WHERE c.team_id=p.team_id
    AND c.plugin_id=p.plugin_id AND c.connection_id='shared' AND c.revision<>p.credential_revision);
$$;

CREATE TABLE public.mcp_tool_catalog_approvals (
    id uuid NOT NULL,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    install_revision bigint NOT NULL,
    bundle_digest text NOT NULL,
    setup_revision text NOT NULL,
    settings_revision bigint NOT NULL,
    credential_revision bigint NOT NULL,
    settings_instance text NOT NULL,
    credential_instance text NOT NULL,
    endpoint text NOT NULL,
    fingerprint text NOT NULL,
    tool_count integer NOT NULL,
    read_count integer NOT NULL,
    key_id text NOT NULL,
    snapshot bytea NOT NULL,
    actor text NOT NULL,
    approved_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT mcp_tool_catalog_approvals_check CHECK (((read_count >= 0) AND (read_count <= tool_count))),
    CONSTRAINT mcp_tool_catalog_approvals_connection_id_check CHECK ((connection_id = 'shared'::text)),
    CONSTRAINT mcp_tool_catalog_approvals_credential_instance_check CHECK ((credential_instance ~ '^[0-9a-f]{64}$'::text)),
    CONSTRAINT mcp_tool_catalog_approvals_endpoint_check CHECK (((endpoint ~~ 'https://%'::text) AND (octet_length(endpoint) <= 2048))),
    CONSTRAINT mcp_tool_catalog_approvals_fingerprint_check CHECK ((fingerprint ~ '^[0-9a-f]{64}$'::text)),
    CONSTRAINT mcp_tool_catalog_approvals_snapshot_check CHECK (((octet_length(snapshot) >= 1) AND (octet_length(snapshot) <= 550000))),
    CONSTRAINT mcp_tool_catalog_approvals_tool_count_check CHECK (((tool_count >= 1) AND (tool_count <= 512)))
);

CREATE FUNCTION public.mcp_tool_catalog_approvals_current() RETURNS SETOF public.mcp_tool_catalog_approvals
    LANGUAGE sql STABLE
    AS $$
SELECT a.*
FROM mcp_tool_catalog_approvals a
JOIN workspace w ON w.team_id=a.team_id AND w.generation=a.generation
JOIN plugin_installations i ON i.team_id=a.team_id AND i.plugin_id=a.plugin_id
    AND i.state='enabled' AND i.revision=a.install_revision AND i.digest=a.bundle_digest
JOIN plugin_settings s ON s.team_id=a.team_id AND s.plugin_id=a.plugin_id
    AND s.connection_id=a.connection_id AND s.revision=a.settings_revision
    AND s.schema_revision=a.setup_revision AND s.auth_choice=a.plugin_id
    AND extract(epoch FROM s.updated_at)::text=a.settings_instance
JOIN LATERAL (
    SELECT min(c.revision) AS revision,
        encode(sha256(convert_to(jsonb_agg(jsonb_build_array(c.field_name,c.key_id,encode(c.nonce,'hex'))
          ORDER BY c.field_name)::text,'UTF8')),'hex') AS instance
    FROM plugin_credentials c
    WHERE c.team_id=a.team_id AND c.plugin_id=a.plugin_id AND c.connection_id=a.connection_id
    HAVING min(c.revision)=max(c.revision)
) credential ON credential.revision=a.credential_revision AND credential.instance=a.credential_instance;
$$;

CREATE TABLE public.audit_log (
    id bigint NOT NULL,
    team_id text NOT NULL,
    actor text NOT NULL,
    action text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    run_id uuid,
    scope_revision bigint,
    operation text,
    reason text,
    plugin_id text,
    connection_id text,
    grant_revision bigint
);

ALTER TABLE public.audit_log ALTER COLUMN id ADD GENERATED ALWAYS AS IDENTITY (
    SEQUENCE NAME public.audit_log_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1
);

CREATE TABLE public.channel_action_runs (
    run_id uuid NOT NULL,
    fingerprint bytea NOT NULL,
    receipt uuid NOT NULL
);

CREATE TABLE public.channel_behavior_audit (
    id bigint NOT NULL,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    actor text NOT NULL,
    revision bigint NOT NULL,
    changed_fields text[] NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

ALTER TABLE public.channel_behavior_audit ALTER COLUMN id ADD GENERATED ALWAYS AS IDENTITY (
    SEQUENCE NAME public.channel_behavior_audit_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1
);

CREATE TABLE public.channel_grants (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    scope_revision bigint NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    operation text NOT NULL,
    resource jsonb NOT NULL,
    capabilities text[] DEFAULT '{}'::text[] NOT NULL,
    connection_revision bigint NOT NULL,
    approved boolean DEFAULT false NOT NULL,
    origin text DEFAULT 'plugin'::text NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT channel_grants_connection_id_check CHECK ((connection_id ~ '^[a-z][a-z0-9_-]{0,63}$'::text)),
    CONSTRAINT channel_grants_connection_revision_check CHECK ((connection_revision >= 0)),
    CONSTRAINT channel_grants_operation_check CHECK ((operation = ANY (ARRAY['read'::text, 'write'::text]))),
    CONSTRAINT channel_grants_origin_check CHECK ((origin = ANY (ARRAY['legacy_v1'::text, 'plugin'::text]))),
    CONSTRAINT channel_grants_plugin_id_check CHECK ((plugin_id ~ '^[a-z][a-z0-9_-]{0,63}$'::text)),
    CONSTRAINT channel_grants_resource_check CHECK ((jsonb_typeof(resource) = 'object'::text))
);

CREATE TABLE public.channel_invitations (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    event_id text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    claimed boolean DEFAULT false NOT NULL
);

CREATE TABLE public.channel_network_rules (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    origin text NOT NULL,
    CONSTRAINT channel_network_rules_origin_check CHECK ((origin ~ '^https://[a-z0-9.-]+(:[0-9]{1,5})?$'::text))
);

CREATE TABLE public.channel_settings (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    name text NOT NULL,
    active boolean NOT NULL,
    scope_revision bigint NOT NULL,
    reply_mode text NOT NULL,
    pending_sources text[] DEFAULT '{}'::text[] NOT NULL,
    behavior_revision bigint DEFAULT 1 NOT NULL,
    sleep_after_seconds bigint DEFAULT 604800 NOT NULL,
    last_engagement_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    lock_mode boolean DEFAULT true NOT NULL,
    lock_instructions boolean DEFAULT true NOT NULL,
    channel_instructions bytea,
    network_revision bigint DEFAULT 1 NOT NULL,
    network_block_all boolean DEFAULT false NOT NULL,
    quick_checks boolean DEFAULT false NOT NULL,
    quick_checks_revision bigint DEFAULT 0 NOT NULL,
    mockups boolean DEFAULT false NOT NULL,
    mockups_revision bigint DEFAULT 0 NOT NULL,
    image_generation boolean DEFAULT false NOT NULL,
    image_generation_revision bigint DEFAULT 0 NOT NULL,
    writes text DEFAULT 'ask'::text NOT NULL,
    CONSTRAINT channel_settings_reply_mode_check CHECK ((reply_mode = ANY (ARRAY['mentions'::text, 'threads'::text, 'smart'::text, 'all'::text, 'smart_sleeping'::text, 'every_conversation'::text]))),
    CONSTRAINT channel_settings_sleep_after_seconds_check CHECK (((sleep_after_seconds >= 1) AND (sleep_after_seconds <= 31536000))),
    CONSTRAINT channel_settings_writes_check CHECK ((writes = ANY (ARRAY['off'::text, 'ask'::text, 'allow'::text])))
);

CREATE TABLE public.workspace (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    active boolean DEFAULT false NOT NULL,
    channel text DEFAULT ''::text NOT NULL,
    scope_revision bigint DEFAULT 0 NOT NULL,
    model_revision bigint DEFAULT 0 NOT NULL,
    model text DEFAULT ''::text NOT NULL,
    tools boolean DEFAULT false NOT NULL,
    org text DEFAULT ''::text NOT NULL,
    project text DEFAULT ''::text NOT NULL,
    project_id text DEFAULT ''::text NOT NULL,
    environment text DEFAULT ''::text NOT NULL,
    revision bigint DEFAULT 0 NOT NULL,
    openrouter_key_revision bigint DEFAULT 0 NOT NULL,
    sentry_key_revision bigint DEFAULT 0 NOT NULL,
    linear_scope text DEFAULT ''::text NOT NULL,
    linear_key_revision bigint DEFAULT 0 NOT NULL,
    linear_writes boolean DEFAULT false NOT NULL,
    reply_mode text DEFAULT 'mentions'::text NOT NULL,
    linear_oauth boolean DEFAULT false NOT NULL,
    pending_sources text[] DEFAULT '{}'::text[] NOT NULL,
    workspace_instructions bytea,
    workspace_instructions_revision bigint DEFAULT 1 NOT NULL,
    workspace_instructions_updated_by text,
    workspace_instructions_updated_at timestamp with time zone,
    network_revision bigint DEFAULT 1 NOT NULL,
    new_channel_mode text DEFAULT 'mentions'::text NOT NULL,
    new_channel_mode_locked boolean DEFAULT false NOT NULL,
    request_cost_micros integer,
    request_timeout_secs integer,
    request_limits_revision bigint DEFAULT 0 NOT NULL,
    review_model_override text,
    image_model text DEFAULT ''::text NOT NULL,
    new_channel_writes text DEFAULT 'ask'::text NOT NULL,
    CONSTRAINT linear_scope_values CHECK ((linear_scope = ANY (ARRAY[''::text, 'workspace'::text]))),
    CONSTRAINT workspace_generation_check CHECK ((generation > 0)),
    CONSTRAINT workspace_new_channel_mode_check CHECK ((new_channel_mode = ANY (ARRAY['mentions'::text, 'smart_sleeping'::text, 'smart'::text, 'every_conversation'::text]))),
    CONSTRAINT workspace_new_channel_writes_check CHECK ((new_channel_writes = ANY (ARRAY['off'::text, 'ask'::text, 'allow'::text]))),
    CONSTRAINT workspace_reply_mode_check CHECK ((reply_mode = ANY (ARRAY['mentions'::text, 'threads'::text, 'smart'::text, 'all'::text, 'smart_sleeping'::text, 'every_conversation'::text]))),
    CONSTRAINT workspace_request_cost_micros_check CHECK (((request_cost_micros >= 100000) AND (request_cost_micros <= 3600000))),
    CONSTRAINT workspace_request_limits_revision_check CHECK ((request_limits_revision >= 0)),
    CONSTRAINT workspace_request_timeout_secs_check CHECK (((request_timeout_secs >= 5) AND (request_timeout_secs <= 120)))
);

CREATE VIEW public.channel_workspace AS
 SELECT w.team_id,
    w.generation,
    (w.active AND c.active) AS active,
    c.channel,
    c.scope_revision,
    w.model_revision,
    w.model,
    w.tools,
    w.org,
    w.project,
    w.project_id,
    w.environment,
    w.revision,
    w.linear_scope,
    w.linear_oauth,
    w.linear_writes,
    c.reply_mode,
    c.pending_sources,
    COALESCE(( SELECT jsonb_agg(jsonb_build_object('plugin', g.plugin_id, 'connection', g.connection_id, 'operation', g.operation, 'resource', g.resource, 'capabilities', to_jsonb(g.capabilities), 'revision', g.connection_revision, 'approved', (g.approved AND ((g.operation = 'read'::text) OR (c.writes <> 'off'::text)))) ORDER BY g.plugin_id, g.connection_id, g.operation) AS jsonb_agg
           FROM public.channel_grants g
          WHERE ((g.team_id = c.team_id) AND (g.generation = c.generation) AND (g.channel = c.channel) AND (g.scope_revision = c.scope_revision))), '[]'::jsonb) AS grants
   FROM (public.workspace w
     JOIN public.channel_settings c USING (team_id, generation));

CREATE TABLE public.connection_credentials (
    team_id text NOT NULL,
    provider text NOT NULL,
    revision bigint NOT NULL,
    key_id text NOT NULL,
    nonce bytea NOT NULL,
    ciphertext bytea NOT NULL,
    needs_reconnect boolean DEFAULT false NOT NULL,
    CONSTRAINT connection_credentials_ciphertext_check CHECK ((octet_length(ciphertext) > 16)),
    CONSTRAINT connection_credentials_nonce_check CHECK ((octet_length(nonce) = 24)),
    CONSTRAINT connection_credentials_provider_check CHECK ((provider ~ '^[a-z][a-z0-9_-]{0,63}$'::text)),
    CONSTRAINT connection_credentials_revision_check CHECK ((revision > 0))
);

CREATE TABLE public.dashboard_admin (
    team_id text NOT NULL,
    actor text NOT NULL,
    name text NOT NULL
);

CREATE TABLE public.dashboard_login (
    challenge text NOT NULL,
    nonce text NOT NULL,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    expires_at timestamp with time zone DEFAULT (now() + '00:05:00'::interval) NOT NULL
);

CREATE TABLE public.dashboard_owner (
    team_id text NOT NULL,
    actor text NOT NULL,
    name text NOT NULL,
    claimed_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE public.dashboard_session (
    id text NOT NULL,
    actor text NOT NULL,
    team_id text NOT NULL,
    team_name text NOT NULL,
    generation bigint NOT NULL,
    signed_in_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone DEFAULT (now() + '01:00:00'::interval) NOT NULL,
    linear_authorization jsonb
);

CREATE TABLE public.handoff_destinations (
    id uuid NOT NULL,
    run_id uuid NOT NULL,
    requester text NOT NULL,
    source_revision bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    question text NOT NULL,
    target_revision bigint NOT NULL,
    fingerprint bytea NOT NULL,
    expires_at timestamp with time zone DEFAULT (now() + '00:05:00'::interval) NOT NULL,
    state text DEFAULT 'resolved'::text NOT NULL,
    grant_digest bytea,
    draft bytea,
    continuing boolean DEFAULT false NOT NULL,
    reply_ts text,
    CONSTRAINT handoff_destinations_state_check CHECK ((state = ANY (ARRAY['resolved'::text, 'preview'::text, 'approved'::text, 'cancelled'::text, 'reconcile'::text, 'sent'::text, 'closed'::text])))
);

CREATE TABLE public.handoff_selections (
    run_id uuid NOT NULL,
    permalink text NOT NULL,
    expires_at timestamp with time zone DEFAULT (now() + '00:05:00'::interval) NOT NULL
);

CREATE TABLE public.image_generations (
    id uuid NOT NULL,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    run_id uuid NOT NULL,
    actor text NOT NULL,
    model text NOT NULL,
    listed_micro_usd bigint NOT NULL,
    cost_micro_usd bigint,
    outcome text DEFAULT 'started'::text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT image_generations_cost_micro_usd_check CHECK ((cost_micro_usd >= 0)),
    CONSTRAINT image_generations_listed_micro_usd_check CHECK ((listed_micro_usd >= 0)),
    CONSTRAINT image_generations_outcome_check CHECK ((outcome = ANY (ARRAY['started'::text, 'made'::text, 'refused'::text, 'failed'::text, 'unknown'::text])))
);

CREATE TABLE public.linear_paws_notification_origins (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    subscription text NOT NULL,
    workspace_id text NOT NULL,
    project_id text NOT NULL,
    issue_id uuid NOT NULL,
    scope_tag character(64) NOT NULL,
    actor text NOT NULL,
    channel text NOT NULL,
    thread_ts text NOT NULL,
    scope_revision bigint NOT NULL,
    connection_id text NOT NULL,
    connection_revision bigint NOT NULL,
    plugin_revision bigint NOT NULL,
    grant_resource jsonb NOT NULL,
    expires_at timestamp with time zone DEFAULT (clock_timestamp() + '90 days'::interval) NOT NULL,
    binding_id uuid,
    binding_revision bigint,
    personal_connection_revision bigint,
    personal_grant_generation bigint,
    linear_user_id uuid,
    linear_organization_id uuid,
    issue_identifier text,
    CONSTRAINT linear_paws_notification_origins_thread_ts_check CHECK ((thread_ts ~ '^[0-9]{1,16}\.[0-9]{6}$'::text)),
    CONSTRAINT linear_paws_origin_personal_fence CHECK ((((binding_id IS NULL) AND (binding_revision IS NULL) AND (personal_grant_generation IS NULL) AND (personal_connection_revision IS NULL) AND (linear_user_id IS NULL) AND (linear_organization_id IS NULL) AND (issue_identifier IS NULL)) OR ((binding_id IS NOT NULL) AND (binding_revision IS NOT NULL) AND (binding_revision > 0) AND (personal_grant_generation IS NOT NULL) AND (personal_grant_generation > 0) AND (personal_connection_revision IS NOT NULL) AND (personal_connection_revision > 0) AND (linear_user_id IS NOT NULL) AND (linear_organization_id IS NOT NULL) AND (issue_identifier IS NOT NULL) AND (issue_identifier ~ '^[A-Za-z0-9][A-Za-z0-9_-]{0,31}-[0-9]{1,16}$'::text))))
);

CREATE TABLE public.mcp_context (
    id uuid NOT NULL,
    run_id uuid NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    kind text NOT NULL,
    sealed bytea NOT NULL,
    created_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    CONSTRAINT mcp_context_kind_check CHECK ((kind = ANY (ARRAY['catalog'::text, 'route'::text]))),
    CONSTRAINT mcp_context_sealed_check CHECK (((octet_length(sealed) >= 41) AND (octet_length(sealed) <= 32768)))
);

CREATE TABLE public.memory_changes (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    scope_key bytea NOT NULL,
    revision bigint NOT NULL,
    actor text NOT NULL,
    source text NOT NULL,
    kind text NOT NULL,
    bytes_before integer NOT NULL,
    bytes_after integer NOT NULL,
    created_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    CONSTRAINT memory_changes_bytes_after_check CHECK (((bytes_after >= 0) AND (bytes_after <= 16384))),
    CONSTRAINT memory_changes_bytes_before_check CHECK (((bytes_before >= 0) AND (bytes_before <= 16384))),
    CONSTRAINT memory_changes_kind_check CHECK ((kind = ANY (ARRAY['replace'::text, 'append'::text, 'edit'::text]))),
    CONSTRAINT memory_changes_revision_check CHECK (((revision > 0) AND (revision <= '9007199254740991'::bigint))),
    CONSTRAINT memory_changes_scope_key_check CHECK ((octet_length(scope_key) = 32)),
    CONSTRAINT memory_changes_source_check CHECK ((source = ANY (ARRAY['dashboard'::text, 'approved_draft'::text])))
);

CREATE TABLE public.memory_dm_receipts (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    event_key bytea NOT NULL,
    expires_at timestamp with time zone DEFAULT (clock_timestamp() + '1 day'::interval) NOT NULL,
    CONSTRAINT memory_dm_receipts_event_key_check CHECK ((octet_length(event_key) = 32))
);

CREATE TABLE public.memory_documents (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    scope_key bytea NOT NULL,
    revision bigint NOT NULL,
    sealed_markdown bytea NOT NULL,
    CONSTRAINT memory_documents_revision_check CHECK (((revision > 0) AND (revision <= '9007199254740991'::bigint))),
    CONSTRAINT memory_documents_scope_key_check CHECK ((octet_length(scope_key) = 32)),
    CONSTRAINT memory_documents_sealed_markdown_check CHECK (((octet_length(sealed_markdown) >= 40) AND (octet_length(sealed_markdown) <= 16424)))
);

CREATE TABLE public.native_mcp_catalog_approvals (
    id uuid NOT NULL,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    connection_id uuid NOT NULL,
    revision bigint NOT NULL,
    endpoint text NOT NULL,
    credential_instance text NOT NULL,
    fingerprint text NOT NULL,
    tool_count integer NOT NULL,
    read_count integer NOT NULL,
    actor text NOT NULL,
    key_id text NOT NULL,
    snapshot bytea NOT NULL,
    approved_at timestamp with time zone DEFAULT now() NOT NULL,
    preview_actor text DEFAULT ''::text NOT NULL,
    checked_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT native_mcp_catalog_approvals_check CHECK (((read_count >= 0) AND (read_count <= tool_count))),
    CONSTRAINT native_mcp_catalog_approvals_check1 CHECK (((preview_actor = ''::text) OR (preview_actor = actor))),
    CONSTRAINT native_mcp_catalog_approvals_credential_instance_check CHECK ((credential_instance ~ '^[0-9a-f]{64}$'::text)),
    CONSTRAINT native_mcp_catalog_approvals_endpoint_check CHECK (((endpoint ~~ 'https://%'::text) AND (octet_length(endpoint) <= 2048))),
    CONSTRAINT native_mcp_catalog_approvals_fingerprint_check CHECK ((fingerprint ~ '^[0-9a-f]{64}$'::text)),
    CONSTRAINT native_mcp_catalog_approvals_revision_check CHECK ((revision > 0)),
    CONSTRAINT native_mcp_catalog_approvals_snapshot_check CHECK (((octet_length(snapshot) >= 40) AND (octet_length(snapshot) <= 2600000))),
    CONSTRAINT native_mcp_catalog_approvals_tool_count_check CHECK (((tool_count >= 1) AND (tool_count <= 512)))
);

CREATE TABLE public.native_mcp_connections (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    id uuid NOT NULL,
    revision bigint NOT NULL,
    display_name text NOT NULL,
    endpoint text NOT NULL,
    auth jsonb NOT NULL,
    key_id text,
    nonce bytea,
    ciphertext bytea,
    CONSTRAINT native_mcp_auth_material CHECK ((((((auth ->> 'kind'::text) = 'none'::text) AND (num_nonnulls(key_id, nonce, ciphertext) = 0)) OR (((auth ->> 'kind'::text) = 'headers'::text) AND (num_nonnulls(key_id, nonce, ciphertext) = 3) AND (octet_length(nonce) = 24) AND ((octet_length(ciphertext) >= 17) AND (octet_length(ciphertext) <= 32768))) OR (((auth ->> 'kind'::text) = 'oauth_app'::text) AND (num_nonnulls(key_id, nonce, ciphertext) = 0) AND (jsonb_typeof((auth -> 'app_id'::text)) = 'string'::text))) IS TRUE)),
    CONSTRAINT native_mcp_connections_auth_check CHECK ((jsonb_typeof(auth) = 'object'::text)),
    CONSTRAINT native_mcp_connections_display_name_check CHECK (((octet_length(display_name) >= 1) AND (octet_length(display_name) <= 120))),
    CONSTRAINT native_mcp_connections_endpoint_check CHECK (((endpoint ~~ 'https://%'::text) AND (octet_length(endpoint) <= 2048))),
    CONSTRAINT native_mcp_connections_generation_check CHECK ((generation > 0)),
    CONSTRAINT native_mcp_connections_revision_check CHECK ((revision > 0))
);

CREATE TABLE public.native_mcp_oauth_apps (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    id uuid NOT NULL,
    revision bigint NOT NULL,
    display_name text NOT NULL,
    resource text NOT NULL,
    specification jsonb NOT NULL,
    CONSTRAINT native_mcp_oauth_apps_display_name_check CHECK (((octet_length(display_name) >= 1) AND (octet_length(display_name) <= 120))),
    CONSTRAINT native_mcp_oauth_apps_generation_check CHECK ((generation > 0)),
    CONSTRAINT native_mcp_oauth_apps_resource_check CHECK (((resource ~~ 'https://%'::text) AND (octet_length(resource) <= 1024))),
    CONSTRAINT native_mcp_oauth_apps_revision_check CHECK ((revision > 0)),
    CONSTRAINT native_mcp_oauth_apps_specification_check CHECK ((jsonb_typeof(specification) = 'object'::text))
);

CREATE TABLE public.native_mcp_oauth_grants (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    connection_id uuid NOT NULL,
    connection_revision bigint NOT NULL,
    app_id uuid NOT NULL,
    app_revision bigint NOT NULL,
    actor text NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    key_id text NOT NULL,
    nonce bytea NOT NULL,
    ciphertext bytea NOT NULL,
    CONSTRAINT native_mcp_oauth_grants_ciphertext_check CHECK (((octet_length(ciphertext) >= 17) AND (octet_length(ciphertext) <= 32768))),
    CONSTRAINT native_mcp_oauth_grants_nonce_check CHECK ((octet_length(nonce) = 24))
);

CREATE VIEW public.native_mcp_catalog_current_connections WITH (security_invoker='true') AS
 SELECT c.team_id,
    c.generation,
    c.id,
    c.revision,
    c.endpoint,
    g.actor AS oauth_actor,
    encode(sha256(convert_to((
        CASE (c.auth ->> 'kind'::text)
            WHEN 'none'::text THEN jsonb_build_array('none')
            WHEN 'headers'::text THEN jsonb_build_array('headers', c.auth, c.key_id, encode(c.nonce, 'hex'::text))
            WHEN 'oauth_app'::text THEN jsonb_build_array('oauth_app', g.app_id, g.app_revision, g.actor, g.key_id, encode(g.nonce, 'hex'::text))
            ELSE NULL::jsonb
        END)::text, 'UTF8'::name)), 'hex'::text) AS credential_instance
   FROM (((public.native_mcp_connections c
     JOIN public.workspace w USING (team_id, generation))
     LEFT JOIN public.native_mcp_oauth_grants g ON ((((g.team_id = c.team_id) AND (g.generation = c.generation) AND (g.connection_id = c.id) AND (g.connection_revision = c.revision)) AND ((c.auth ->> 'kind'::text) = 'oauth_app'::text) AND ((c.auth ->> 'app_id'::text) = (g.app_id)::text) AND (g.expires_at > clock_timestamp()))))
     LEFT JOIN public.native_mcp_oauth_apps o ON (((o.team_id = g.team_id) AND (o.generation = g.generation) AND (o.id = g.app_id) AND (o.revision = g.app_revision) AND (o.resource = c.endpoint))))
  WHERE (((c.auth ->> 'kind'::text) = ANY (ARRAY['headers'::text, 'none'::text])) OR (o.id IS NOT NULL));

CREATE VIEW public.native_mcp_catalog_current_approvals WITH (security_invoker='true') AS
 SELECT a.id,
    a.team_id,
    a.generation,
    a.connection_id,
    a.revision,
    a.endpoint,
    a.credential_instance,
    a.fingerprint,
    a.tool_count,
    a.read_count,
    a.actor,
    a.key_id,
    a.snapshot,
    a.approved_at,
    c.oauth_actor
   FROM (public.native_mcp_catalog_approvals a
     JOIN public.native_mcp_catalog_current_connections c ON (((a.team_id = c.team_id) AND (a.generation = c.generation) AND (a.connection_id = c.id) AND (a.revision = c.revision) AND (a.endpoint = c.endpoint) AND (a.credential_instance = c.credential_instance))))
  WHERE (a.preview_actor = COALESCE(c.oauth_actor, ''::text));

CREATE TABLE public.native_mcp_channel_reads (
    id uuid NOT NULL,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    scope_revision bigint NOT NULL,
    approval_id uuid NOT NULL,
    actor text NOT NULL,
    writes boolean DEFAULT false NOT NULL
);

CREATE TABLE public.native_mcp_dcr_attempts (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    resource text NOT NULL,
    application_id uuid NOT NULL,
    registration_endpoint text NOT NULL,
    attempted_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    CONSTRAINT native_mcp_dcr_attempts_generation_check CHECK ((generation > 0)),
    CONSTRAINT native_mcp_dcr_attempts_registration_endpoint_check CHECK (((registration_endpoint ~~ 'https://%'::text) AND (octet_length(registration_endpoint) <= 2048))),
    CONSTRAINT native_mcp_dcr_attempts_resource_check CHECK (((resource ~~ 'https://%'::text) AND (octet_length(resource) <= 1024)))
);

CREATE TABLE public.native_mcp_delivery_reads (
    run_id uuid NOT NULL,
    grant_id uuid NOT NULL,
    tool_hashes text[] DEFAULT '{}'::text[] NOT NULL,
    CONSTRAINT native_mcp_tool_hashes_bounded CHECK ((cardinality(tool_hashes) <= 3))
);

CREATE TABLE public.native_mcp_discovery_status (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    connection_id uuid NOT NULL,
    revision bigint NOT NULL,
    endpoint text NOT NULL,
    credential_instance text NOT NULL,
    network_revision bigint NOT NULL,
    tool_count integer,
    preview_actor text DEFAULT ''::text NOT NULL,
    CONSTRAINT native_mcp_discovery_status_credential_instance_check CHECK ((credential_instance ~ '^[0-9a-f]{64}$'::text)),
    CONSTRAINT native_mcp_discovery_status_tool_count_check CHECK (((tool_count >= 0) AND (tool_count <= 512)))
);

CREATE TABLE public.native_mcp_oauth_pending (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    connection_id uuid NOT NULL,
    connection_revision bigint NOT NULL,
    app_id uuid NOT NULL,
    app_revision bigint NOT NULL,
    actor text NOT NULL,
    session_id text NOT NULL,
    state_digest text NOT NULL,
    claimed boolean DEFAULT false NOT NULL,
    expires_at timestamp with time zone DEFAULT (now() + '00:10:00'::interval) NOT NULL,
    key_id text NOT NULL,
    nonce bytea NOT NULL,
    ciphertext bytea NOT NULL,
    CONSTRAINT native_mcp_oauth_pending_ciphertext_check CHECK (((octet_length(ciphertext) >= 17) AND (octet_length(ciphertext) <= 32768))),
    CONSTRAINT native_mcp_oauth_pending_nonce_check CHECK ((octet_length(nonce) = 24)),
    CONSTRAINT native_mcp_oauth_pending_state_digest_check CHECK ((octet_length(state_digest) = 43))
);

CREATE TABLE public.native_mcp_run_reads (
    run_id uuid NOT NULL,
    grant_id uuid NOT NULL
);

CREATE TABLE public.network_policy_audit (
    id bigint NOT NULL,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text,
    actor text NOT NULL,
    revision bigint NOT NULL,
    outcome text NOT NULL,
    reason text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT network_policy_audit_outcome_check CHECK ((outcome = ANY (ARRAY['allowed'::text, 'denied'::text, 'updated'::text])))
);

ALTER TABLE public.network_policy_audit ALTER COLUMN id ADD GENERATED ALWAYS AS IDENTITY (
    SEQUENCE NAME public.network_policy_audit_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1
);

CREATE TABLE public.paws_notification_events (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    subscription text NOT NULL,
    event_id text NOT NULL,
    issue_id uuid NOT NULL,
    scope_tag character(64) NOT NULL,
    kind text NOT NULL,
    link text NOT NULL,
    state text DEFAULT 'pending'::text NOT NULL,
    attempts integer DEFAULT 0 NOT NULL,
    retry_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    expires_at timestamp with time zone DEFAULT (clock_timestamp() + '00:10:00'::interval) NOT NULL,
    retain_until timestamp with time zone DEFAULT (clock_timestamp() + '90 days'::interval) NOT NULL,
    question_id text,
    project_id text,
    CONSTRAINT paws_notification_answer_id_required CHECK (((kind <> 'question.answered'::text) OR (question_id IS NOT NULL))),
    CONSTRAINT paws_notification_events_attempts_check CHECK (((attempts >= 0) AND (attempts <= 3))),
    CONSTRAINT paws_notification_events_kind_check CHECK ((kind = ANY (ARRAY['pull_request.ready'::text, 'question.opened'::text, 'question.answered'::text]))),
    CONSTRAINT paws_notification_events_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'reserved'::text, 'sent'::text, 'discarded'::text, 'uncertain'::text])))
);

CREATE TABLE public.paws_webhook_bindings (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    id uuid NOT NULL,
    plugin_id text NOT NULL,
    plugin_revision bigint NOT NULL,
    origin text NOT NULL,
    callback text NOT NULL,
    setup_digest character(64) NOT NULL,
    key_id text NOT NULL,
    sealed_signer bytea NOT NULL,
    expires_at timestamp with time zone,
    subscription text,
    workspace_id text,
    project_id text,
    subscription_revision bigint,
    CONSTRAINT paws_webhook_bindings_scope_check CHECK ((((expires_at IS NOT NULL) AND (subscription IS NULL) AND (workspace_id IS NULL) AND (project_id IS NULL) AND (subscription_revision IS NULL)) OR ((expires_at IS NULL) AND (subscription IS NOT NULL) AND (workspace_id IS NOT NULL) AND (subscription_revision > 0) AND (subscription_revision IS NOT NULL))))
);

CREATE TABLE public.personal_plugin_grants (
    team_id text NOT NULL,
    workspace_generation bigint NOT NULL,
    actor text NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    connection_revision bigint NOT NULL,
    grant_generation bigint DEFAULT 0 NOT NULL,
    key_id text,
    nonce bytea,
    ciphertext bytea,
    CONSTRAINT personal_plugin_grants_check CHECK ((((key_id IS NULL) AND (nonce IS NULL) AND (ciphertext IS NULL)) OR ((key_id IS NOT NULL) AND (nonce IS NOT NULL) AND (octet_length(nonce) = 24) AND (ciphertext IS NOT NULL) AND (octet_length(ciphertext) >= 16)))),
    CONSTRAINT personal_plugin_grants_connection_revision_check CHECK ((connection_revision > 0)),
    CONSTRAINT personal_plugin_grants_grant_generation_check CHECK ((grant_generation >= 0))
);

CREATE TABLE public.personal_plugin_oauth_pending (
    state_digest text NOT NULL,
    team_id text NOT NULL,
    workspace_generation bigint NOT NULL,
    actor text NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    browser_session text NOT NULL,
    connection_revision bigint NOT NULL,
    grant_generation bigint NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    key_id text NOT NULL,
    nonce bytea NOT NULL,
    ciphertext bytea NOT NULL,
    CONSTRAINT personal_plugin_oauth_pending_ciphertext_check CHECK ((octet_length(ciphertext) >= 16)),
    CONSTRAINT personal_plugin_oauth_pending_connection_revision_check CHECK ((connection_revision > 0)),
    CONSTRAINT personal_plugin_oauth_pending_grant_generation_check CHECK ((grant_generation >= 0)),
    CONSTRAINT personal_plugin_oauth_pending_nonce_check CHECK ((octet_length(nonce) = 24)),
    CONSTRAINT personal_plugin_oauth_pending_state_digest_check CHECK ((state_digest ~ '^[0-9a-f]{64}$'::text))
);

CREATE TABLE public.personal_plugin_write_claims (
    team_id text NOT NULL,
    workspace_generation bigint NOT NULL,
    receipt uuid NOT NULL,
    actor text NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    connection_revision bigint NOT NULL,
    grant_generation bigint NOT NULL,
    operation_digest character(64) NOT NULL,
    resource uuid NOT NULL,
    CONSTRAINT personal_plugin_write_claims_connection_revision_check CHECK ((connection_revision > 0)),
    CONSTRAINT personal_plugin_write_claims_grant_generation_check CHECK ((grant_generation > 0)),
    CONSTRAINT personal_plugin_write_claims_operation_digest_check CHECK ((operation_digest ~ '^[0-9a-f]{64}$'::text))
);

CREATE TABLE public.plugin_checks (
    team_id text NOT NULL,
    plugin_id text NOT NULL,
    publisher text NOT NULL,
    generation bigint NOT NULL,
    revision bigint NOT NULL,
    token uuid,
    due timestamp with time zone NOT NULL,
    failures integer DEFAULT 0 NOT NULL,
    candidate bytea,
    evidence jsonb,
    CONSTRAINT plugin_checks_candidate_check CHECK ((octet_length(candidate) <= 2097152))
);

CREATE TABLE public.plugin_credentials (
    team_id text NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    field_name text NOT NULL,
    revision bigint NOT NULL,
    key_id text NOT NULL,
    nonce bytea NOT NULL,
    ciphertext bytea NOT NULL,
    CONSTRAINT plugin_credentials_ciphertext_check CHECK ((octet_length(ciphertext) >= 16)),
    CONSTRAINT plugin_credentials_field_name_check CHECK ((field_name <> ''::text)),
    CONSTRAINT plugin_credentials_nonce_check CHECK ((octet_length(nonce) = 24)),
    CONSTRAINT plugin_credentials_plugin_id_check CHECK ((plugin_id <> ''::text)),
    CONSTRAINT plugin_credentials_revision_check CHECK ((revision > 0))
);

CREATE TABLE public.plugin_grants (
    team_id text NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    revision bigint NOT NULL,
    key_id text NOT NULL,
    nonce bytea NOT NULL,
    ciphertext bytea NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT plugin_grants_ciphertext_check CHECK ((octet_length(ciphertext) >= 16)),
    CONSTRAINT plugin_grants_connection_id_check CHECK ((connection_id <> ''::text)),
    CONSTRAINT plugin_grants_nonce_check CHECK ((octet_length(nonce) = 24)),
    CONSTRAINT plugin_grants_plugin_id_check CHECK ((plugin_id <> ''::text)),
    CONSTRAINT plugin_grants_revision_check CHECK ((revision > 0))
);

CREATE TABLE public.plugin_history (
    team_id text NOT NULL,
    plugin_id text NOT NULL,
    revision bigint NOT NULL,
    digest text NOT NULL,
    actor text NOT NULL,
    action text NOT NULL,
    reviewed boolean NOT NULL,
    created_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL
);

CREATE TABLE public.plugin_installations (
    team_id text NOT NULL,
    plugin_id text NOT NULL,
    digest text NOT NULL,
    revision bigint NOT NULL,
    epoch bigint NOT NULL,
    state text NOT NULL,
    discovery_since timestamp with time zone DEFAULT '-infinity'::timestamp with time zone NOT NULL,
    CONSTRAINT plugin_installations_check CHECK (((epoch >= 1) AND (epoch <= revision))),
    CONSTRAINT plugin_installations_revision_check CHECK ((revision > 0)),
    CONSTRAINT plugin_installations_state_check CHECK ((state = ANY (ARRAY['enabled'::text, 'disabled'::text, 'removed'::text])))
);

CREATE TABLE public.plugin_notices (
    team_id text NOT NULL,
    plugin_id text NOT NULL,
    publisher text NOT NULL,
    release text NOT NULL,
    digest text NOT NULL
);

CREATE TABLE public.plugin_oauth_clients (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    binding text NOT NULL,
    attempt uuid DEFAULT gen_random_uuid() NOT NULL,
    started_at timestamp with time zone DEFAULT now() NOT NULL,
    key_id text,
    nonce bytea,
    ciphertext bytea,
    CONSTRAINT plugin_oauth_clients_binding_check CHECK ((length(binding) = 64)),
    CONSTRAINT plugin_oauth_clients_check CHECK ((num_nonnulls(key_id, nonce, ciphertext) = ANY (ARRAY[0, 3])))
);

CREATE TABLE public.plugin_oauth_state (
    state_digest text NOT NULL,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    session_id text NOT NULL,
    writes boolean NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    login_url text,
    verifier_key_id text,
    verifier_nonce bytea,
    verifier_ciphertext bytea,
    CONSTRAINT plugin_oauth_state_connection_id_check CHECK ((connection_id <> ''::text)),
    CONSTRAINT plugin_oauth_state_plugin_id_check CHECK ((plugin_id <> ''::text)),
    CONSTRAINT plugin_oauth_state_state_digest_check CHECK ((length(state_digest) = 64)),
    CONSTRAINT plugin_oauth_state_verifier_ciphertext_check CHECK ((octet_length(verifier_ciphertext) >= 16)),
    CONSTRAINT plugin_oauth_state_verifier_nonce_check CHECK ((octet_length(verifier_nonce) = 24))
);

CREATE TABLE public.plugin_pins (
    run_id uuid NOT NULL,
    team_id text NOT NULL,
    plugin_id text NOT NULL,
    digest text NOT NULL,
    epoch bigint NOT NULL,
    revision bigint NOT NULL
);

CREATE TABLE public.plugin_provenance (
    team_id text NOT NULL,
    plugin_id text NOT NULL,
    digest text NOT NULL,
    evidence jsonb NOT NULL
);

CREATE TABLE public.plugin_release_sources (
    team_id text NOT NULL,
    plugin_id text NOT NULL,
    release text NOT NULL,
    publisher text NOT NULL,
    source_digest text NOT NULL,
    CONSTRAINT plugin_release_sources_source_digest_check CHECK ((source_digest ~ '^[0-9a-f]{64}$'::text))
);

CREATE TABLE public.plugin_reviews (
    id uuid NOT NULL,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    plugin_id text NOT NULL,
    expected bigint NOT NULL,
    actor text NOT NULL,
    source text NOT NULL,
    evidence jsonb NOT NULL,
    payload bytea NOT NULL,
    digest text NOT NULL,
    expires_at timestamp with time zone DEFAULT (now() + '01:00:00'::interval) NOT NULL,
    CONSTRAINT plugin_reviews_check CHECK ((digest = encode(sha256(payload), 'hex'::text))),
    CONSTRAINT plugin_reviews_payload_check CHECK (((octet_length(payload) >= 1) AND (octet_length(payload) <= 2097152)))
);

CREATE TABLE public.plugin_settings (
    team_id text NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    revision bigint NOT NULL,
    schema_revision text NOT NULL,
    auth_choice text,
    settings jsonb NOT NULL,
    updated_by text NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT plugin_settings_connection_id_check CHECK ((connection_id ~ '^[a-z0-9][a-z0-9_-]{0,47}$'::text)),
    CONSTRAINT plugin_settings_plugin_id_check CHECK ((plugin_id ~ '^[a-z][a-z0-9_]{0,47}$'::text)),
    CONSTRAINT plugin_settings_revision_check CHECK ((revision > 0)),
    CONSTRAINT plugin_settings_schema_revision_check CHECK ((schema_revision ~ '^[0-9a-f]{64}$'::text)),
    CONSTRAINT plugin_settings_settings_check CHECK ((jsonb_typeof(settings) = 'object'::text))
);

CREATE TABLE public.plugin_setup_candidates (
    id uuid NOT NULL,
    team_id text NOT NULL,
    session_id text NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    auth_choice text NOT NULL,
    schema_revision text NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    key_id text NOT NULL,
    nonce bytea NOT NULL,
    ciphertext bytea NOT NULL,
    CONSTRAINT plugin_setup_candidates_ciphertext_check CHECK ((octet_length(ciphertext) >= 16)),
    CONSTRAINT plugin_setup_candidates_nonce_check CHECK ((octet_length(nonce) = 24))
);

CREATE TABLE public.plugin_setup_reads (
    team_id text NOT NULL,
    actor text NOT NULL,
    window_start timestamp with time zone NOT NULL,
    reads integer NOT NULL
);

CREATE TABLE public.plugin_versions (
    team_id text NOT NULL,
    plugin_id text NOT NULL,
    digest text NOT NULL,
    payload bytea NOT NULL,
    publisher text NOT NULL,
    release text NOT NULL,
    source text NOT NULL,
    reviewed boolean NOT NULL,
    approval jsonb NOT NULL,
    release_source_digest text NOT NULL,
    CONSTRAINT plugin_versions_check CHECK ((digest = encode(sha256(payload), 'hex'::text))),
    CONSTRAINT plugin_versions_payload_check CHECK (((octet_length(payload) >= 1) AND (octet_length(payload) <= 2097152))),
    CONSTRAINT plugin_versions_plugin_id_check CHECK ((plugin_id ~ '^[a-z][a-z0-9_]{0,47}$'::text)),
    CONSTRAINT plugin_versions_publisher_check CHECK (((length(publisher) >= 1) AND (length(publisher) <= 128))),
    CONSTRAINT plugin_versions_source_check CHECK ((source = ANY (ARRAY['embedded'::text, 'archive'::text])))
);

CREATE TABLE public.plugin_workers (
    team_id text NOT NULL,
    worker uuid NOT NULL,
    revisions jsonb,
    seen timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE public.plugin_write_receipts (
    team_id text NOT NULL,
    receipt_id text NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    operation text NOT NULL,
    request_digest text NOT NULL,
    status text DEFAULT 'started'::text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    finished_at timestamp with time zone,
    CONSTRAINT plugin_write_receipts_receipt_id_check CHECK ((receipt_id <> ''::text)),
    CONSTRAINT plugin_write_receipts_request_digest_check CHECK ((length(request_digest) = 64)),
    CONSTRAINT plugin_write_receipts_status_check CHECK ((status = ANY (ARRAY['started'::text, 'succeeded'::text, 'failed'::text, 'uncertain'::text])))
);

CREATE TABLE public.queue_inbox (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    event_id text NOT NULL,
    channel text NOT NULL,
    ts text NOT NULL,
    received_at timestamp with time zone DEFAULT now() NOT NULL,
    refusal text,
    refused_actor text,
    noticed boolean DEFAULT false NOT NULL,
    CONSTRAINT queue_inbox_check CHECK (((refusal IS NULL) = (refused_actor IS NULL))),
    CONSTRAINT queue_inbox_check1 CHECK (((refusal IS NOT NULL) OR (NOT noticed))),
    CONSTRAINT queue_inbox_refusal_check CHECK ((refusal = ANY (ARRAY['actor_budget'::text, 'channel_budget'::text])))
);

CREATE TABLE public.queue_plans (
    id uuid NOT NULL,
    origin_run_id uuid NOT NULL,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    scope_revision bigint NOT NULL,
    actor text NOT NULL,
    grants jsonb DEFAULT '[]'::jsonb NOT NULL,
    sealed bytea NOT NULL,
    revision bigint DEFAULT 1 NOT NULL,
    delivered_revision bigint DEFAULT 0 NOT NULL,
    plan_ts text,
    state text DEFAULT 'active'::text NOT NULL,
    claim uuid,
    claim_kind text,
    claim_revision bigint,
    claim_until timestamp with time zone,
    attempts integer DEFAULT 0 NOT NULL,
    ready_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    created_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    updated_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    expires_at timestamp with time zone NOT NULL
);

CREATE TABLE public.queue_runs (
    id uuid NOT NULL,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    scope_revision bigint NOT NULL,
    actor text NOT NULL,
    ts text NOT NULL,
    text text NOT NULL,
    cutoff bigint NOT NULL,
    model_revision bigint NOT NULL,
    model text NOT NULL,
    tools boolean NOT NULL,
    org text NOT NULL,
    project text NOT NULL,
    project_id text NOT NULL,
    environment text NOT NULL,
    stage text DEFAULT 'read'::text NOT NULL,
    token uuid,
    lease_until timestamp with time zone,
    attempts integer DEFAULT 0 NOT NULL,
    ready_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone DEFAULT (now() + '24:00:00'::interval) NOT NULL,
    answer text,
    reply_ts text,
    reply_seq bigint,
    mention boolean DEFAULT false NOT NULL,
    admitted boolean DEFAULT false NOT NULL,
    received_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    proposal jsonb,
    proposal_until timestamp with time zone,
    consumed_at timestamp with time zone,
    watch jsonb,
    next_poll timestamp with time zone,
    watch_parent uuid,
    grants jsonb,
    recalled jsonb DEFAULT '[]'::jsonb NOT NULL,
    handoff_evidence boolean DEFAULT false NOT NULL,
    slack_parts jsonb,
    part_id uuid,
    part_receipts jsonb DEFAULT '{}'::jsonb NOT NULL,
    edit_of uuid,
    edit_ts text,
    edit_version smallint,
    edit_outcome jsonb,
    evidence_epoch uuid,
    evidence_until timestamp with time zone,
    project_reply boolean DEFAULT false NOT NULL,
    mcp_ticket uuid,
    mcp_sealed bytea,
    mcp_until timestamp with time zone,
    mcp_choice text,
    continuation_reply bytea,
    scheduled boolean DEFAULT false NOT NULL,
    mcp_options smallint,
    mcp_selected smallint,
    mcp_delivery_channel text,
    mcp_message_ts text,
    budgeted boolean DEFAULT false NOT NULL,
    claimed_at timestamp with time zone,
    exchange bytea,
    CONSTRAINT mcp_choice_shape CHECK (
CASE
    WHEN (mcp_options IS NULL) THEN ((mcp_selected IS NULL) AND (mcp_message_ts IS NULL) AND (mcp_delivery_channel IS NULL))
    ELSE ((mcp_ticket IS NOT NULL) AND (mcp_delivery_channel IS NOT NULL) AND
    CASE
        WHEN (mcp_choice = 'resume'::text) THEN ((mcp_message_ts IS NOT NULL) AND (mcp_selected IS NOT NULL) AND (mcp_selected >= 0) AND (mcp_selected < mcp_options))
        ELSE (mcp_selected IS NULL)
    END)
END),
    CONSTRAINT proposal_edit CHECK ((((edit_of IS NULL) AND (edit_ts IS NULL) AND (edit_version IS NULL) AND (edit_outcome IS NULL)) OR ((edit_of IS NOT NULL) AND (edit_ts IS NOT NULL) AND (edit_ts <> root) AND (edit_version IS NOT NULL) AND (((edit_version = 1) AND (edit_outcome IS NULL) AND (stage = ANY (ARRAY['read'::text, 'cancelled'::text]))) OR ((edit_version = 2) AND (edit_outcome IS NOT NULL) AND (stage <> 'read'::text)))))),
    CONSTRAINT queue_runs_check CHECK (((stage = 'sent'::text) = (reply_ts IS NOT NULL))),
    CONSTRAINT queue_runs_check1 CHECK (((stage = 'sent'::text) = (reply_seq IS NOT NULL))),
    CONSTRAINT queue_runs_check2 CHECK (((stage = ANY (ARRAY['read'::text, 'cancelled'::text])) OR (answer IS NOT NULL))),
    CONSTRAINT queue_runs_exchange_check CHECK (((octet_length(exchange) >= 40) AND (octet_length(exchange) <= 131072))),
    CONSTRAINT queue_runs_mcp_choice_check CHECK ((mcp_choice = ANY (ARRAY['resume'::text, 'cancel'::text]))),
    CONSTRAINT queue_runs_mcp_delivery_channel_check CHECK ((mcp_delivery_channel ~ '^D[A-Z0-9]+$'::text)),
    CONSTRAINT queue_runs_mcp_message_ts_check CHECK ((mcp_message_ts ~ '^[0-9]{1,16}\.[0-9]{6}$'::text)),
    CONSTRAINT queue_runs_mcp_options_check CHECK (((mcp_options >= 1) AND (mcp_options <= 25))),
    CONSTRAINT queue_runs_stage_check CHECK ((stage = ANY (ARRAY['read'::text, 'send'::text, 'reconcile'::text, 'sent'::text, 'cancelled'::text])))
);

CREATE TABLE public.queue_threads (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    scope_revision bigint NOT NULL,
    seq bigint DEFAULT 0 NOT NULL,
    active_until timestamp with time zone DEFAULT now() NOT NULL,
    muted boolean DEFAULT false NOT NULL,
    forgotten_through bigint DEFAULT 0 NOT NULL,
    history_version uuid DEFAULT gen_random_uuid() NOT NULL,
    checkpoint bytea,
    checkpoint_format integer,
    checkpoint_seq bigint,
    checkpoint_scope jsonb,
    checkpoint_until timestamp with time zone,
    summary_run uuid,
    summary_token uuid,
    summary_until timestamp with time zone,
    summary_attempt bigint DEFAULT 0 NOT NULL,
    evidence_epoch uuid DEFAULT gen_random_uuid() NOT NULL,
    project_version uuid DEFAULT gen_random_uuid() NOT NULL,
    project_state text,
    project_data bytea,
    project_scope jsonb,
    project_started timestamp with time zone,
    project_until timestamp with time zone,
    CONSTRAINT queue_threads_checkpoint_check CHECK ((octet_length(checkpoint) <= 16424)),
    CONSTRAINT queue_threads_project_data_check CHECK ((octet_length(project_data) <= 8232)),
    CONSTRAINT queue_threads_project_state_check CHECK ((project_state = ANY (ARRAY['active'::text, 'paused'::text, 'ended'::text])))
);

CREATE TABLE public.slack_thread_status (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    status text NOT NULL,
    revision bigint DEFAULT 1 NOT NULL,
    claim uuid,
    claim_until timestamp with time zone,
    updated_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL
);

CREATE TABLE public.thread_turns (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    scope_revision bigint NOT NULL,
    seq bigint NOT NULL,
    run_id uuid NOT NULL,
    ts text NOT NULL,
    access_scope jsonb NOT NULL,
    received_at timestamp with time zone NOT NULL,
    expires_at timestamp with time zone,
    sealed bytea NOT NULL,
    CONSTRAINT thread_turns_sealed_check CHECK (((octet_length(sealed) >= 40) AND (octet_length(sealed) <= 524288)))
);

CREATE TABLE public.thread_wakes (
    id uuid NOT NULL,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    scope_revision bigint NOT NULL,
    actor text NOT NULL,
    cutoff bigint NOT NULL,
    access_scope jsonb NOT NULL,
    due_at timestamp with time zone NOT NULL,
    sealed bytea NOT NULL
);

CREATE TABLE public.visual_artifacts (
    id uuid NOT NULL,
    handle text NOT NULL,
    run_id uuid NOT NULL,
    parent uuid,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    scope_revision bigint NOT NULL,
    actor text NOT NULL,
    version integer NOT NULL,
    key_id text NOT NULL,
    source bytea NOT NULL,
    png bytea NOT NULL,
    title text NOT NULL,
    caption text NOT NULL,
    alt_text text NOT NULL,
    file_id text,
    regen_run uuid,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone DEFAULT (now() + '24:00:00'::interval) NOT NULL,
    kind text DEFAULT 'mockup'::text NOT NULL,
    CONSTRAINT visual_artifacts_kind_check CHECK ((kind = ANY (ARRAY['mockup'::text, 'image'::text]))),
    CONSTRAINT visual_artifacts_version_check CHECK (((version >= 1) AND (version <= 20)))
);

CREATE TABLE public.workspace_network_rules (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    origin text NOT NULL,
    CONSTRAINT workspace_network_rules_origin_check CHECK ((origin ~ '^https://[a-z0-9.-]+(:[0-9]{1,5})?$'::text))
);

ALTER TABLE ONLY public.audit_log
    ADD CONSTRAINT audit_log_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.channel_action_runs
    ADD CONSTRAINT channel_action_runs_pkey PRIMARY KEY (run_id, fingerprint);

ALTER TABLE ONLY public.channel_action_runs
    ADD CONSTRAINT channel_action_runs_receipt_key UNIQUE (receipt);

ALTER TABLE ONLY public.channel_behavior_audit
    ADD CONSTRAINT channel_behavior_audit_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.channel_grants
    ADD CONSTRAINT channel_grants_pkey PRIMARY KEY (team_id, generation, channel, plugin_id, connection_id, operation);

ALTER TABLE ONLY public.channel_invitations
    ADD CONSTRAINT channel_invitations_pkey PRIMARY KEY (team_id, generation, event_id);

ALTER TABLE ONLY public.channel_network_rules
    ADD CONSTRAINT channel_network_rules_pkey PRIMARY KEY (team_id, generation, channel, origin);

ALTER TABLE ONLY public.channel_settings
    ADD CONSTRAINT channel_settings_pkey PRIMARY KEY (team_id, generation, channel);

ALTER TABLE ONLY public.channel_settings
    ADD CONSTRAINT channel_settings_team_id_generation_scope_revision_key UNIQUE (team_id, generation, scope_revision);

ALTER TABLE ONLY public.connection_credentials
    ADD CONSTRAINT connection_credentials_pkey PRIMARY KEY (team_id, provider);

ALTER TABLE ONLY public.dashboard_admin
    ADD CONSTRAINT dashboard_admin_pkey PRIMARY KEY (team_id, actor);

ALTER TABLE ONLY public.dashboard_login
    ADD CONSTRAINT dashboard_login_pkey PRIMARY KEY (challenge);

ALTER TABLE ONLY public.dashboard_owner
    ADD CONSTRAINT dashboard_owner_pkey PRIMARY KEY (team_id);

ALTER TABLE ONLY public.dashboard_session
    ADD CONSTRAINT dashboard_session_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.handoff_destinations
    ADD CONSTRAINT handoff_destinations_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.handoff_destinations
    ADD CONSTRAINT handoff_destinations_run_id_key UNIQUE (run_id);

ALTER TABLE ONLY public.handoff_selections
    ADD CONSTRAINT handoff_selections_pkey PRIMARY KEY (run_id);

ALTER TABLE ONLY public.image_generations
    ADD CONSTRAINT image_generations_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.linear_paws_notification_origins
    ADD CONSTRAINT linear_paws_notification_origins_pkey PRIMARY KEY (team_id, generation, subscription, workspace_id, project_id, issue_id);

ALTER TABLE ONLY public.mcp_context
    ADD CONSTRAINT mcp_context_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.mcp_skill_snapshots
    ADD CONSTRAINT mcp_skill_snapshots_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.mcp_tool_catalog_approvals
    ADD CONSTRAINT mcp_tool_catalog_approvals_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.mcp_tool_catalog_approvals
    ADD CONSTRAINT mcp_tool_catalog_approvals_team_id_generation_plugin_id_con_key UNIQUE (team_id, generation, plugin_id, connection_id);

ALTER TABLE ONLY public.memory_changes
    ADD CONSTRAINT memory_changes_pkey PRIMARY KEY (team_id, generation, scope_key, revision);

ALTER TABLE ONLY public.memory_dm_receipts
    ADD CONSTRAINT memory_dm_receipts_pkey PRIMARY KEY (team_id, generation, event_key);

ALTER TABLE ONLY public.memory_documents
    ADD CONSTRAINT memory_documents_pkey PRIMARY KEY (team_id, generation, scope_key);

ALTER TABLE ONLY public.native_mcp_catalog_approvals
    ADD CONSTRAINT native_mcp_catalog_approvals_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.native_mcp_catalog_approvals
    ADD CONSTRAINT native_mcp_catalog_approvals_team_id_generation_connection__key UNIQUE (team_id, generation, connection_id, preview_actor);

ALTER TABLE ONLY public.native_mcp_channel_reads
    ADD CONSTRAINT native_mcp_channel_reads_id_key UNIQUE (id);

ALTER TABLE ONLY public.native_mcp_channel_reads
    ADD CONSTRAINT native_mcp_channel_reads_pkey PRIMARY KEY (team_id, generation, channel, approval_id);

ALTER TABLE ONLY public.native_mcp_connections
    ADD CONSTRAINT native_mcp_connections_pkey PRIMARY KEY (team_id, generation, id);

ALTER TABLE ONLY public.native_mcp_dcr_attempts
    ADD CONSTRAINT native_mcp_dcr_attempts_pkey PRIMARY KEY (team_id, generation, resource);

ALTER TABLE ONLY public.native_mcp_dcr_attempts
    ADD CONSTRAINT native_mcp_dcr_attempts_team_id_generation_application_id_key UNIQUE (team_id, generation, application_id);

ALTER TABLE ONLY public.native_mcp_delivery_reads
    ADD CONSTRAINT native_mcp_delivery_reads_pkey PRIMARY KEY (run_id, grant_id);

ALTER TABLE ONLY public.native_mcp_discovery_status
    ADD CONSTRAINT native_mcp_discovery_status_pkey PRIMARY KEY (team_id, generation, connection_id, preview_actor);

ALTER TABLE ONLY public.native_mcp_oauth_apps
    ADD CONSTRAINT native_mcp_oauth_apps_pkey PRIMARY KEY (team_id, generation, id);

ALTER TABLE ONLY public.native_mcp_oauth_grants
    ADD CONSTRAINT native_mcp_oauth_grants_pkey PRIMARY KEY (team_id, generation, connection_id, actor);

ALTER TABLE ONLY public.native_mcp_oauth_pending
    ADD CONSTRAINT native_mcp_oauth_pending_pkey PRIMARY KEY (team_id, generation, connection_id, actor);

ALTER TABLE ONLY public.native_mcp_oauth_pending
    ADD CONSTRAINT native_mcp_oauth_pending_state_digest_key UNIQUE (state_digest);

ALTER TABLE ONLY public.native_mcp_run_reads
    ADD CONSTRAINT native_mcp_run_reads_pkey PRIMARY KEY (run_id, grant_id);

ALTER TABLE ONLY public.network_policy_audit
    ADD CONSTRAINT network_policy_audit_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.paws_notification_events
    ADD CONSTRAINT paws_notification_events_pkey PRIMARY KEY (team_id, generation, subscription, event_id);

ALTER TABLE ONLY public.paws_webhook_bindings
    ADD CONSTRAINT paws_webhook_bindings_id_key UNIQUE (id);

ALTER TABLE ONLY public.paws_webhook_bindings
    ADD CONSTRAINT paws_webhook_bindings_pkey PRIMARY KEY (team_id, generation, plugin_id);

ALTER TABLE ONLY public.personal_plugin_grants
    ADD CONSTRAINT personal_plugin_grants_pkey PRIMARY KEY (team_id, workspace_generation, actor, plugin_id, connection_id);

ALTER TABLE ONLY public.personal_plugin_oauth_pending
    ADD CONSTRAINT personal_plugin_oauth_pending_pkey PRIMARY KEY (state_digest);

ALTER TABLE ONLY public.personal_plugin_write_claims
    ADD CONSTRAINT personal_plugin_write_claims_pkey PRIMARY KEY (team_id, workspace_generation, receipt);

ALTER TABLE ONLY public.personal_plugin_write_claims
    ADD CONSTRAINT personal_plugin_write_claims_resource_key UNIQUE (resource);

ALTER TABLE ONLY public.plugin_checks
    ADD CONSTRAINT plugin_checks_pkey PRIMARY KEY (team_id, plugin_id, publisher);

ALTER TABLE ONLY public.plugin_credentials
    ADD CONSTRAINT plugin_credentials_pkey PRIMARY KEY (team_id, plugin_id, connection_id, field_name);

ALTER TABLE ONLY public.plugin_grants
    ADD CONSTRAINT plugin_grants_pkey PRIMARY KEY (team_id, plugin_id, connection_id);

ALTER TABLE ONLY public.plugin_history
    ADD CONSTRAINT plugin_history_pkey PRIMARY KEY (team_id, plugin_id, revision);

ALTER TABLE ONLY public.plugin_installations
    ADD CONSTRAINT plugin_installations_pkey PRIMARY KEY (team_id, plugin_id);

ALTER TABLE ONLY public.plugin_notices
    ADD CONSTRAINT plugin_notices_pkey PRIMARY KEY (team_id, plugin_id, publisher, release, digest);

ALTER TABLE ONLY public.plugin_oauth_clients
    ADD CONSTRAINT plugin_oauth_clients_pkey PRIMARY KEY (team_id, generation, plugin_id, connection_id);

ALTER TABLE ONLY public.plugin_oauth_state
    ADD CONSTRAINT plugin_oauth_state_pkey PRIMARY KEY (state_digest);

ALTER TABLE ONLY public.plugin_pins
    ADD CONSTRAINT plugin_pins_pkey PRIMARY KEY (run_id, plugin_id);

ALTER TABLE ONLY public.plugin_provenance
    ADD CONSTRAINT plugin_provenance_pkey PRIMARY KEY (team_id, plugin_id, digest);

ALTER TABLE ONLY public.plugin_release_sources
    ADD CONSTRAINT plugin_release_sources_pkey PRIMARY KEY (team_id, plugin_id, release);

ALTER TABLE ONLY public.plugin_release_sources
    ADD CONSTRAINT plugin_release_sources_team_id_plugin_id_release_publisher__key UNIQUE (team_id, plugin_id, release, publisher, source_digest);

ALTER TABLE ONLY public.plugin_reviews
    ADD CONSTRAINT plugin_reviews_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.plugin_settings
    ADD CONSTRAINT plugin_settings_pkey PRIMARY KEY (team_id, plugin_id, connection_id);

ALTER TABLE ONLY public.plugin_setup_candidates
    ADD CONSTRAINT plugin_setup_candidates_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.plugin_setup_reads
    ADD CONSTRAINT plugin_setup_reads_pkey PRIMARY KEY (team_id, actor, window_start);

ALTER TABLE ONLY public.plugin_versions
    ADD CONSTRAINT plugin_versions_pkey PRIMARY KEY (team_id, plugin_id, digest);

ALTER TABLE ONLY public.plugin_workers
    ADD CONSTRAINT plugin_workers_pkey PRIMARY KEY (team_id, worker);

ALTER TABLE ONLY public.plugin_write_receipts
    ADD CONSTRAINT plugin_write_receipts_pkey PRIMARY KEY (team_id, receipt_id);

ALTER TABLE ONLY public.queue_inbox
    ADD CONSTRAINT queue_inbox_pkey PRIMARY KEY (team_id, generation, event_id);

ALTER TABLE ONLY public.queue_inbox
    ADD CONSTRAINT queue_inbox_team_id_generation_channel_ts_key UNIQUE (team_id, generation, channel, ts);

ALTER TABLE ONLY public.queue_plans
    ADD CONSTRAINT queue_plans_origin_run_id_key UNIQUE (origin_run_id);

ALTER TABLE ONLY public.queue_plans
    ADD CONSTRAINT queue_plans_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.queue_runs
    ADD CONSTRAINT queue_runs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.queue_runs
    ADD CONSTRAINT queue_runs_team_id_generation_channel_ts_key UNIQUE (team_id, generation, channel, ts);

ALTER TABLE ONLY public.queue_threads
    ADD CONSTRAINT queue_threads_history_version_key UNIQUE (history_version);

ALTER TABLE ONLY public.queue_threads
    ADD CONSTRAINT queue_threads_pkey PRIMARY KEY (team_id, generation, channel, root, scope_revision);

ALTER TABLE ONLY public.queue_threads
    ADD CONSTRAINT queue_threads_project_version_key UNIQUE (project_version);

ALTER TABLE ONLY public.slack_thread_status
    ADD CONSTRAINT slack_thread_status_pkey PRIMARY KEY (team_id, generation, channel, root);

ALTER TABLE ONLY public.thread_turns
    ADD CONSTRAINT thread_turns_pkey PRIMARY KEY (team_id, generation, channel, root, scope_revision, seq);

ALTER TABLE ONLY public.thread_turns
    ADD CONSTRAINT thread_turns_run_id_key UNIQUE (run_id);

ALTER TABLE ONLY public.thread_turns
    ADD CONSTRAINT thread_turns_team_id_generation_channel_root_scope_revision_key UNIQUE (team_id, generation, channel, root, scope_revision, ts);

ALTER TABLE ONLY public.thread_wakes
    ADD CONSTRAINT thread_wakes_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.visual_artifacts
    ADD CONSTRAINT visual_artifacts_handle_key UNIQUE (handle);

ALTER TABLE ONLY public.visual_artifacts
    ADD CONSTRAINT visual_artifacts_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.visual_artifacts
    ADD CONSTRAINT visual_artifacts_run_id_key UNIQUE (run_id);

ALTER TABLE ONLY public.workspace_network_rules
    ADD CONSTRAINT workspace_network_rules_pkey PRIMARY KEY (team_id, generation, origin);

ALTER TABLE ONLY public.workspace
    ADD CONSTRAINT workspace_pkey PRIMARY KEY (team_id);

CREATE INDEX channel_behavior_audit_channel ON public.channel_behavior_audit USING btree (team_id, generation, channel, created_at DESC);

CREATE INDEX dashboard_login_expiry ON public.dashboard_login USING btree (expires_at);

CREATE INDEX dashboard_session_actor ON public.dashboard_session USING btree (team_id, actor);

CREATE INDEX dashboard_session_expiry ON public.dashboard_session USING btree (expires_at);

CREATE INDEX handoff_continuations ON public.handoff_destinations USING btree (channel, root, target_revision) WHERE (continuing AND (reply_ts IS NOT NULL));

CREATE INDEX image_generations_channel ON public.image_generations USING btree (team_id, generation, channel, created_at);

CREATE INDEX mcp_context_expiry ON public.mcp_context USING btree (expires_at);

CREATE INDEX mcp_context_recent ON public.mcp_context USING btree (kind, created_at DESC);

CREATE INDEX mcp_context_run ON public.mcp_context USING btree (run_id, plugin_id);

CREATE UNIQUE INDEX mcp_skill_snapshots_active_uri ON public.mcp_skill_snapshots USING btree (team_id, generation, plugin_id, uri) WHERE ((approved_at IS NOT NULL) AND (revoked_at IS NULL));

CREATE INDEX mcp_skill_snapshots_team ON public.mcp_skill_snapshots USING btree (team_id, generation, plugin_id);

CREATE UNIQUE INDEX mcp_ticket_once ON public.queue_runs USING btree (mcp_ticket) WHERE (mcp_ticket IS NOT NULL);

CREATE INDEX memory_dm_receipts_expiration ON public.memory_dm_receipts USING btree (expires_at);

CREATE INDEX native_mcp_channel_reads_approval ON public.native_mcp_channel_reads USING btree (approval_id);

CREATE INDEX native_mcp_grants_by_app ON public.native_mcp_oauth_grants USING btree (team_id, generation, app_id);

CREATE INDEX native_mcp_pending_by_app ON public.native_mcp_oauth_pending USING btree (team_id, generation, app_id);

CREATE INDEX native_mcp_pending_by_session ON public.native_mcp_oauth_pending USING btree (session_id);

CREATE INDEX native_mcp_run_reads_grant ON public.native_mcp_run_reads USING btree (grant_id);

CREATE INDEX network_policy_audit_scope ON public.network_policy_audit USING btree (team_id, generation, channel, created_at DESC);

CREATE INDEX paws_notification_answered ON public.paws_notification_events USING btree (team_id, generation, subscription, issue_id, scope_tag, question_id) WHERE (kind = 'question.answered'::text);

CREATE INDEX paws_notification_pending ON public.paws_notification_events USING btree (team_id, generation, subscription, retry_at, expires_at) WHERE (state = 'pending'::text);

CREATE INDEX pending_summary ON public.queue_threads USING btree (team_id, generation, summary_until) WHERE (summary_run IS NOT NULL);

CREATE INDEX personal_plugin_oauth_pending_expiry ON public.personal_plugin_oauth_pending USING btree (expires_at);

CREATE INDEX plugin_oauth_state_expiry ON public.plugin_oauth_state USING btree (expires_at);

CREATE INDEX plugin_setup_candidates_session ON public.plugin_setup_candidates USING btree (team_id, session_id);

CREATE INDEX plugin_versions_release_lookup ON public.plugin_versions USING btree (team_id, plugin_id, release);

CREATE INDEX plugin_write_receipts_open ON public.plugin_write_receipts USING btree (team_id) WHERE (status = ANY (ARRAY['started'::text, 'uncertain'::text]));

CREATE INDEX queue_admission ON public.queue_runs USING btree (team_id, generation, channel, root, scope_revision, cutoff) WHERE ((stage = 'read'::text) AND (NOT admitted));

CREATE INDEX queue_approval_due ON public.queue_runs USING btree (team_id, generation, proposal_until, id) WHERE ((stage = 'sent'::text) AND (consumed_at IS NULL) AND (proposal IS NOT NULL));

CREATE INDEX queue_approval_interrupted ON public.queue_runs USING btree (team_id, generation, lease_until) WHERE ((stage = 'read'::text) AND (edit_version = 1));

CREATE INDEX queue_claimed ON public.queue_runs USING btree (team_id, generation, claimed_at) WHERE (claimed_at IS NOT NULL);

CREATE INDEX queue_expiration ON public.queue_runs USING btree (expires_at);

CREATE INDEX queue_history ON public.queue_runs USING btree (team_id, generation, channel, root, scope_revision, reply_seq DESC);

CREATE INDEX queue_inbox_age ON public.queue_inbox USING btree (received_at);

CREATE INDEX queue_inbox_refusals ON public.queue_inbox USING btree (team_id, generation, received_at) WHERE (refusal IS NOT NULL);

CREATE UNIQUE INDEX queue_part_id ON public.queue_runs USING btree (part_id) WHERE (part_id IS NOT NULL);

CREATE INDEX queue_plans_due ON public.queue_plans USING btree (team_id, generation, ready_at);

CREATE INDEX queue_plans_expiry ON public.queue_plans USING btree (expires_at);

CREATE INDEX queue_ready ON public.queue_runs USING btree (team_id, generation, ready_at) WHERE (stage = ANY (ARRAY['read'::text, 'send'::text, 'reconcile'::text]));

CREATE INDEX queue_watch_due ON public.queue_runs USING btree (next_poll) WHERE (next_poll IS NOT NULL);

CREATE INDEX thread_boundary ON public.thread_turns USING btree (team_id, generation, channel, root, scope_revision, expires_at);

CREATE INDEX thread_expiration ON public.thread_turns USING btree (team_id, expires_at);

CREATE INDEX thread_projects ON public.queue_threads USING btree (team_id, generation, channel) WHERE (project_state IS NOT NULL);

CREATE INDEX thread_wakes_due ON public.thread_wakes USING btree (team_id, generation, due_at);

CREATE INDEX visual_artifacts_expiration ON public.visual_artifacts USING btree (expires_at);

CREATE INDEX visual_artifacts_parent ON public.visual_artifacts USING btree (parent);

CREATE TRIGGER bound_run BEFORE INSERT OR UPDATE OF received_at, expires_at ON public.queue_runs FOR EACH ROW EXECUTE FUNCTION public.hoot_bound_run();

CREATE TRIGGER channel_settings_legacy_grants AFTER INSERT OR UPDATE ON public.channel_settings FOR EACH ROW EXECUTE FUNCTION public.hoot_legacy_grants_trigger();

CREATE TRIGGER clear_mcp_pause BEFORE UPDATE OF stage ON public.queue_runs FOR EACH ROW WHEN (((old.mcp_ticket IS NOT NULL) AND (new.stage <> 'read'::text))) EXECUTE FUNCTION public.clear_mcp_pause();

CREATE TRIGGER drop_stale_native_mcp_connections AFTER UPDATE OF generation ON public.workspace FOR EACH ROW WHEN ((old.generation IS DISTINCT FROM new.generation)) EXECUTE FUNCTION public.drop_stale_native_mcp_connections();

CREATE TRIGGER drop_stale_native_mcp_oauth_apps AFTER UPDATE OF generation ON public.workspace FOR EACH ROW WHEN ((old.generation IS DISTINCT FROM new.generation)) EXECUTE FUNCTION public.drop_stale_native_mcp_oauth_apps();

CREATE TRIGGER fence_summary BEFORE UPDATE ON public.queue_threads FOR EACH ROW EXECUTE FUNCTION public.hoot_fence_summary();

CREATE TRIGGER hoot_pin_native_mcp_reads AFTER INSERT ON public.queue_runs FOR EACH ROW EXECUTE FUNCTION public.hoot_pin_native_mcp_reads();

CREATE TRIGGER hoot_queue_notify AFTER INSERT OR UPDATE OF revision, ready_at ON public.queue_plans FOR EACH ROW EXECUTE FUNCTION public.hoot_queue_notify();

CREATE TRIGGER hoot_queue_notify AFTER INSERT OR UPDATE OF stage, ready_at, admitted, edit_version, mcp_ticket ON public.queue_runs FOR EACH ROW EXECUTE FUNCTION public.hoot_queue_notify();

CREATE TRIGGER hoot_queue_notify AFTER INSERT ON public.thread_wakes FOR EACH ROW EXECUTE FUNCTION public.hoot_queue_notify();

CREATE TRIGGER immutable_history BEFORE DELETE OR UPDATE ON public.plugin_history FOR EACH ROW EXECUTE FUNCTION public.hoot_immutable_plugin();

CREATE TRIGGER immutable_plugin_release_source BEFORE DELETE OR UPDATE ON public.plugin_release_sources FOR EACH ROW EXECUTE FUNCTION public.hoot_immutable_plugin();

CREATE TRIGGER immutable_provenance BEFORE DELETE OR UPDATE ON public.plugin_provenance FOR EACH ROW EXECUTE FUNCTION public.hoot_immutable_plugin();

CREATE TRIGGER immutable_release BEFORE DELETE OR UPDATE ON public.plugin_versions FOR EACH ROW EXECUTE FUNCTION public.hoot_immutable_plugin();

CREATE TRIGGER invalidate_history AFTER DELETE OR UPDATE OF expires_at ON public.thread_turns FOR EACH ROW EXECUTE FUNCTION public.hoot_invalidate_history();

CREATE TRIGGER pin_plugin_release_source BEFORE INSERT ON public.plugin_versions FOR EACH ROW EXECUTE FUNCTION public.hoot_pin_plugin_release_source();

CREATE TRIGGER pin_plugins AFTER INSERT ON public.queue_runs FOR EACH ROW EXECUTE FUNCTION public.hoot_pin_plugins();

CREATE TRIGGER queue_runs_grants BEFORE INSERT ON public.queue_runs FOR EACH ROW EXECUTE FUNCTION public.hoot_run_grants();

CREATE TRIGGER restrict_turn AFTER UPDATE OF recalled, admitted, proposal, edit_of, watch_parent, stage ON public.queue_runs FOR EACH ROW WHEN (((old.stage = 'sent'::text) AND ((new.recalled <> '[]'::jsonb) OR (NOT new.admitted) OR (new.proposal IS NOT NULL) OR (new.edit_of IS NOT NULL) OR (new.watch_parent IS NOT NULL) OR (new.stage <> 'sent'::text)))) EXECUTE FUNCTION public.hoot_restrict_turn();

CREATE TRIGGER workspace_legacy_grants AFTER INSERT OR UPDATE ON public.workspace FOR EACH ROW EXECUTE FUNCTION public.hoot_legacy_grants_trigger();

ALTER TABLE ONLY public.audit_log
    ADD CONSTRAINT audit_log_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.channel_action_runs
    ADD CONSTRAINT channel_action_runs_run_id_fkey FOREIGN KEY (run_id) REFERENCES public.queue_runs(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.channel_behavior_audit
    ADD CONSTRAINT channel_behavior_audit_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.channel_grants
    ADD CONSTRAINT channel_grants_team_id_generation_channel_fkey FOREIGN KEY (team_id, generation, channel) REFERENCES public.channel_settings(team_id, generation, channel) ON DELETE CASCADE;

ALTER TABLE ONLY public.channel_invitations
    ADD CONSTRAINT channel_invitations_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.channel_network_rules
    ADD CONSTRAINT channel_network_rules_team_id_generation_channel_fkey FOREIGN KEY (team_id, generation, channel) REFERENCES public.channel_settings(team_id, generation, channel) ON DELETE CASCADE;

ALTER TABLE ONLY public.channel_settings
    ADD CONSTRAINT channel_settings_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.connection_credentials
    ADD CONSTRAINT connection_credentials_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.dashboard_admin
    ADD CONSTRAINT dashboard_admin_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.dashboard_owner(team_id);

ALTER TABLE ONLY public.dashboard_login
    ADD CONSTRAINT dashboard_login_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.dashboard_owner
    ADD CONSTRAINT dashboard_owner_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.dashboard_session
    ADD CONSTRAINT dashboard_session_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.handoff_destinations
    ADD CONSTRAINT handoff_destinations_run_id_fkey FOREIGN KEY (run_id) REFERENCES public.queue_runs(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.handoff_selections
    ADD CONSTRAINT handoff_selections_run_id_fkey FOREIGN KEY (run_id) REFERENCES public.queue_runs(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.linear_paws_notification_origins
    ADD CONSTRAINT linear_paws_notification_origins_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.mcp_context
    ADD CONSTRAINT mcp_context_run_id_plugin_id_fkey FOREIGN KEY (run_id, plugin_id) REFERENCES public.plugin_pins(run_id, plugin_id) ON DELETE CASCADE;

ALTER TABLE ONLY public.mcp_skill_snapshots
    ADD CONSTRAINT mcp_skill_snapshots_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.mcp_tool_catalog_approvals
    ADD CONSTRAINT mcp_tool_catalog_approvals_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.memory_changes
    ADD CONSTRAINT memory_changes_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.memory_dm_receipts
    ADD CONSTRAINT memory_dm_receipts_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.memory_documents
    ADD CONSTRAINT memory_documents_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.native_mcp_catalog_approvals
    ADD CONSTRAINT native_mcp_catalog_approvals_team_id_generation_connection_fkey FOREIGN KEY (team_id, generation, connection_id) REFERENCES public.native_mcp_connections(team_id, generation, id) ON DELETE CASCADE;

ALTER TABLE ONLY public.native_mcp_channel_reads
    ADD CONSTRAINT native_mcp_channel_reads_approval_id_fkey FOREIGN KEY (approval_id) REFERENCES public.native_mcp_catalog_approvals(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.native_mcp_channel_reads
    ADD CONSTRAINT native_mcp_channel_reads_team_id_generation_channel_fkey FOREIGN KEY (team_id, generation, channel) REFERENCES public.channel_settings(team_id, generation, channel) ON DELETE CASCADE;

ALTER TABLE ONLY public.native_mcp_connections
    ADD CONSTRAINT native_mcp_connections_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id) ON DELETE CASCADE;

ALTER TABLE ONLY public.native_mcp_dcr_attempts
    ADD CONSTRAINT native_mcp_dcr_attempts_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id) ON DELETE CASCADE;

ALTER TABLE ONLY public.native_mcp_delivery_reads
    ADD CONSTRAINT native_mcp_delivery_reads_run_id_fkey FOREIGN KEY (run_id) REFERENCES public.queue_runs(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.native_mcp_discovery_status
    ADD CONSTRAINT native_mcp_discovery_status_team_id_generation_connection__fkey FOREIGN KEY (team_id, generation, connection_id) REFERENCES public.native_mcp_connections(team_id, generation, id) ON DELETE CASCADE;

ALTER TABLE ONLY public.native_mcp_oauth_apps
    ADD CONSTRAINT native_mcp_oauth_apps_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id) ON DELETE CASCADE;

ALTER TABLE ONLY public.native_mcp_oauth_grants
    ADD CONSTRAINT native_mcp_oauth_grants_team_id_generation_app_id_fkey FOREIGN KEY (team_id, generation, app_id) REFERENCES public.native_mcp_oauth_apps(team_id, generation, id) ON DELETE CASCADE;

ALTER TABLE ONLY public.native_mcp_oauth_grants
    ADD CONSTRAINT native_mcp_oauth_grants_team_id_generation_connection_id_fkey FOREIGN KEY (team_id, generation, connection_id) REFERENCES public.native_mcp_connections(team_id, generation, id) ON DELETE CASCADE;

ALTER TABLE ONLY public.native_mcp_oauth_pending
    ADD CONSTRAINT native_mcp_oauth_pending_session_id_fkey FOREIGN KEY (session_id) REFERENCES public.dashboard_session(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.native_mcp_oauth_pending
    ADD CONSTRAINT native_mcp_oauth_pending_team_id_generation_app_id_fkey FOREIGN KEY (team_id, generation, app_id) REFERENCES public.native_mcp_oauth_apps(team_id, generation, id) ON DELETE CASCADE;

ALTER TABLE ONLY public.native_mcp_oauth_pending
    ADD CONSTRAINT native_mcp_oauth_pending_team_id_generation_connection_id_fkey FOREIGN KEY (team_id, generation, connection_id) REFERENCES public.native_mcp_connections(team_id, generation, id) ON DELETE CASCADE;

ALTER TABLE ONLY public.native_mcp_run_reads
    ADD CONSTRAINT native_mcp_run_reads_grant_id_fkey FOREIGN KEY (grant_id) REFERENCES public.native_mcp_channel_reads(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.native_mcp_run_reads
    ADD CONSTRAINT native_mcp_run_reads_run_id_fkey FOREIGN KEY (run_id) REFERENCES public.queue_runs(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.network_policy_audit
    ADD CONSTRAINT network_policy_audit_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.paws_notification_events
    ADD CONSTRAINT paws_notification_events_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.paws_webhook_bindings
    ADD CONSTRAINT paws_webhook_bindings_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.personal_plugin_grants
    ADD CONSTRAINT personal_plugin_grants_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.personal_plugin_oauth_pending
    ADD CONSTRAINT personal_plugin_oauth_pending_browser_session_fkey FOREIGN KEY (browser_session) REFERENCES public.dashboard_session(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.personal_plugin_oauth_pending
    ADD CONSTRAINT personal_plugin_oauth_pending_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.personal_plugin_write_claims
    ADD CONSTRAINT personal_plugin_write_claims_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.plugin_checks
    ADD CONSTRAINT plugin_checks_team_id_plugin_id_fkey FOREIGN KEY (team_id, plugin_id) REFERENCES public.plugin_installations(team_id, plugin_id);

ALTER TABLE ONLY public.plugin_credentials
    ADD CONSTRAINT plugin_credentials_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.plugin_grants
    ADD CONSTRAINT plugin_grants_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.plugin_history
    ADD CONSTRAINT plugin_history_team_id_plugin_id_digest_fkey FOREIGN KEY (team_id, plugin_id, digest) REFERENCES public.plugin_versions(team_id, plugin_id, digest);

ALTER TABLE ONLY public.plugin_installations
    ADD CONSTRAINT plugin_installations_team_id_plugin_id_digest_fkey FOREIGN KEY (team_id, plugin_id, digest) REFERENCES public.plugin_versions(team_id, plugin_id, digest);

ALTER TABLE ONLY public.plugin_notices
    ADD CONSTRAINT plugin_notices_team_id_plugin_id_publisher_fkey FOREIGN KEY (team_id, plugin_id, publisher) REFERENCES public.plugin_checks(team_id, plugin_id, publisher);

ALTER TABLE ONLY public.plugin_oauth_clients
    ADD CONSTRAINT plugin_oauth_clients_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.plugin_oauth_state
    ADD CONSTRAINT plugin_oauth_state_session_id_fkey FOREIGN KEY (session_id) REFERENCES public.dashboard_session(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.plugin_oauth_state
    ADD CONSTRAINT plugin_oauth_state_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.plugin_pins
    ADD CONSTRAINT plugin_pins_run_id_fkey FOREIGN KEY (run_id) REFERENCES public.queue_runs(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.plugin_pins
    ADD CONSTRAINT plugin_pins_team_id_plugin_id_digest_fkey FOREIGN KEY (team_id, plugin_id, digest) REFERENCES public.plugin_versions(team_id, plugin_id, digest);

ALTER TABLE ONLY public.plugin_provenance
    ADD CONSTRAINT plugin_provenance_team_id_plugin_id_digest_fkey FOREIGN KEY (team_id, plugin_id, digest) REFERENCES public.plugin_versions(team_id, plugin_id, digest) DEFERRABLE INITIALLY DEFERRED;

ALTER TABLE ONLY public.plugin_release_sources
    ADD CONSTRAINT plugin_release_sources_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.plugin_reviews
    ADD CONSTRAINT plugin_reviews_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.plugin_settings
    ADD CONSTRAINT plugin_settings_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.plugin_setup_candidates
    ADD CONSTRAINT plugin_setup_candidates_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.plugin_setup_reads
    ADD CONSTRAINT plugin_setup_reads_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.plugin_versions
    ADD CONSTRAINT plugin_versions_source_identity FOREIGN KEY (team_id, plugin_id, release, publisher, release_source_digest) REFERENCES public.plugin_release_sources(team_id, plugin_id, release, publisher, source_digest);

ALTER TABLE ONLY public.plugin_versions
    ADD CONSTRAINT plugin_versions_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.plugin_workers
    ADD CONSTRAINT plugin_workers_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.plugin_write_receipts
    ADD CONSTRAINT plugin_write_receipts_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

ALTER TABLE ONLY public.queue_runs
    ADD CONSTRAINT queue_runs_team_id_generation_channel_root_scope_revision_fkey FOREIGN KEY (team_id, generation, channel, root, scope_revision) REFERENCES public.queue_threads(team_id, generation, channel, root, scope_revision);

ALTER TABLE ONLY public.thread_turns
    ADD CONSTRAINT thread_turns_team_id_generation_channel_root_scope_revisio_fkey FOREIGN KEY (team_id, generation, channel, root, scope_revision) REFERENCES public.queue_threads(team_id, generation, channel, root, scope_revision);

ALTER TABLE ONLY public.thread_wakes
    ADD CONSTRAINT thread_wakes_team_id_generation_channel_root_scope_revisio_fkey FOREIGN KEY (team_id, generation, channel, root, scope_revision) REFERENCES public.queue_threads(team_id, generation, channel, root, scope_revision) ON DELETE CASCADE;

ALTER TABLE ONLY public.visual_artifacts
    ADD CONSTRAINT visual_artifacts_parent_fkey FOREIGN KEY (parent) REFERENCES public.visual_artifacts(id) ON DELETE SET NULL;

ALTER TABLE ONLY public.visual_artifacts
    ADD CONSTRAINT visual_artifacts_run_id_fkey FOREIGN KEY (run_id) REFERENCES public.queue_runs(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.workspace_network_rules
    ADD CONSTRAINT workspace_network_rules_team_id_fkey FOREIGN KEY (team_id) REFERENCES public.workspace(team_id);

REVOKE ALL ON FUNCTION public.drop_stale_native_mcp_connections() FROM PUBLIC;

REVOKE ALL ON FUNCTION public.drop_stale_native_mcp_oauth_apps() FROM PUBLIC;

REVOKE ALL ON FUNCTION public.hoot_configured_mcp_origins(target_team text, target_generation bigint) FROM PUBLIC;

REVOKE ALL ON FUNCTION public.hoot_expire_audit_log(keep_days integer, batch integer) FROM PUBLIC;

REVOKE ALL ON FUNCTION public.hoot_native_mcp_delivery_read(attempt uuid, claim uuid) FROM PUBLIC;

REVOKE ALL ON FUNCTION public.hoot_native_mcp_live_read(attempt uuid, claim uuid, phase text, expected_grant uuid, with_headers boolean) FROM PUBLIC;

REVOKE ALL ON FUNCTION public.hoot_native_mcp_live_write(attempt uuid, claim uuid, expected_grant uuid, with_headers boolean) FROM PUBLIC;

REVOKE ALL ON FUNCTION public.hoot_native_mcp_recent_tools(attempt uuid, claim uuid, selected uuid) FROM PUBLIC;

REVOKE ALL ON FUNCTION public.hoot_native_mcp_record_read(attempt uuid, claim uuid, selected uuid) FROM PUBLIC;

REVOKE ALL ON FUNCTION public.hoot_native_mcp_record_tool(attempt uuid, claim uuid, selected uuid, tool_hash text) FROM PUBLIC;

REVOKE ALL ON FUNCTION public.hoot_pin_native_mcp_reads() FROM PUBLIC;

REVOKE ALL ON FUNCTION public.hoot_pin_plugin_release_source() FROM PUBLIC;

REVOKE ALL ON FUNCTION public.hoot_queue_notify() FROM PUBLIC;

RESET check_function_bodies;
