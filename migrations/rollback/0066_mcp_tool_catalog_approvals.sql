DROP FUNCTION mcp_tool_catalog_approvals_current();
DROP TABLE mcp_tool_catalog_approvals;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 66;
    END IF;
END $$;
