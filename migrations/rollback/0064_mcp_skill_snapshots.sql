DROP FUNCTION mcp_skill_snapshots_current();
DROP TABLE mcp_skill_snapshots;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 64;
    END IF;
END $$;
