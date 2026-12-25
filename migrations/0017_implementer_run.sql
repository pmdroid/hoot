-- What a background Implementer job runs under, fixed when it is admitted.
--
-- model_pin is the pinned model with its revision, limits and prices, never a
-- key. scope_revision and sandbox_revision are the channel's scope and
-- sandbox revisions the chat turn was offered the Implementer under. Every
-- sandbox action and the final delivery compare them with the live channel,
-- so pausing the channel, a new scope or turning the sandbox off and on again
-- stops the job and suppresses its result. Rows admitted before this column
-- existed have none, and every check denies them.
ALTER TABLE public.implementer_jobs
    ADD COLUMN model_pin jsonb,
    ADD COLUMN scope_revision bigint,
    ADD COLUMN sandbox_revision bigint,
    ADD CONSTRAINT implementer_jobs_pin_object
        CHECK (model_pin IS NULL OR jsonb_typeof(model_pin) = 'object');
