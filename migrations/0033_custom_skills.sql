-- Admin-authored reusable Markdown skills scoped to the workspace (channel = '')
-- or to one Slack channel. Bodies are sealed with XChaCha20-Poly1305.
CREATE TABLE public.custom_skills (
    id uuid PRIMARY KEY,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL DEFAULT '',
    name text NOT NULL,
    description text NOT NULL,
    sha256 text NOT NULL,
    bytes integer NOT NULL,
    key_id text NOT NULL,
    sealed_body bytea NOT NULL,
    enabled boolean NOT NULL DEFAULT true,
    revision bigint NOT NULL DEFAULT 1,
    created_by text NOT NULL,
    updated_by text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    UNIQUE (team_id, generation, channel, name)
);

CREATE INDEX custom_skills_scope_idx
    ON public.custom_skills (team_id, generation, channel, enabled);
