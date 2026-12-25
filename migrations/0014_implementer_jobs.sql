-- Background Implementer jobs. Nothing starts one yet: Slack controls and the
-- run loop come later. Each job is one child of the turn that asked for it.
--
-- A job keeps its requester, channel, thread root and pinned model for its
-- whole life. Its absolute deadline and its tool-call and spend limits are
-- stored once at admission and never reset by a retry. Its lease (token and
-- lease_until) is held only while it is working or blocked.
CREATE TABLE public.implementer_jobs (
    id uuid PRIMARY KEY,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL CHECK (channel <> ''),
    root text NOT NULL CHECK (root <> ''),
    actor text NOT NULL CHECK (actor <> ''),
    -- The Slack event or message that asked for the job. A replay of the same
    -- turn finds this job, even after it finished.
    origin text NOT NULL CHECK (origin <> ''),
    model text NOT NULL CHECK (model <> ''),
    task text NOT NULL CHECK (task <> ''),
    state text NOT NULL DEFAULT 'queued' CHECK (state IN (
        'queued', 'working', 'blocked',
        'succeeded', 'failed', 'stopped', 'expired', 'interrupted')),
    -- A short progress line written by the worker. Never model output.
    note text NOT NULL DEFAULT '',
    -- The Slack message that shows progress, once it is posted.
    progress_ts text,
    token uuid,
    lease_until timestamp with time zone,
    attempts integer NOT NULL DEFAULT 0,
    deadline timestamp with time zone NOT NULL,
    max_tool_calls integer NOT NULL CHECK (max_tool_calls > 0),
    tool_calls integer NOT NULL DEFAULT 0 CHECK (tool_calls >= 0),
    max_spend_micros bigint NOT NULL CHECK (max_spend_micros > 0),
    spend_micros bigint NOT NULL DEFAULT 0 CHECK (spend_micros >= 0),
    created_at timestamp with time zone NOT NULL DEFAULT clock_timestamp(),
    updated_at timestamp with time zone NOT NULL DEFAULT clock_timestamp(),
    finished_at timestamp with time zone,
    UNIQUE (team_id, generation, origin),
    CHECK ((token IS NULL) = (lease_until IS NULL)),
    CHECK ((token IS NOT NULL) = (state IN ('working', 'blocked'))),
    CHECK ((finished_at IS NOT NULL) = (state IN (
        'succeeded', 'failed', 'stopped', 'expired', 'interrupted')))
);

-- At most one active job per thread, even when two starts race.
CREATE UNIQUE INDEX implementer_jobs_one_per_thread
    ON public.implementer_jobs (team_id, generation, channel, root)
    WHERE state IN ('queued', 'working', 'blocked');

CREATE INDEX implementer_jobs_queued
    ON public.implementer_jobs (team_id, generation, created_at)
    WHERE state = 'queued';

-- Directions the requester sent to a job, applied in order, each once. Text
-- only: no column can change the model, the target, permissions or approval.
CREATE TABLE public.implementer_directions (
    seq bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    job_id uuid NOT NULL REFERENCES public.implementer_jobs(id) ON DELETE CASCADE,
    -- The Slack event that carried the direction. A redelivery is not queued twice.
    event_id text NOT NULL CHECK (event_id <> ''),
    actor text NOT NULL,
    text text NOT NULL CHECK (octet_length(text) BETWEEN 1 AND 4000),
    state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'applied', 'too_late')),
    created_at timestamp with time zone NOT NULL DEFAULT clock_timestamp(),
    settled_at timestamp with time zone,
    UNIQUE (job_id, event_id),
    CHECK ((settled_at IS NULL) = (state = 'pending'))
);

CREATE INDEX implementer_directions_pending
    ON public.implementer_directions (job_id, seq)
    WHERE state = 'pending';
