-- Rollback of 0005_access_audit.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0005_access_audit.sql
-- Data loss: the run, scope, operation and reason recorded with audit rows.
-- The rows themselves stay.
ALTER TABLE audit_log DROP COLUMN run_id, DROP COLUMN scope_revision, DROP COLUMN operation,
    DROP COLUMN reason;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 5;
    END IF;
END $$;
