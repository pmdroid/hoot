-- Rollback of 0008_investigations.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0008_investigations.sql
-- Data loss: pending proposals, watches, muted threads, the reply mode and the
-- Linear write setting. Drain the queue first.
DROP INDEX queue_watch_due;
ALTER TABLE queue_runs DROP COLUMN proposal, DROP COLUMN proposal_until, DROP COLUMN consumed_at,
    DROP COLUMN watch, DROP COLUMN next_poll, DROP COLUMN watch_parent;
ALTER TABLE queue_threads DROP COLUMN muted;
ALTER TABLE workspace DROP COLUMN reply_mode, DROP COLUMN linear_writes;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 8;
    END IF;
END $$;
