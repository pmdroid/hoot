-- Which repositories the code tools may read in a channel. NULL means any
-- repository the connection can see, an empty list means none.
ALTER TABLE public.channel_settings
    ADD COLUMN repository_allowlist text[],
    ADD COLUMN repository_policy_revision bigint NOT NULL DEFAULT 1,
    ADD CONSTRAINT channel_repository_allowlist_check CHECK (
        cardinality(repository_allowlist) <= 32
        AND array_position(repository_allowlist, NULL) IS NULL
    );
