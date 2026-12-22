DROP FUNCTION public.hoot_native_mcp_recent_tools(uuid,uuid,uuid);
DROP FUNCTION public.hoot_native_mcp_record_tool(uuid,uuid,uuid,text);
ALTER TABLE public.native_mcp_delivery_reads DROP COLUMN tool_hashes;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 82;
    END IF;
END $$;
