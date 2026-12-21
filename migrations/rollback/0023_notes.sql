-- Stop all newer replicas. Run as the migration role with psql -1.
DROP TABLE note_operations, note_files, note_scopes;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 23;
    END IF;
END $$;
