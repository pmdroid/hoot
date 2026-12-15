-- Confirmed cloud agent runs. A row is inserted before the paid start request
-- and keyed by the consumed proposal, so concurrent confirmations, queue
-- retries and replicas can never send a second launch for one approval.
-- Reads are scoped to the requester's thread and the credential revision
-- that launched the task, so rotation or removal hides earlier tasks.
CREATE TABLE agent_tasks (
    id uuid PRIMARY KEY,
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    scope_revision bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    actor text NOT NULL,
    provider text NOT NULL CHECK (provider ~ '^[a-z][a-z0-9_]{0,47}$'),
    credential_revision bigint NOT NULL CHECK (credential_revision > 0),
    proposal uuid NOT NULL,
    target text NOT NULL,
    prompt_sha256 text NOT NULL CHECK (prompt_sha256 ~ '^[0-9a-f]{64}$'),
    -- The task ID people see: the first placeholder of the first status path.
    remote_id text CHECK (remote_id ~ '^[A-Za-z0-9_-]{1,128}$'),
    -- Every remote ID the contract's status paths need, such as an agent
    -- and a run. Set together with remote_id.
    remote_ids jsonb CHECK (jsonb_typeof(remote_ids) = 'object'),
    -- launching: inserted, request not yet answered. unknown: the start
    -- request may have succeeded. rejected: the provider refused it.
    status text NOT NULL CHECK (status IN
        ('launching','unknown','rejected','queued','running','waiting','completed',
         'failed','cancelled')),
    CHECK ((remote_id IS NULL) = (remote_ids IS NULL)),
    summary text NOT NULL DEFAULT '' CHECK (length(summary) <= 1500),
    link text NOT NULL DEFAULT '' CHECK (length(link) <= 512),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (team_id, proposal),
    UNIQUE (team_id, provider, remote_id)
);

CREATE INDEX agent_tasks_latest ON agent_tasks
    (team_id, generation, channel, root, actor, provider, credential_revision, created_at DESC);

-- A saved cloud agent setup binds its connection to one Slack channel and
-- one target. The host writes this row in the same transaction as the Apps
-- save (PAS-3916) and deletes it on disconnect. Nothing else writes it.
CREATE TABLE agent_bindings (
    team_id text NOT NULL REFERENCES workspace,
    plugin_id text NOT NULL CHECK (plugin_id ~ '^[a-z][a-z0-9_]{0,47}$'),
    connection_id text NOT NULL CHECK (connection_id ~ '^[a-z][a-z0-9_-]{0,47}$'),
    channel text NOT NULL,
    target text NOT NULL CHECK (length(target) BETWEEN 1 AND 256),
    -- The plugin_settings revision. Rotation and every other save bump it.
    revision bigint NOT NULL CHECK (revision > 0),
    PRIMARY KEY (team_id, plugin_id, connection_id)
);

-- Derive the `agents` grants of every binding for the bound channel's
-- current scope, so tools, policy and run snapshots read them like any other
-- plugin grant (PAS-3920). The admin who saved the setup picked the channel
-- from Hoot's approved channels, which is the approval. A paused or removed
-- channel has no grant. Grants follow scope changes, and a changed target or
-- revision replaces them, so runs admitted earlier are denied.
CREATE FUNCTION hoot_sync_agent_grants(p_team text) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM channel_grants
     WHERE team_id = p_team AND origin = 'plugin' AND 'agents' = ANY (capabilities);
    INSERT INTO channel_grants (team_id, generation, channel, scope_revision, plugin_id,
        connection_id, operation, resource, capabilities, connection_revision, approved, origin)
    SELECT c.team_id, c.generation, c.channel, c.scope_revision, b.plugin_id, b.connection_id,
           o.operation, jsonb_build_object('target', b.target), ARRAY['agents'], b.revision,
           true, 'plugin'
      FROM agent_bindings b
      JOIN workspace w ON w.team_id = b.team_id
      JOIN channel_settings c
        ON c.team_id = w.team_id AND c.generation = w.generation AND c.channel = b.channel
       AND c.active
     CROSS JOIN (VALUES ('read'), ('write')) AS o(operation)
     WHERE b.team_id = p_team;
END
$$;

CREATE FUNCTION hoot_agent_grants_trigger() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM hoot_sync_agent_grants(COALESCE(NEW.team_id, OLD.team_id));
    RETURN NULL;
END
$$;

CREATE TRIGGER agent_bindings_grants AFTER INSERT OR UPDATE OR DELETE ON agent_bindings
    FOR EACH ROW EXECUTE FUNCTION hoot_agent_grants_trigger();
CREATE TRIGGER channel_settings_agent_grants AFTER INSERT OR UPDATE ON channel_settings
    FOR EACH ROW EXECUTE FUNCTION hoot_agent_grants_trigger();
