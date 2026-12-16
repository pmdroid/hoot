DROP TRIGGER note_files_bump_index ON note_files;
DROP FUNCTION note_files_bump_index();
ALTER TABLE note_scopes DROP COLUMN index_sealed, DROP COLUMN index_generation;
DELETE FROM _sqlx_migrations WHERE version = 44;
