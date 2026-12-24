-- Approvals and choices are shown in the thread, only to the person who asked.
ALTER TABLE public.queue_runs
    -- The visible line that says for whom the thread is waiting.
    ADD COLUMN waiting_ts text,
    DROP CONSTRAINT queue_runs_mcp_delivery_channel_check,
    ADD CONSTRAINT queue_runs_mcp_delivery_channel_check
        CHECK (mcp_delivery_channel ~ '^C[A-Z0-9]+$');
