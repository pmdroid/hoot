CREATE TABLE requester_preferences (
    id uuid PRIMARY KEY,
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    actor text NOT NULL,
    key_id text NOT NULL,
    nonce bytea NOT NULL CHECK (octet_length(nonce)=24),
    ciphertext bytea NOT NULL,
    expires_at timestamptz
);
CREATE INDEX requester_preferences_owner ON requester_preferences(team_id,generation,actor);
