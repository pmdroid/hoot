ALTER TABLE queue_runs DROP CONSTRAINT proposal_edit,
    DROP COLUMN edit_of, DROP COLUMN edit_ts, DROP COLUMN edit_version, DROP COLUMN edit_outcome;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 32;
    END IF;
END $$;
