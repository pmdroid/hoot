-- Stop all newer replicas before rolling back audit retention.
DROP FUNCTION public.hoot_expire_audit_log(integer,integer);
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 95;
    END IF;
END $$;
