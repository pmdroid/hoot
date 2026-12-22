-- Rollback of 0053_channel_network_modes.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0053_channel_network_modes.sql
-- Data loss: the Block all choice of each channel. The script refuses to run
-- while a channel uses it, because the older binary would apply the workspace
-- rules to that channel instead of the block. Replace the block with an
-- equivalent restriction first, or deactivate the channel:
--   SELECT team_id, generation, channel FROM channel_settings WHERE network_block_all;
DO $$ BEGIN
    IF EXISTS (SELECT FROM channel_settings WHERE network_block_all) THEN
        RAISE EXCEPTION 'A channel blocks every destination. Review it before rollback';
    END IF;
END $$;
ALTER TABLE channel_settings DROP COLUMN network_block_all;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 53;
    END IF;
END $$;
