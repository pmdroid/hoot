-- Rollback of 0003_settings.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0003_settings.sql
-- Data loss: every stored provider credential and both key revisions.
DROP TABLE connection_credentials;
ALTER TABLE workspace DROP COLUMN openrouter_key_revision, DROP COLUMN sentry_key_revision;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 3;
    END IF;
END $$;
