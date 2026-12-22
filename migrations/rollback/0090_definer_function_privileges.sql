-- Run as the migration role with psql -v ON_ERROR_STOP=1 -1 -f. No replica
-- has to stop: this only returns the four functions to PostgreSQL's default,
-- under which every role may call them. Grants made to the runtime role by
-- name stay in place.
GRANT EXECUTE ON FUNCTION public.hoot_native_mcp_live_read(uuid, uuid, text, uuid, boolean) TO PUBLIC;
GRANT EXECUTE ON FUNCTION public.hoot_native_mcp_record_read(uuid, uuid, uuid) TO PUBLIC;
GRANT EXECUTE ON FUNCTION public.hoot_native_mcp_delivery_read(uuid, uuid) TO PUBLIC;
GRANT EXECUTE ON FUNCTION public.hoot_configured_mcp_origins(text, bigint) TO PUBLIC;
-- A database migrated with psql alone has no sqlx ledger to correct.
DO $ledger$
BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 90;
    END IF;
END
$ledger$;
