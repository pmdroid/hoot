-- Rollback of 0075_personal_plugin_oauth.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0075_personal_plugin_oauth.sql
-- Data loss: every personal plugin grant and pending personal sign-in.
-- Members sign in again after a later upgrade. Roll back 0077 and 0076 first.
DROP TABLE personal_plugin_oauth_pending;
DROP TABLE personal_plugin_grants;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 75;
    END IF;
END $$;
