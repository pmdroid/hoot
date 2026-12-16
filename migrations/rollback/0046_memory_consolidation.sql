-- Stop all newer replicas before rolling back memory consolidation.
ALTER TABLE note_files DROP COLUMN contributors;
ALTER TABLE note_scopes DROP COLUMN consolidation_until, DROP COLUMN consolidation_owner,
    DROP COLUMN consolidated_at, DROP COLUMN consolidated_generation;
DELETE FROM _sqlx_migrations WHERE version = 46;
