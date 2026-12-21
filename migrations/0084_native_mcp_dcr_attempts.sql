-- A timed-out public registration may have created a client. Preserve the
-- claim until this workspace installation ends; never repost automatically.
CREATE TABLE native_mcp_dcr_attempts (
    team_id text NOT NULL REFERENCES workspace ON DELETE CASCADE,
    generation bigint NOT NULL CHECK (generation > 0),
    resource text NOT NULL CHECK (resource LIKE 'https://%' AND octet_length(resource) <= 1024),
    application_id uuid NOT NULL,
    registration_endpoint text NOT NULL
      CHECK (registration_endpoint LIKE 'https://%' AND octet_length(registration_endpoint) <= 2048),
    attempted_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY(team_id,generation,resource),
    UNIQUE(team_id,generation,application_id)
);
