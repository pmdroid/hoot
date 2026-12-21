-- Native, manually registered public OAuth clients and one-use callback claims.
CREATE TABLE native_mcp_oauth_apps (
    team_id text NOT NULL REFERENCES workspace ON DELETE CASCADE,
    generation bigint NOT NULL CHECK (generation > 0),
    id uuid NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    display_name text NOT NULL CHECK (octet_length(display_name) BETWEEN 1 AND 120),
    resource text NOT NULL CHECK (resource LIKE 'https://%' AND octet_length(resource) <= 1024),
    specification jsonb NOT NULL CHECK (jsonb_typeof(specification)='object'),
    PRIMARY KEY(team_id,generation,id)
);

ALTER TABLE native_mcp_connections DROP CONSTRAINT native_mcp_auth_material;
ALTER TABLE native_mcp_connections ADD CONSTRAINT native_mcp_auth_material CHECK (
    ((auth->>'kind' = 'none' AND num_nonnulls(key_id,nonce,ciphertext)=0)
     OR (auth->>'kind' = 'headers' AND num_nonnulls(key_id,nonce,ciphertext)=3
         AND octet_length(nonce)=24 AND octet_length(ciphertext) BETWEEN 17 AND 32768)
     OR (auth->>'kind' = 'oauth_app' AND num_nonnulls(key_id,nonce,ciphertext)=0
         AND jsonb_typeof(auth->'app_id')='string'))
    IS TRUE
);

CREATE TABLE native_mcp_oauth_pending (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    connection_id uuid NOT NULL,
    connection_revision bigint NOT NULL,
    app_id uuid NOT NULL,
    app_revision bigint NOT NULL,
    actor text NOT NULL,
    session_id text NOT NULL REFERENCES dashboard_session(id) ON DELETE CASCADE,
    state_digest text NOT NULL UNIQUE CHECK (octet_length(state_digest) = 43),
    claimed boolean NOT NULL DEFAULT false,
    expires_at timestamptz NOT NULL DEFAULT (now() + interval '10 minutes'),
    key_id text NOT NULL,
    nonce bytea NOT NULL CHECK (octet_length(nonce) = 24),
    ciphertext bytea NOT NULL CHECK (octet_length(ciphertext) BETWEEN 17 AND 32768),
    PRIMARY KEY(team_id,generation,connection_id),
    FOREIGN KEY(team_id,generation,connection_id) REFERENCES native_mcp_connections ON DELETE CASCADE,
    FOREIGN KEY(team_id,generation,app_id) REFERENCES native_mcp_oauth_apps ON DELETE CASCADE
);
CREATE INDEX native_mcp_pending_by_app ON native_mcp_oauth_pending(team_id,generation,app_id);
CREATE INDEX native_mcp_pending_by_session ON native_mcp_oauth_pending(session_id);

CREATE TABLE native_mcp_oauth_grants (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    connection_id uuid NOT NULL,
    connection_revision bigint NOT NULL,
    app_id uuid NOT NULL,
    app_revision bigint NOT NULL,
    actor text NOT NULL,
    expires_at timestamptz NOT NULL,
    key_id text NOT NULL,
    nonce bytea NOT NULL CHECK (octet_length(nonce) = 24),
    ciphertext bytea NOT NULL CHECK (octet_length(ciphertext) BETWEEN 17 AND 32768),
    PRIMARY KEY(team_id,generation,connection_id),
    FOREIGN KEY(team_id,generation,connection_id) REFERENCES native_mcp_connections ON DELETE CASCADE,
    FOREIGN KEY(team_id,generation,app_id) REFERENCES native_mcp_oauth_apps ON DELETE CASCADE
);
CREATE INDEX native_mcp_grants_by_app ON native_mcp_oauth_grants(team_id,generation,app_id);

CREATE FUNCTION drop_stale_native_mcp_oauth_apps() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $body$
BEGIN
    DELETE FROM public.native_mcp_oauth_apps
    WHERE team_id=NEW.team_id AND generation<>NEW.generation;
    RETURN NEW;
END;
$body$;
REVOKE ALL ON FUNCTION drop_stale_native_mcp_oauth_apps() FROM PUBLIC;
CREATE TRIGGER drop_stale_native_mcp_oauth_apps
    AFTER UPDATE OF generation ON workspace
    FOR EACH ROW WHEN (OLD.generation IS DISTINCT FROM NEW.generation)
    EXECUTE FUNCTION drop_stale_native_mcp_oauth_apps();
