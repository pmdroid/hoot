-- Existing channel allowlists keep their current behavior. A separate flag
-- represents an explicit empty policy, rather than changing what no rows mean.
ALTER TABLE channel_settings ADD COLUMN network_block_all boolean NOT NULL DEFAULT false;
