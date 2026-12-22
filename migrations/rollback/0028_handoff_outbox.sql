DELETE FROM handoff_destinations;
ALTER TABLE handoff_destinations DROP COLUMN state, DROP COLUMN draft, DROP COLUMN grant_digest,
    DROP COLUMN continuing, DROP COLUMN reply_ts;
ALTER TABLE queue_runs DROP COLUMN handoff_evidence;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 28;
    END IF;
END $$;
