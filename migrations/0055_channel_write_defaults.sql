-- Preserve explicit policies (including empty opt-outs). No row means allow granted writes.
ALTER TABLE channel_action_policy ADD COLUMN allow_all boolean NOT NULL DEFAULT false;
