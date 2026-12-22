DROP INDEX queue_approval_interrupted;
DROP INDEX queue_approval_due;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 33;
    END IF;
END $$;
