DROP FUNCTION public.hoot_native_mcp_live_write(uuid,uuid,uuid,boolean);
ALTER TABLE native_mcp_channel_reads DROP COLUMN writes;
DO $ledger$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 97;
    END IF;
END $ledger$;
