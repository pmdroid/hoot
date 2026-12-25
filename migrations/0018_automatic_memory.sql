ALTER TABLE public.channel_settings
    ADD COLUMN conversation_recall boolean NOT NULL DEFAULT true;

ALTER TABLE public.queue_threads
    ADD COLUMN recall_run uuid,
    ADD COLUMN recall_due timestamptz,
    ADD COLUMN recall_floor bigint NOT NULL DEFAULT 0;

ALTER TABLE public.thread_turns
    ADD COLUMN recall_eligible boolean NOT NULL DEFAULT false;

CREATE INDEX pending_recall ON public.queue_threads (team_id, generation, recall_due)
    WHERE recall_run IS NOT NULL;

ALTER TABLE public.memory_documents
    ADD COLUMN automatic_lines integer[] NOT NULL DEFAULT '{}';

ALTER TABLE public.memory_changes DROP CONSTRAINT memory_changes_source_check;
ALTER TABLE public.memory_changes ADD CONSTRAINT memory_changes_source_check
    CHECK (source IN ('dashboard','slack','automatic'));

UPDATE public.queue_threads SET recall_floor=seq, recall_run=NULL, recall_due=NULL;
