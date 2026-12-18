ALTER TABLE workspace
    ADD COLUMN new_channel_mode text NOT NULL DEFAULT 'mentions'
        CHECK (new_channel_mode IN ('mentions', 'smart_sleeping', 'smart', 'every_conversation')),
    ADD COLUMN new_channel_mode_locked boolean NOT NULL DEFAULT false;
