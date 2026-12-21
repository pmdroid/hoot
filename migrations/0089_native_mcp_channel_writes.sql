-- Approved native MCP writes run as the connection's shared account only on
-- channels whose administrator also enabled writes for that grant. Existing
-- grants stay read-only.
ALTER TABLE native_mcp_channel_reads ADD COLUMN writes boolean NOT NULL DEFAULT false;

-- The same live checks as a read, for a grant that also allows writes.
CREATE FUNCTION hoot_native_mcp_live_write(
    attempt uuid, claim uuid, expected_grant uuid, with_headers boolean
) RETURNS TABLE(
    grant_id uuid, approval_id uuid, connection_id uuid, revision bigint, endpoint text,
    credential_instance text, fingerprint text, read_count integer, key_id text, snapshot bytea,
    display_name text, auth jsonb, credential_key_id text, credential_nonce bytea, credential_ciphertext bytea
)
LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $live$
SELECT l.* FROM public.hoot_native_mcp_live_read(attempt,claim,'read',expected_grant,with_headers) l
JOIN public.native_mcp_channel_reads g ON g.id=l.grant_id AND g.writes;
$live$;
REVOKE EXECUTE ON FUNCTION public.hoot_native_mcp_live_write(uuid,uuid,uuid,boolean) FROM PUBLIC;
