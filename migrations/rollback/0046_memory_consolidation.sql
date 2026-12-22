-- Stop all newer replicas before rolling back memory consolidation.
ALTER TABLE note_files DROP COLUMN contributors;
ALTER TABLE note_scopes DROP COLUMN consolidation_until, DROP COLUMN consolidation_owner,
    DROP COLUMN consolidated_at, DROP COLUMN consolidated_generation;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 46;
    END IF;
END $$;
