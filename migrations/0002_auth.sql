-- Ownership survives bot reinstallation. Only browser sessions and pending
-- authorizations belong to a particular installation generation.
CREATE TABLE dashboard_owner (
    team_id text PRIMARY KEY REFERENCES workspace(team_id),
    actor text NOT NULL,
    name text NOT NULL,
    claimed_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE dashboard_admin (
    team_id text REFERENCES dashboard_owner(team_id),
    actor text NOT NULL,
    name text NOT NULL,
    PRIMARY KEY (team_id, actor)
);

CREATE TABLE dashboard_login (
    challenge text PRIMARY KEY,
    nonce text NOT NULL,
    team_id text NOT NULL REFERENCES workspace(team_id),
    generation bigint NOT NULL,
    expires_at timestamptz NOT NULL DEFAULT now() + interval '5 minutes'
);

CREATE TABLE dashboard_session (
    id text PRIMARY KEY,
    actor text NOT NULL,
    team_id text NOT NULL REFERENCES workspace(team_id),
    team_name text NOT NULL,
    generation bigint NOT NULL,
    signed_in_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL DEFAULT now() + interval '1 hour'
);

CREATE INDEX dashboard_session_actor ON dashboard_session(team_id,actor);
CREATE INDEX dashboard_session_expiry ON dashboard_session(expires_at);
CREATE INDEX dashboard_login_expiry ON dashboard_login(expires_at);
