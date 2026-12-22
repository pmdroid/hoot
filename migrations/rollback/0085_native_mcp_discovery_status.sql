DROP TABLE native_mcp_discovery_status;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 85;
    END IF;
END $$;
