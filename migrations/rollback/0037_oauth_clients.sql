DROP TABLE plugin_oauth_clients;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 37;
    END IF;
END $$;
