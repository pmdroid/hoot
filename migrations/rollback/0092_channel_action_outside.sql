ALTER TABLE channel_action_policy DROP COLUMN after_outside;
DO $ledger$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 92;
    END IF;
END $ledger$;
