ALTER TABLE workspace DROP COLUMN new_channel_mode, DROP COLUMN new_channel_mode_locked;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 50;
    END IF;
END $$;
