-- Rollback of 0014_channels.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0014_channels.sql
-- Data loss: the settings of every channel and unanswered channel invitations.
-- The workspace row keeps the single channel it had before this migration.
DROP TABLE channel_invitations;
DROP VIEW channel_workspace;
DROP TABLE channel_settings;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 14;
    END IF;
END $$;
