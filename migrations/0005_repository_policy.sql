ALTER TABLE public.channel_settings
    RENAME COLUMN github_repositories TO repository_allowlist;

ALTER TABLE public.channel_settings
    RENAME COLUMN github_repository_revision TO repository_policy_revision;

ALTER TABLE public.channel_settings
    RENAME CONSTRAINT channel_github_repositories_check TO channel_repository_allowlist_check;
