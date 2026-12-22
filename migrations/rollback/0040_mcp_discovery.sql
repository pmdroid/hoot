DROP TABLE mcp_context;
ALTER TABLE plugin_installations DROP COLUMN discovery_since;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 40;
    END IF;
END $$;
