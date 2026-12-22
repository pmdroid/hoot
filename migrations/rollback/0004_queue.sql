-- Rollback of 0004_queue.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0004_queue.sql
-- Data loss: queued and finished runs, thread positions and the Slack event
-- identifiers used to reject retries. Drain the queue first.
DROP TABLE queue_runs;
DROP TABLE queue_threads;
DROP TABLE queue_inbox;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 4;
    END IF;
END $$;
