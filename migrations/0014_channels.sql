-- workspace.scope_revision allocates a unique scope for each activation.
-- No two channels can use the same credential grant or thread history.
CREATE TABLE channel_settings (
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    channel text NOT NULL,
    name text NOT NULL,
    active boolean NOT NULL,
    scope_revision bigint NOT NULL,
    reply_mode text NOT NULL CHECK (reply_mode IN ('mentions','threads','smart','all')),
    pending_sources text[] NOT NULL DEFAULT '{}' CHECK (pending_sources <@ ARRAY['linear','datadog','sentry','github']),
    PRIMARY KEY (team_id,generation,channel),
    UNIQUE (team_id,generation,scope_revision)
);
INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode,pending_sources)
 SELECT team_id,generation,channel,channel,active,scope_revision,reply_mode,pending_sources
 FROM workspace WHERE channel <> '';

CREATE VIEW channel_workspace AS
 SELECT w.team_id,w.generation,w.active AND c.active AS active,c.channel,c.scope_revision,
        w.model_revision,w.model,w.tools,w.org,w.project,w.project_id,w.environment,w.revision,
        w.linear_scope,w.linear_oauth,w.linear_writes,c.reply_mode,w.github_owner,w.datadog_site,c.pending_sources
 FROM workspace w JOIN channel_settings c USING(team_id,generation);

-- Persist before acknowledging Socket Mode. Claim once before chat.postMessage.
CREATE TABLE channel_invitations (
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    channel text NOT NULL,
    event_id text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    claimed boolean NOT NULL DEFAULT false,
    PRIMARY KEY(team_id,generation,event_id)
);
