-- The original UTC day owns a dispatch even if it finishes next month.
-- A missing settlement (including worker loss) must not free the reservation.
CREATE TABLE public.channel_cost_holds (
    id uuid PRIMARY KEY,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    day date NOT NULL,
    micros bigint NOT NULL CHECK (micros >= 0)
);
CREATE INDEX channel_cost_holds_month ON public.channel_cost_holds(team_id,generation,channel,day);
ALTER TABLE public.channel_costs ADD COLUMN overage boolean NOT NULL DEFAULT false;

ALTER TABLE public.workspace
    DROP COLUMN question_micros,
    DROP COLUMN question_turns,
    DROP COLUMN question_secs;
ALTER TABLE public.channel_budgets DROP COLUMN question_micros;
ALTER TABLE public.implementer_jobs
    DROP COLUMN max_tool_calls,
    DROP COLUMN max_spend_micros;
