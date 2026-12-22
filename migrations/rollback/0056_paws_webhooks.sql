DROP TABLE IF EXISTS paws_notification_events;
DROP TABLE IF EXISTS paws_notification_origins;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 56;
    END IF;
END $$;
