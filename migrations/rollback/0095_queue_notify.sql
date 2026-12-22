-- Older binaries poll and never listen, so removing the triggers loses nothing.
DROP TRIGGER hoot_queue_notify ON public.thread_wakes;
DROP TRIGGER hoot_queue_notify ON public.queue_plans;
DROP TRIGGER hoot_queue_notify ON public.queue_runs;
DROP FUNCTION public.hoot_queue_notify();
DO $ledger$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 95;
    END IF;
END $ledger$;
