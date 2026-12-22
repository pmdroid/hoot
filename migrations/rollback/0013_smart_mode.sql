-- Rollback of 0013_smart_mode.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0013_smart_mode.sql
-- Data loss: the smart reply mode. The older check cannot hold it, so a
-- workspace that used it answers mentions only, the narrowest mode.
UPDATE workspace SET reply_mode='mentions' WHERE reply_mode = 'smart';
ALTER TABLE workspace
    DROP CONSTRAINT workspace_reply_mode_check,
    ADD CONSTRAINT workspace_reply_mode_check CHECK (reply_mode IN ('threads','mentions','all')),
    ALTER COLUMN reply_mode SET DEFAULT 'threads';
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 13;
    END IF;
END $$;
