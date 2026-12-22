DROP TABLE channel_behavior_audit;
ALTER TABLE workspace
    DROP COLUMN workspace_instructions,
    DROP COLUMN workspace_instructions_revision,
    DROP COLUMN workspace_instructions_updated_by,
    DROP COLUMN workspace_instructions_updated_at;
ALTER TABLE channel_settings
    DROP COLUMN behavior_revision,
    DROP COLUMN sleep_after_seconds,
    DROP COLUMN last_engagement_at,
    DROP COLUMN lock_mode,
    DROP COLUMN lock_instructions,
    DROP COLUMN channel_instructions;
UPDATE workspace SET reply_mode='smart' WHERE reply_mode IN ('smart_sleeping','every_conversation');
UPDATE channel_settings SET reply_mode='smart' WHERE reply_mode IN ('smart_sleeping','every_conversation');
ALTER TABLE workspace DROP CONSTRAINT IF EXISTS workspace_reply_mode_check;
ALTER TABLE workspace ADD CONSTRAINT workspace_reply_mode_check CHECK (reply_mode IN ('smart','threads','mentions','all'));
ALTER TABLE channel_settings DROP CONSTRAINT IF EXISTS channel_settings_reply_mode_check;
ALTER TABLE channel_settings ADD CONSTRAINT channel_settings_reply_mode_check CHECK (reply_mode IN ('mentions','threads','smart','all'));
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 47;
    END IF;
END $$;
