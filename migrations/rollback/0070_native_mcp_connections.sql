DROP TRIGGER drop_stale_native_mcp_connections ON workspace;
DROP FUNCTION drop_stale_native_mcp_connections();
DROP TABLE native_mcp_connections;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 70;
    END IF;
END $$;
