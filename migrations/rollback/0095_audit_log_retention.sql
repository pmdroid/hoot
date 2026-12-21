-- Stop all newer replicas before rolling back audit retention.
DROP FUNCTION public.hoot_expire_audit_log(integer,integer);
