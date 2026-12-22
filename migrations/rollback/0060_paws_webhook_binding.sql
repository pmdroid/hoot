DROP TABLE paws_webhook_bindings;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 60;
    END IF;
END $$;
