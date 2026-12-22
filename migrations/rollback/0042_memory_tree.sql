-- Stop newer replicas before rolling back the notes tree schema.
DROP TABLE note_deletions, note_revisions;
DROP INDEX note_files_live_path;
ALTER TABLE note_files DROP COLUMN path_key;
ALTER TABLE note_operations DROP COLUMN request, DROP COLUMN file_id, DROP COLUMN revision;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 42;
    END IF;
END $$;
