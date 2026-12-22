ALTER TABLE connection_credentials DROP COLUMN IF EXISTS needs_reconnect;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 57;
    END IF;
END $$;
