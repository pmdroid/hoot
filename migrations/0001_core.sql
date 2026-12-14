CREATE TABLE workspace (
    team_id text PRIMARY KEY,
    generation bigint NOT NULL CHECK (generation > 0),
    active boolean NOT NULL DEFAULT false,
    channel text NOT NULL DEFAULT '',
    scope_revision bigint NOT NULL DEFAULT 0,
    model_revision bigint NOT NULL DEFAULT 0,
    model text NOT NULL DEFAULT '',
    tools boolean NOT NULL DEFAULT false,
    org text NOT NULL DEFAULT '',
    project text NOT NULL DEFAULT '',
    project_id text NOT NULL DEFAULT '',
    environment text NOT NULL DEFAULT '',
    revision bigint NOT NULL DEFAULT 0
);

-- Store IDs and fixed action codes only. No prompts or connector payloads.
CREATE TABLE audit_log (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    team_id text NOT NULL REFERENCES workspace,
    actor text NOT NULL,
    action text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
