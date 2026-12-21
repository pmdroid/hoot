-- Dropping claims could allow duplicate allocation, so roll back only before
-- any calls have been attempted.
BEGIN;
LOCK TABLE native_mcp_dcr_attempts IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM native_mcp_dcr_attempts) THEN
        RAISE EXCEPTION 'native MCP DCR attempts are not empty';
    END IF;
END $$;
DROP TABLE native_mcp_dcr_attempts;
DELETE FROM _sqlx_migrations WHERE version=84;
COMMIT;
