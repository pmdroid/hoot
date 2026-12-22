-- Rollback of 0009_app_connections.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0009_app_connections.sql
-- Data loss: the Datadog site, pending Linear authorizations and the Linear
-- OAuth flag. The migration already replaced the monitor restriction with the
-- site, so the restored datadog_monitor column is emptied and a workspace that
-- used Datadog is deactivated until an admin reviews its scope again.
ALTER TABLE workspace DROP COLUMN linear_oauth;
ALTER TABLE dashboard_session DROP COLUMN linear_authorization;
UPDATE workspace SET datadog_site='', active=false, scope_revision=scope_revision+1,
    revision=revision+1
 WHERE datadog_site <> '';
ALTER TABLE workspace RENAME COLUMN datadog_site TO datadog_monitor;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 9;
    END IF;
END $$;
