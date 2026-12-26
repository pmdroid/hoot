ALTER TABLE public.channel_settings
    ADD COLUMN sandbox_outbound boolean NOT NULL DEFAULT false;
