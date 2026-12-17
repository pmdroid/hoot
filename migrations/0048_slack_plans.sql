-- One logical request owns at most one encrypted live checklist. Slack posts
-- and edits are separate from the final answer receipt and expire with work.
CREATE TABLE queue_plans (
    id uuid PRIMARY KEY,
    origin_run_id uuid NOT NULL UNIQUE,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    scope_revision bigint NOT NULL,
    actor text NOT NULL,
    grants jsonb NOT NULL DEFAULT '[]'::jsonb,
    sealed bytea NOT NULL,
    revision bigint NOT NULL DEFAULT 1,
    delivered_revision bigint NOT NULL DEFAULT 0,
    plan_ts text,
    state text NOT NULL DEFAULT 'active',
    claim uuid,
    claim_kind text,
    claim_revision bigint,
    claim_until timestamptz,
    attempts int NOT NULL DEFAULT 0,
    ready_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    expires_at timestamptz NOT NULL
);
CREATE INDEX queue_plans_due ON queue_plans(team_id, generation, ready_at);
CREATE INDEX queue_plans_expiry ON queue_plans(expires_at);
-- Serializes native status reconciliation per thread. It stores only a
-- bounded state name, never labels or task content.
CREATE TABLE slack_thread_status (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    status text NOT NULL,
    revision bigint NOT NULL DEFAULT 1,
    claim uuid,
    claim_until timestamptz,
    updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (team_id, generation, channel, root)
);
