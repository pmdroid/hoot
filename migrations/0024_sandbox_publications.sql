-- Keep only reconciliation references, independently of expiring reviews.
-- Each proposal may authorize one publisher. Never store patches or tokens here.
CREATE TABLE public.sandbox_publications (
    proposal_id uuid PRIMARY KEY,
    result_id uuid NOT NULL,
    run_id uuid NOT NULL,
    repository_id bigint NOT NULL,
    patch_digest text NOT NULL,
    base_sha text NOT NULL,
    commit_sha text,
    pr_number bigint,
    started_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
