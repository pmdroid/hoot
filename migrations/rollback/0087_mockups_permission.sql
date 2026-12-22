ALTER TABLE channel_settings
    DROP COLUMN mockups,
    DROP COLUMN mockups_revision;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 87;
    END IF;
END $$;
