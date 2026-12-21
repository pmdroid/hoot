-- Rollback of 0011_channel_sources.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0011_channel_sources.sql
-- Data loss: which sources still wait for channel approval.
ALTER TABLE workspace DROP COLUMN pending_sources;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 11;
    END IF;
END $$;
