-- Tools a channel admin lets run without a confirmation even after content
-- the requester did not type has entered the run. Empty by default: a saved
-- policy keeps skipping the confirmation only for runs that have read nothing.
ALTER TABLE channel_action_policy ADD COLUMN after_outside text[] NOT NULL DEFAULT '{}';
