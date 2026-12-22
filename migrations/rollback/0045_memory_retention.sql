-- Stop all newer replicas before rolling back note retention.
DROP TABLE note_maintenance;
DROP INDEX note_deletions_forgotten;
ALTER TABLE note_deletions DROP COLUMN forgotten_at, DROP COLUMN path_key;
ALTER TABLE note_files DROP COLUMN durable;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 45;
    END IF;
END $$;
