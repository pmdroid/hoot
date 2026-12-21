-- A committed row spends a provider write attempt, even if Hoot crashes
-- before sending the request or loses the response. Retries may only look up
-- the original resource, never submit another write.
CREATE TABLE personal_plugin_write_claims (
    team_id text NOT NULL REFERENCES workspace(team_id),
    workspace_generation bigint NOT NULL,
    receipt uuid NOT NULL,
    actor text NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    connection_revision bigint NOT NULL CHECK (connection_revision > 0),
    grant_generation bigint NOT NULL CHECK (grant_generation > 0),
    operation_digest char(64) NOT NULL CHECK (operation_digest ~ '^[0-9a-f]{64}$'),
    resource uuid NOT NULL UNIQUE,
    PRIMARY KEY(team_id, workspace_generation, receipt)
);
