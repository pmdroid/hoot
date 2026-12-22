DROP TABLE channel_action_runs, channel_action_policy;
ALTER TABLE queue_runs DROP COLUMN continuation_reply;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 39;
    END IF;
END $$;
