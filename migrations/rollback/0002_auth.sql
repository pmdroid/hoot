-- Rollback of 0002_auth.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0002_auth.sql
-- Data loss: dashboard ownership, admins, sign-in attempts and sessions.
DROP TABLE dashboard_session;
DROP TABLE dashboard_login;
DROP TABLE dashboard_admin;
DROP TABLE dashboard_owner;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 2;
    END IF;
END $$;
