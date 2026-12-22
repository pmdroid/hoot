-- Rolling back would have to drop grants or receipts, so refuse instead.
-- Remove the extra channel grants in the dashboard and let pinned runs
-- finish (or expire) first.
DO $refuse$
BEGIN
    IF EXISTS(SELECT FROM native_mcp_channel_reads
              GROUP BY team_id,generation,channel HAVING count(*)>1) THEN
        RAISE EXCEPTION 'a channel shares more than one native MCP connection; remove the extra grants before rolling back 0100';
    END IF;
    IF EXISTS(SELECT FROM native_mcp_run_reads GROUP BY run_id HAVING count(*)>1)
       OR EXISTS(SELECT FROM native_mcp_delivery_reads GROUP BY run_id HAVING count(*)>1) THEN
        RAISE EXCEPTION 'runs used more than one native MCP connection; let them finish before rolling back 0100';
    END IF;
END;
$refuse$;

CREATE OR REPLACE FUNCTION hoot_native_mcp_record_read(attempt uuid, claim uuid, selected uuid)
RETURNS boolean
LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $record$
WITH saved AS (
    INSERT INTO public.native_mcp_delivery_reads(run_id,grant_id)
    SELECT attempt,p.grant_id FROM public.hoot_native_mcp_live_read(attempt,claim,'read',selected,false) p
    WHERE p.grant_id=selected
    ON CONFLICT(run_id) DO UPDATE SET grant_id=excluded.grant_id RETURNING 1
)
SELECT EXISTS(SELECT FROM saved);
$record$;

ALTER TABLE native_mcp_delivery_reads DROP CONSTRAINT native_mcp_delivery_reads_pkey;
ALTER TABLE native_mcp_delivery_reads ADD PRIMARY KEY (run_id);
ALTER TABLE native_mcp_run_reads DROP CONSTRAINT native_mcp_run_reads_pkey;
ALTER TABLE native_mcp_run_reads ADD PRIMARY KEY (run_id);
ALTER TABLE native_mcp_channel_reads DROP CONSTRAINT native_mcp_channel_reads_pkey;
ALTER TABLE native_mcp_channel_reads ADD PRIMARY KEY (team_id,generation,channel);
DO $ledger$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 100;
    END IF;
END $ledger$;
