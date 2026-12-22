ALTER TABLE queue_runs DROP COLUMN recalled;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 25;
    END IF;
END $$;
