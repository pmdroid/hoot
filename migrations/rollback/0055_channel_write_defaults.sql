ALTER TABLE channel_action_policy DROP COLUMN allow_all;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 55;
    END IF;
END $$;
