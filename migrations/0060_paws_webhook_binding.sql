-- One host-owned Paws subscription for this installation. A pending binding is
-- created before redeem, so the verification callback can be authenticated.
CREATE TABLE paws_webhook_bindings (
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    id uuid NOT NULL UNIQUE,
    plugin_id text NOT NULL,
    plugin_revision bigint NOT NULL,
    origin text NOT NULL,
    callback text NOT NULL,
    setup_digest char(64) NOT NULL,
    key_id text NOT NULL,
    sealed_signer bytea NOT NULL,
    expires_at timestamptz,
    subscription text,
    workspace_id text,
    project_id text,
    subscription_revision bigint,
    PRIMARY KEY(team_id,generation,plugin_id),
    CHECK (
        (expires_at IS NOT NULL AND subscription IS NULL AND workspace_id IS NULL
            AND project_id IS NULL AND subscription_revision IS NULL)
        OR (expires_at IS NULL AND subscription IS NOT NULL AND workspace_id IS NOT NULL AND project_id IS NOT NULL
            AND subscription_revision > 0 AND subscription_revision IS NOT NULL)
    )
);
