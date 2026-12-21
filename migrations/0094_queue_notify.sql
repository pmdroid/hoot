-- Wake idle workers when queue work appears, so they no longer poll every
-- 400 ms. The payload names the workspace and its generation, never content.
-- Notifications are a hint: workers keep a timer for work that becomes due by
-- time and a slow poll, and poll quickly again when they cannot listen.
CREATE FUNCTION public.hoot_queue_notify() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $notify$
BEGIN
    PERFORM pg_notify('hoot_queue', NEW.team_id || ':' || NEW.generation::text);
    RETURN NULL;
END
$notify$;
REVOKE ALL ON FUNCTION public.hoot_queue_notify() FROM PUBLIC;

-- The columns a claim depends on, without the lease columns. A heartbeat only
-- extends a lease, and an expiring lease is found by the workers' timer.
CREATE TRIGGER hoot_queue_notify
    AFTER INSERT OR UPDATE OF stage, ready_at, admitted, edit_version, mcp_ticket
    ON public.queue_runs
    FOR EACH ROW EXECUTE FUNCTION public.hoot_queue_notify();
-- A new plan revision or delivery time can be due before the next slow poll.
CREATE TRIGGER hoot_queue_notify
    AFTER INSERT OR UPDATE OF revision, ready_at
    ON public.queue_plans
    FOR EACH ROW EXECUTE FUNCTION public.hoot_queue_notify();
-- A scheduled wake can be due within a second.
CREATE TRIGGER hoot_queue_notify
    AFTER INSERT ON public.thread_wakes
    FOR EACH ROW EXECUTE FUNCTION public.hoot_queue_notify();
