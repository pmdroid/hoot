DROP TABLE plugin_reviews, plugin_workers;
ALTER TABLE plugin_oauth_state DROP COLUMN login_url;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 30;
    END IF;
END $$;
