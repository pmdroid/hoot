-- Only one requester approval can claim a verified result. The encrypted
-- card expires with the result or after ten minutes, whichever comes first.
CREATE TABLE public.pr_reviews (
    run_id uuid PRIMARY KEY REFERENCES public.queue_runs(id) ON DELETE CASCADE,
    result_id uuid NOT NULL UNIQUE REFERENCES public.sandbox_results(id) ON DELETE CASCADE,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    key_id text NOT NULL,
    sealed bytea NOT NULL,
    expires_at timestamptz NOT NULL
);
CREATE INDEX pr_reviews_expiry ON public.pr_reviews (team_id, generation, expires_at);
