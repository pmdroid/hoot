DROP FUNCTION public.hoot_native_mcp_delivery_read(uuid,uuid);
DROP FUNCTION public.hoot_native_mcp_record_read(uuid,uuid,uuid);
DROP FUNCTION public.hoot_native_mcp_live_read(uuid,uuid,text,uuid,boolean);
DROP TRIGGER hoot_pin_native_mcp_reads ON queue_runs;
DROP FUNCTION public.hoot_pin_native_mcp_reads();
DROP TABLE native_mcp_delivery_reads;
DROP TABLE native_mcp_run_reads;
DROP TABLE native_mcp_channel_reads;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 78;
    END IF;
END $$;
