-- A channel may share several approved native MCP connections. Each grant
-- stays independent: its own approval, scope revision, write switch and
-- connection policy. An approval names exactly one connection, so one grant
-- per approval is one grant per connection. Existing single grants keep
-- their ids, approvals and switches; nothing is copied or removed.
ALTER TABLE native_mcp_channel_reads DROP CONSTRAINT native_mcp_channel_reads_pkey;
ALTER TABLE native_mcp_channel_reads
    ADD PRIMARY KEY (team_id,generation,channel,approval_id);

-- A run pins every live grant of its channel and scope at admission, and
-- keeps one delivery receipt per grant it actually used.
ALTER TABLE native_mcp_run_reads DROP CONSTRAINT native_mcp_run_reads_pkey;
ALTER TABLE native_mcp_run_reads ADD PRIMARY KEY (run_id,grant_id);
ALTER TABLE native_mcp_delivery_reads DROP CONSTRAINT native_mcp_delivery_reads_pkey;
ALTER TABLE native_mcp_delivery_reads ADD PRIMARY KEY (run_id,grant_id);

-- Record one more used grant without touching the receipts of the others.
-- The no-op update keeps the stored tool hashes and still returns the row.
CREATE OR REPLACE FUNCTION hoot_native_mcp_record_read(attempt uuid, claim uuid, selected uuid)
RETURNS boolean
LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $record$
WITH saved AS (
    INSERT INTO public.native_mcp_delivery_reads(run_id,grant_id)
    SELECT attempt,p.grant_id FROM public.hoot_native_mcp_live_read(attempt,claim,'read',selected,false) p
    WHERE p.grant_id=selected
    ON CONFLICT(run_id,grant_id) DO UPDATE SET grant_id=excluded.grant_id RETURNING 1
)
SELECT EXISTS(SELECT FROM saved);
$record$;
