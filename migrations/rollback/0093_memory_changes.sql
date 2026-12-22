DROP TABLE memory_changes;
DO $ledger$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 93;
    END IF;
END $ledger$;
