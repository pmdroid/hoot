-- A committed reservation without a response may already exist at the issuer.
-- Never expire it or repeat the POST based on elapsed time.
CREATE TABLE plugin_oauth_clients (
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    plugin_id text NOT NULL,
    connection_id text NOT NULL,
    binding text NOT NULL CHECK (length(binding) = 64),
    attempt uuid NOT NULL DEFAULT gen_random_uuid(),
    started_at timestamptz NOT NULL DEFAULT now(),
    key_id text,
    nonce bytea,
    ciphertext bytea,
    CHECK (num_nonnulls(key_id, nonce, ciphertext) IN (0,3)),
    PRIMARY KEY (team_id, generation, plugin_id, connection_id)
);
