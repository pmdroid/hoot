-- The lease-checked native MCP read functions (0078) and the configured
-- origin projection (0079) run with the schema owner's rights. PostgreSQL
-- lets every role call a new function unless that is revoked, and these four
-- were left at that default. The runtime role is granted them by name in the
-- documented runtime grant block; no other role needs them. The definer
-- functions of 0070, 0071, 0082 and 0083 were already restricted this way.
--
-- Apply the runtime grant block before this migration when the service role
-- is running: it has to hold its own EXECUTE grant on all four first.
REVOKE ALL ON FUNCTION public.hoot_native_mcp_live_read(uuid, uuid, text, uuid, boolean) FROM PUBLIC;
REVOKE ALL ON FUNCTION public.hoot_native_mcp_record_read(uuid, uuid, uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION public.hoot_native_mcp_delivery_read(uuid, uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION public.hoot_configured_mcp_origins(text, bigint) FROM PUBLIC;
