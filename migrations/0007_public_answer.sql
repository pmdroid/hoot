-- The answer after an approval: 'public' until it is posted in the thread,
-- then 'posted'. Without a state it belongs under the private card.
ALTER TABLE public.queue_runs ADD COLUMN reply_state text
    CONSTRAINT queue_runs_reply_state_check CHECK (reply_state IN ('public', 'posted'));
