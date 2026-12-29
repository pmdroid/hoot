-- Signed GitHub webhook secret per workspace installation (sealed with XChaCha20-Poly1305).
CREATE TABLE public.github_webhook_settings (
    id uuid NOT NULL,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    key_id text NOT NULL,
    sealed_secret bytea NOT NULL,
    revision bigint NOT NULL DEFAULT 1,
    updated_by text NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (team_id, generation)
);

-- Per-channel opt-in for GitHub CI failure auto-fix and Draft PR readiness gating.
CREATE TABLE public.channel_ci_autofix (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    enabled boolean NOT NULL DEFAULT false,
    open_as_draft boolean NOT NULL DEFAULT true,
    max_attempts integer NOT NULL DEFAULT 2 CHECK (max_attempts BETWEEN 1 AND 5),
    revision bigint NOT NULL DEFAULT 1,
    updated_by text NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (team_id, generation, channel)
);

-- Replay deduplication for signed GitHub webhook deliveries (X-GitHub-Delivery).
CREATE TABLE public.github_webhook_deliveries (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    delivery_id text NOT NULL,
    received_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (team_id, generation, delivery_id)
);

CREATE INDEX github_webhook_deliveries_received_idx
    ON public.github_webhook_deliveries (received_at);

-- Strict local origin binding for Hoot-opened pull requests watched for CI outcomes.
-- Incoming GitHub webhook events never choose a Slack channel, thread, or actor.
CREATE TABLE public.github_pr_watches (
    id uuid PRIMARY KEY,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    actor text NOT NULL,
    origin_run_id uuid NOT NULL,
    scope_revision bigint NOT NULL,
    sandbox_revision bigint NOT NULL,
    provider text NOT NULL,
    repository text NOT NULL,
    repository_id bigint NOT NULL,
    pr_number bigint NOT NULL,
    branch text NOT NULL,
    base_branch text NOT NULL,
    head_sha text NOT NULL,
    pending_commit_sha text,
    is_draft boolean NOT NULL DEFAULT false,
    status text NOT NULL DEFAULT 'watching'
        CHECK (status IN ('watching', 'fixing', 'ready', 'not_ready', 'stopped')),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    max_attempts integer NOT NULL DEFAULT 2 CHECK (max_attempts BETWEEN 1 AND 5),
    active_job_id uuid,
    failed_checks jsonb NOT NULL DEFAULT '[]'::jsonb,
    settle_until timestamptz,
    last_reason text,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    UNIQUE (team_id, generation, repository_id, pr_number)
);

CREATE INDEX github_pr_watches_due_idx
    ON public.github_pr_watches (team_id, generation, status, settle_until)
    WHERE status = 'watching' AND settle_until IS NOT NULL;

CREATE INDEX github_pr_watches_active_job_idx
    ON public.github_pr_watches (active_job_id)
    WHERE active_job_id IS NOT NULL;
