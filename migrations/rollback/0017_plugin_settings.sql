-- Rollback of 0017_plugin_settings.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0017_plugin_settings.sql
-- Data loss: saved plugin settings, credentials under test and the setup
-- rate-limit counters.
DROP TABLE plugin_setup_reads;
DROP TABLE plugin_setup_candidates;
DROP TABLE plugin_settings;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 17;
    END IF;
END $$;
