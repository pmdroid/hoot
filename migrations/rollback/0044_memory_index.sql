DROP TRIGGER note_files_bump_index ON note_files;
DROP FUNCTION note_files_bump_index();
ALTER TABLE note_scopes DROP COLUMN index_sealed, DROP COLUMN index_generation;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 44;
    END IF;
END $$;
