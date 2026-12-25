-- Sandbox execution is its own channel permission. It is off for every
-- channel, including channels with Quick Checks, Mockups or repository reads
-- turned on: none of those settings is copied here or read by the sandbox
-- policy. The revision is separate from the repository and scope revisions and
-- rises on every saved change, so a disable and re-enable never matches a
-- revision recorded before it.
ALTER TABLE public.channel_settings
    ADD COLUMN sandbox boolean NOT NULL DEFAULT false,
    ADD COLUMN sandbox_revision bigint NOT NULL DEFAULT 0;

-- The policy a run opened its sandbox under. It outlives the VM, so a
-- delivery worker with a later lease can recheck it after teardown. Only
-- scratch is accepted until the repository path ships.
CREATE TABLE public.sandbox_runs (
    run_id uuid PRIMARY KEY REFERENCES public.queue_runs(id) ON DELETE CASCADE,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    actor text NOT NULL,
    mode text NOT NULL CHECK (mode = 'scratch'),
    scope_revision bigint NOT NULL,
    sandbox_revision bigint NOT NULL,
    opened_at timestamp with time zone NOT NULL DEFAULT clock_timestamp()
);

-- Sandbox decisions name the mode and the sandbox revision they were made
-- under. Commands, source, results and credentials are never audited.
ALTER TABLE public.audit_log
    ADD COLUMN sandbox_mode text,
    ADD COLUMN sandbox_revision bigint;
