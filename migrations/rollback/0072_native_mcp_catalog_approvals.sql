DROP VIEW native_mcp_catalog_current_approvals;
DROP VIEW native_mcp_catalog_current_connections;
DROP TABLE native_mcp_catalog_approvals;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 72;
    END IF;
END $$;
