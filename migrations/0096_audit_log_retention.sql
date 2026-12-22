-- Audit rows are kept for a configured period and then removed in small
-- batches by the periodic cleanup. The runtime role can only append to
-- audit_log, so this function deletes on its behalf. It never removes a row
-- younger than 30 days, whatever period the caller asks for.
CREATE FUNCTION public.hoot_expire_audit_log(keep_days integer, batch integer)
RETURNS bigint
LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $expire$
-- Identifiers follow insertion order, so the oldest rows are the lowest ones.
-- The primary key finds them, and then deletes them, without a scan of the
-- table or an index on the timestamp.
WITH expired AS (
    DELETE FROM public.audit_log WHERE id = ANY(ARRAY(
        SELECT oldest.id FROM (
            SELECT id,created_at FROM public.audit_log
            ORDER BY id LIMIT LEAST(GREATEST($2,1),10000)
        ) oldest
        WHERE oldest.created_at < now() - make_interval(days => GREATEST($1,30))
    ))
    RETURNING 1
)
SELECT count(*) FROM expired;
$expire$;
REVOKE EXECUTE ON FUNCTION public.hoot_expire_audit_log(integer,integer) FROM PUBLIC;
