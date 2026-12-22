-- Stop newer replicas and run as the migration role with psql -1.
ALTER TABLE queue_runs DROP COLUMN learn_pending;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 24;
    END IF;
END $$;
