-- Who changed a channel's MEMORY.md, when and how. No document text is kept
-- here: only the revision, the Slack user, the path the change took and the
-- body size before and after. Private DM documents are not recorded.
CREATE TABLE memory_changes (
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    scope_key bytea NOT NULL CHECK (octet_length(scope_key) = 32),
    revision bigint NOT NULL CHECK (revision > 0 AND revision <= 9007199254740991),
    actor text NOT NULL,
    -- dashboard: a member saved the document in the dashboard.
    -- approved_draft: Hoot drafted the change and the requester approved it in Slack.
    source text NOT NULL CHECK (source IN ('dashboard','approved_draft')),
    kind text NOT NULL CHECK (kind IN ('replace','append','edit')),
    bytes_before integer NOT NULL CHECK (bytes_before BETWEEN 0 AND 16384),
    bytes_after integer NOT NULL CHECK (bytes_after BETWEEN 0 AND 16384),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (team_id, generation, scope_key, revision)
);
