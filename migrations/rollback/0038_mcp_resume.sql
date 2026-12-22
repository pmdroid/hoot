UPDATE queue_runs SET stage='cancelled',token=NULL,lease_until=NULL WHERE mcp_ticket IS NOT NULL;
DROP TRIGGER clear_mcp_pause ON queue_runs;
DROP FUNCTION clear_mcp_pause();
ALTER TABLE queue_runs DROP COLUMN mcp_ticket, DROP COLUMN mcp_sealed, DROP COLUMN mcp_until, DROP COLUMN mcp_choice;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 38;
    END IF;
END $$;
