-- Rollback of 0010_linear_discovery.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0010_linear_discovery.sql
-- Data loss: the Linear scope. The migration already replaced the single
-- project with workspace-wide visibility, so the restored linear_project
-- column is emptied and a workspace that used Linear is deactivated until an
-- admin chooses a project again.
ALTER TABLE workspace DROP CONSTRAINT linear_scope_values;
UPDATE workspace SET linear_scope='', active=false, revision=revision+1,
    scope_revision=scope_revision+1
 WHERE linear_scope <> '';
ALTER TABLE workspace RENAME COLUMN linear_scope TO linear_project;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 10;
    END IF;
END $$;
