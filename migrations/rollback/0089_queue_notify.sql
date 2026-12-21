-- Older binaries poll and never listen, so removing the triggers loses nothing.
DROP TRIGGER hoot_queue_notify ON public.thread_wakes;
DROP TRIGGER hoot_queue_notify ON public.queue_plans;
DROP TRIGGER hoot_queue_notify ON public.queue_runs;
DROP FUNCTION public.hoot_queue_notify();
