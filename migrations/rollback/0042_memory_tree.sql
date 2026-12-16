-- Stop newer replicas before rolling back the notes tree schema.
DROP TABLE note_deletions, note_revisions;
DROP INDEX note_files_live_path;
ALTER TABLE note_files DROP COLUMN path_key;
ALTER TABLE note_operations DROP COLUMN request, DROP COLUMN file_id, DROP COLUMN revision;
DELETE FROM _sqlx_migrations WHERE version = 42;
