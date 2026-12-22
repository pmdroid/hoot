DROP TABLE plugin_notices, plugin_checks, plugin_provenance;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 31;
    END IF;
END $$;
