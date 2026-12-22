ALTER TABLE queue_runs DROP COLUMN project_reply;
DROP INDEX thread_projects;
ALTER TABLE queue_threads DROP COLUMN project_version, DROP COLUMN project_state,
    DROP COLUMN project_data, DROP COLUMN project_scope, DROP COLUMN project_started,
    DROP COLUMN project_until;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 36;
    END IF;
END $$;
