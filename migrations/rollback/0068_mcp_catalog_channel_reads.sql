DROP FUNCTION hoot_mcp_catalog_delivery_reads(uuid,uuid,text);
DROP FUNCTION hoot_record_mcp_catalog_read(uuid,uuid,uuid);
DROP FUNCTION hoot_mcp_catalog_run_pins(uuid,uuid,text,uuid);
DROP TRIGGER pin_mcp_catalog_reads ON queue_runs;
DROP FUNCTION hoot_pin_mcp_catalog_reads();
DROP TABLE mcp_catalog_delivery_reads;
DROP TABLE mcp_catalog_run_reads;
DROP TABLE mcp_catalog_channel_reads;
