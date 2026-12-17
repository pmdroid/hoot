-- Optional admin-only outbound destination restrictions. Empty rule sets mean
-- the approved plugin operations remain unrestricted.
ALTER TABLE workspace ADD COLUMN network_revision bigint NOT NULL DEFAULT 1;
ALTER TABLE channel_settings ADD COLUMN network_revision bigint NOT NULL DEFAULT 1;

CREATE TABLE workspace_network_rules (
    team_id text NOT NULL REFERENCES workspace(team_id),
    generation bigint NOT NULL,
    origin text NOT NULL CHECK (origin ~ '^https://[a-z0-9.-]+(:[0-9]{1,5})?$'),
    PRIMARY KEY (team_id, generation, origin)
);

CREATE TABLE channel_network_rules (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    origin text NOT NULL CHECK (origin ~ '^https://[a-z0-9.-]+(:[0-9]{1,5})?$'),
    PRIMARY KEY (team_id, generation, channel, origin),
    FOREIGN KEY (team_id, generation, channel)
        REFERENCES channel_settings(team_id, generation, channel) ON DELETE CASCADE
);

CREATE TABLE network_policy_audit (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    team_id text NOT NULL REFERENCES workspace(team_id),
    generation bigint NOT NULL,
    channel text,
    actor text NOT NULL,
    revision bigint NOT NULL,
    outcome text NOT NULL CHECK (outcome IN ('allowed','denied','updated')),
    reason text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX network_policy_audit_scope
    ON network_policy_audit(team_id, generation, channel, created_at DESC);
