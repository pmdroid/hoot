ALTER TABLE public.channel_settings
    ADD COLUMN github_repository text,
    ADD COLUMN github_repository_revision bigint NOT NULL DEFAULT 1,
    ADD CONSTRAINT channel_github_repository_name CHECK (
        github_repository IS NULL OR github_repository ~ '^[A-Za-z0-9-]{1,39}/[A-Za-z0-9_.-]{1,100}$'
    );
