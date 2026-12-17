-- Channel behavior, instructions and per-field member edit locks.
ALTER TABLE workspace DROP CONSTRAINT IF EXISTS workspace_reply_mode_check;
ALTER TABLE workspace ADD CONSTRAINT workspace_reply_mode_check
    CHECK (reply_mode IN ('mentions','threads','smart','all','smart_sleeping','every_conversation'));
ALTER TABLE channel_settings DROP CONSTRAINT IF EXISTS channel_settings_reply_mode_check;
ALTER TABLE channel_settings ADD CONSTRAINT channel_settings_reply_mode_check
    CHECK (reply_mode IN ('mentions','threads','smart','all','smart_sleeping','every_conversation'));
ALTER TABLE channel_settings
    ADD COLUMN behavior_revision bigint NOT NULL DEFAULT 1,
    ADD COLUMN sleep_after_seconds bigint NOT NULL DEFAULT 604800
        CHECK (sleep_after_seconds BETWEEN 1 AND 31536000),
    ADD COLUMN last_engagement_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    ADD COLUMN lock_mode boolean NOT NULL DEFAULT true,
    ADD COLUMN lock_instructions boolean NOT NULL DEFAULT true,
    ADD COLUMN channel_instructions bytea;
ALTER TABLE workspace
    ADD COLUMN workspace_instructions bytea,
    ADD COLUMN workspace_instructions_revision bigint NOT NULL DEFAULT 1,
    ADD COLUMN workspace_instructions_updated_by text,
    ADD COLUMN workspace_instructions_updated_at timestamptz;
CREATE TABLE channel_behavior_audit (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    channel text NOT NULL,
    actor text NOT NULL,
    revision bigint NOT NULL,
    changed_fields text[] NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX channel_behavior_audit_channel ON channel_behavior_audit(team_id,generation,channel,created_at DESC);
