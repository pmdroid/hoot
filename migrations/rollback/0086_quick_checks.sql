ALTER TABLE channel_settings
    DROP COLUMN quick_checks_revision,
    DROP COLUMN quick_checks;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 86;
    END IF;
END $$;
