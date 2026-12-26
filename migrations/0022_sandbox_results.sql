-- Only the latest verified result of a requester in a thread can be reviewed.
-- The repository manifest, patch and command reports are encrypted together.
CREATE TABLE public.sandbox_results (
    id uuid PRIMARY KEY,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    actor text NOT NULL,
    scope_revision bigint NOT NULL,
    sandbox_revision bigint NOT NULL,
    run_id uuid NOT NULL REFERENCES public.queue_runs(id) ON DELETE CASCADE,
    implementer_id uuid REFERENCES public.implementer_jobs(id) ON DELETE CASCADE,
    key_id text NOT NULL,
    sealed bytea NOT NULL,
    expires_at timestamptz NOT NULL,
    UNIQUE(team_id, generation, channel, root, actor)
);
CREATE INDEX sandbox_results_expiry ON public.sandbox_results (expires_at);
