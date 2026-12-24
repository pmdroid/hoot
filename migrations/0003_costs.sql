-- What each channel spends, and one budget for a question.
ALTER TABLE public.workspace DROP COLUMN request_cost_micros, DROP COLUMN request_timeout_secs;
ALTER TABLE public.workspace RENAME COLUMN request_limits_revision TO budget_revision;
ALTER TABLE public.workspace
    ADD COLUMN question_micros bigint DEFAULT 5000000 NOT NULL,
    ADD COLUMN question_secs integer DEFAULT 900 NOT NULL,
    -- NULL: a channel has no monthly budget.
    ADD COLUMN channel_month_micros bigint,
    ADD CONSTRAINT workspace_question_micros_check CHECK (question_micros BETWEEN 1000000 AND 100000000),
    ADD CONSTRAINT workspace_question_secs_check CHECK (question_secs BETWEEN 60 AND 1800),
    ADD CONSTRAINT workspace_channel_month_micros_check CHECK (channel_month_micros BETWEEN 1000000 AND 100000000000);

CREATE TABLE public.channel_budgets (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    -- NULL follows the workspace. A monthly budget of 0 means no limit.
    question_micros bigint,
    month_micros bigint,
    PRIMARY KEY (team_id, generation, channel),
    CONSTRAINT channel_budgets_question_check CHECK (question_micros BETWEEN 1000000 AND 100000000),
    CONSTRAINT channel_budgets_month_check CHECK (month_micros = 0 OR month_micros BETWEEN 1000000 AND 100000000000)
);

-- One row for each channel and UTC day. No person, question or text.
CREATE TABLE public.channel_costs (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    day date NOT NULL,
    questions bigint DEFAULT 0 NOT NULL,
    requests bigint DEFAULT 0 NOT NULL,
    -- Requests whose exact price OpenRouter never reported.
    unpriced bigint DEFAULT 0 NOT NULL,
    input_tokens bigint DEFAULT 0 NOT NULL,
    output_tokens bigint DEFAULT 0 NOT NULL,
    micros bigint DEFAULT 0 NOT NULL,
    PRIMARY KEY (team_id, generation, channel, day)
);
