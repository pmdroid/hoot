-- Quick checks let the agent run a small script in the plugin jail. The
-- permission is per channel, off by default, and set by a dashboard admin.
ALTER TABLE channel_settings
    ADD COLUMN quick_checks boolean NOT NULL DEFAULT false,
    ADD COLUMN quick_checks_revision bigint NOT NULL DEFAULT 0;
