CREATE TABLE plugin_reviews (
    id uuid PRIMARY KEY,
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    plugin_id text NOT NULL,
    expected bigint NOT NULL,
    actor text NOT NULL,
    source text NOT NULL,
    evidence jsonb NOT NULL,
    payload bytea NOT NULL CHECK (octet_length(payload) BETWEEN 1 AND 2097152),
    digest text NOT NULL CHECK (digest = encode(sha256(payload),'hex')),
    expires_at timestamptz NOT NULL DEFAULT now() + interval '1 hour'
);

CREATE TABLE plugin_workers (
    team_id text NOT NULL REFERENCES workspace,
    worker uuid NOT NULL,
    revisions jsonb,
    seen timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (team_id,worker)
);
ALTER TABLE plugin_oauth_state ADD COLUMN login_url text;
