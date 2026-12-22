DROP TRIGGER fence_summary ON queue_threads;
DROP FUNCTION hoot_fence_summary();
ALTER TABLE queue_threads DROP COLUMN summary_run, DROP COLUMN summary_token,
    DROP COLUMN summary_until, DROP COLUMN summary_attempt, DROP COLUMN evidence_epoch;
ALTER TABLE queue_runs DROP COLUMN evidence_epoch, DROP COLUMN evidence_until;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 35;
    END IF;
END $$;
