DROP FUNCTION public.hoot_configured_mcp_origins(text, bigint);
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 79;
    END IF;
END $$;
