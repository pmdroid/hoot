ALTER TABLE public.channel_settings
    ADD COLUMN memory_days integer NOT NULL DEFAULT 365 CHECK (memory_days BETWEEN 1 AND 3650);

ALTER TABLE public.memory_documents ADD COLUMN automatic_sources jsonb NOT NULL DEFAULT '[]';
UPDATE public.memory_documents SET automatic_sources = (
    SELECT jsonb_agg(jsonb_build_array(n, '') ORDER BY pos)
    FROM unnest(automatic_lines) WITH ORDINALITY AS lines(n,pos)
) WHERE cardinality(automatic_lines)>0;
ALTER TABLE public.memory_documents DROP COLUMN automatic_lines;

CREATE TABLE public.memory_history (
    id uuid PRIMARY KEY,
    team_id text NOT NULL REFERENCES public.workspace(team_id),
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    scope_revision bigint NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    sealed bytea NOT NULL
);

CREATE INDEX memory_history_by_channel ON public.memory_history
    (team_id,generation,channel,scope_revision,created_at DESC,id DESC);
