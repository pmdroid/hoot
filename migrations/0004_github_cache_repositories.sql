ALTER TABLE public.channel_settings ADD COLUMN github_repositories text[];

UPDATE public.channel_settings
SET github_repositories = CASE
    WHEN github_repository IS NOT NULL THEN ARRAY[github_repository]
    WHEN github_repository_revision > 1 THEN ARRAY[]::text[]
END
WHERE github_repository IS NOT NULL OR github_repository_revision > 1;

ALTER TABLE public.channel_settings
    DROP COLUMN github_repository,
    ADD CONSTRAINT channel_github_repositories_check
    CHECK (cardinality(github_repositories) <= 32 AND array_position(github_repositories, NULL) IS NULL);
