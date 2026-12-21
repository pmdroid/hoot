-- Native MCP settings are not plugin installations or channel grants.
CREATE TABLE native_mcp_connections (
    team_id text NOT NULL REFERENCES workspace ON DELETE CASCADE,
    generation bigint NOT NULL CHECK (generation > 0),
    id uuid NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    display_name text NOT NULL CHECK (octet_length(display_name) BETWEEN 1 AND 120),
    endpoint text NOT NULL CHECK (endpoint LIKE 'https://%' AND octet_length(endpoint) <= 2048),
    auth jsonb NOT NULL CHECK (jsonb_typeof(auth) = 'object'),
    key_id text,
    nonce bytea,
    ciphertext bytea,
    CONSTRAINT native_mcp_auth_material CHECK (
        ((auth->>'kind' = 'none' AND num_nonnulls(key_id,nonce,ciphertext)=0)
         OR (auth->>'kind' = 'headers' AND num_nonnulls(key_id,nonce,ciphertext)=3
             AND octet_length(nonce)=24 AND octet_length(ciphertext) BETWEEN 17 AND 32768))
        IS TRUE
    ),
    PRIMARY KEY(team_id,generation,id)
);

-- A new installation must never inherit the previous installation's secrets.
CREATE FUNCTION drop_stale_native_mcp_connections() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $body$
BEGIN
    DELETE FROM public.native_mcp_connections
    WHERE team_id=NEW.team_id AND generation<>NEW.generation;
    RETURN NEW;
END;
$body$;
REVOKE ALL ON FUNCTION public.drop_stale_native_mcp_connections() FROM PUBLIC;

CREATE TRIGGER drop_stale_native_mcp_connections
    AFTER UPDATE OF generation ON workspace
    FOR EACH ROW WHEN (OLD.generation IS DISTINCT FROM NEW.generation)
    EXECUTE FUNCTION drop_stale_native_mcp_connections();
