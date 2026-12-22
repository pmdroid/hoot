-- Run this manually, with the application stopped, before starting a binary
-- that does not contain migration 0094. It discards which runs count toward a
-- budget, when each run was claimed and the reason an event was refused. The
-- refused events themselves stay, so a Slack retry is still recognized.
DROP INDEX queue_inbox_refusals;
ALTER TABLE queue_inbox
    DROP COLUMN noticed,
    DROP COLUMN refused_actor,
    DROP COLUMN refusal;
DROP INDEX queue_claimed;
ALTER TABLE queue_runs
    DROP COLUMN claimed_at,
    DROP COLUMN budgeted;
DO $ledger$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 94;
    END IF;
END $ledger$;
