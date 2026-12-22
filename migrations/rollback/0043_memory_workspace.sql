ALTER TABLE workspace DROP COLUMN workspace_memory;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 43;
    END IF;
END $$;
