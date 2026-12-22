-- Rollback of 0015_plugin_credentials.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0015_plugin_credentials.sql
-- Data loss: every stored plugin credential field.
DROP TABLE plugin_credentials;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 15;
    END IF;
END $$;
