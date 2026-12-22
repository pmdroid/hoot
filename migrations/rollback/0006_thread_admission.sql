-- Rollback of 0006_thread_admission.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0006_thread_admission.sql
-- Data loss: the admission state of queued runs. Drain the queue first.
DROP INDEX queue_admission;
ALTER TABLE queue_runs DROP COLUMN mention, DROP COLUMN admitted, DROP COLUMN received_at;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 6;
    END IF;
END $$;
