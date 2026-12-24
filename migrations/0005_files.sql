-- Files Hoot wrote for an answer. A row is deleted before its file is sent.
CREATE TABLE public.run_files (
    run_id uuid NOT NULL REFERENCES public.queue_runs(id) ON DELETE CASCADE,
    name text NOT NULL,
    position integer NOT NULL,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    key_id text NOT NULL,
    sealed bytea NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    PRIMARY KEY (run_id, name)
);
