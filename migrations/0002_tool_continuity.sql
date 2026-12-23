-- The stored conversation of a thread names the tools it used.
DROP FUNCTION public.hoot_native_mcp_recent_tools(uuid, uuid, uuid);
DROP FUNCTION public.hoot_native_mcp_record_tool(uuid, uuid, uuid, text);
ALTER TABLE public.native_mcp_delivery_reads DROP COLUMN tool_hashes;
DELETE FROM public.mcp_context WHERE kind = 'route';
ALTER TABLE public.mcp_context DROP CONSTRAINT mcp_context_kind_check,
    ADD CONSTRAINT mcp_context_kind_check CHECK (kind = 'catalog');
