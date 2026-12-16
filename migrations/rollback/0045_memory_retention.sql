-- Stop all newer replicas before rolling back note retention.
DROP TABLE note_maintenance;
DROP INDEX note_deletions_forgotten;
ALTER TABLE note_deletions DROP COLUMN forgotten_at, DROP COLUMN path_key;
ALTER TABLE note_files DROP COLUMN durable;
DELETE FROM _sqlx_migrations WHERE version = 45;
