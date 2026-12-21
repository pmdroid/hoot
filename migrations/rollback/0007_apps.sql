-- Rollback of 0007_apps.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0007_apps.sql
-- Data loss: stored Linear and Datadog credentials and their workspace
-- settings. The older provider check cannot hold those rows.
DELETE FROM connection_credentials WHERE provider NOT IN ('openrouter', 'sentry');
ALTER TABLE connection_credentials DROP CONSTRAINT connection_credentials_provider_check,
    ADD CONSTRAINT connection_credentials_provider_check CHECK (provider IN ('openrouter', 'sentry'));
ALTER TABLE workspace DROP COLUMN linear_project, DROP COLUMN linear_key_revision,
    DROP COLUMN datadog_monitor, DROP COLUMN datadog_key_revision;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 7;
    END IF;
END $$;
