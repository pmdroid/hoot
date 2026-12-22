DROP TRIGGER drop_stale_native_mcp_oauth_apps ON workspace;
DROP FUNCTION drop_stale_native_mcp_oauth_apps();
DROP TABLE native_mcp_oauth_grants;
DROP TABLE native_mcp_oauth_pending;
DROP TABLE native_mcp_oauth_apps;
ALTER TABLE native_mcp_connections DROP CONSTRAINT native_mcp_auth_material;
DELETE FROM native_mcp_connections WHERE auth->>'kind'='oauth_app';
ALTER TABLE native_mcp_connections ADD CONSTRAINT native_mcp_auth_material CHECK (
    ((auth->>'kind' = 'none' AND num_nonnulls(key_id,nonce,ciphertext)=0)
     OR (auth->>'kind' = 'headers' AND num_nonnulls(key_id,nonce,ciphertext)=3
         AND octet_length(nonce)=24 AND octet_length(ciphertext) BETWEEN 17 AND 32768))
    IS TRUE
);
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 71;
    END IF;
END $$;
