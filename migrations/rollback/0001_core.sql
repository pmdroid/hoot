-- Rollback of 0001_core.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0001_core.sql
-- Data loss: the workspace row and the whole audit log. This empties the
-- database; no Hoot binary runs without this migration.
DROP TABLE audit_log;
DROP TABLE workspace;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 1;
    END IF;
END $$;
