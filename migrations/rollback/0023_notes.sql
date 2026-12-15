-- Stop all newer replicas. Run as the migration role with psql -1.
DROP TABLE note_operations, note_files, note_scopes;
DELETE FROM _sqlx_migrations WHERE version = 23;
