-- Shares the sandbox revision so either switch revokes existing grants.
ALTER TABLE public.channel_settings
    ADD COLUMN sandbox_previews boolean NOT NULL DEFAULT false;
