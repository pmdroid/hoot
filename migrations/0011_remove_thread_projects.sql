-- Thread projects have been removed.
DROP INDEX IF EXISTS public.thread_projects;

ALTER TABLE public.queue_threads
    DROP CONSTRAINT IF EXISTS queue_threads_project_version_key,
    DROP CONSTRAINT IF EXISTS queue_threads_project_data_check,
    DROP CONSTRAINT IF EXISTS queue_threads_project_state_check,
    DROP COLUMN IF EXISTS project_version,
    DROP COLUMN IF EXISTS project_state,
    DROP COLUMN IF EXISTS project_data,
    DROP COLUMN IF EXISTS project_scope,
    DROP COLUMN IF EXISTS project_started,
    DROP COLUMN IF EXISTS project_until;

ALTER TABLE public.queue_runs
    DROP COLUMN IF EXISTS project_reply;
