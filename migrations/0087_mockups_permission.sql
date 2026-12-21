-- The channel's Mockups permission. Channels that exist now could already ask
-- for mockups, so they keep them. A channel added later starts with them off
-- until a dashboard admin turns them on.
ALTER TABLE channel_settings
    ADD COLUMN mockups boolean NOT NULL DEFAULT true,
    ADD COLUMN mockups_revision bigint NOT NULL DEFAULT 0;
ALTER TABLE channel_settings ALTER COLUMN mockups SET DEFAULT false;
