-- Manual rollback of 0020_visuals.sql before redeploying a build without it.
-- sqlx ignores this directory. Run as the migration role with every replica
-- of the newer build stopped:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0020_visuals.sql
-- Only stored visual versions are lost. Images already posted in Slack stay,
-- and their Download HTML and Regenerate buttons stop working.
DROP TABLE visual_artifacts;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 20;
    END IF;
END $$;
