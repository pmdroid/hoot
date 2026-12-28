ALTER TABLE public.sandbox_runs
    ADD COLUMN earlier_targets jsonb NOT NULL DEFAULT '[]'::jsonb;
