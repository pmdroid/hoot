-- Older builds read new turns and ignore the tool results stored in them.
ALTER TABLE queue_runs DROP COLUMN exchange;
DO $ledger$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 102;
    END IF;
END $ledger$;
