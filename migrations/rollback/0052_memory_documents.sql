-- Rollback of 0052_memory_documents.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0052_memory_documents.sql
-- Data loss: every MEMORY.md document and the direct-message receipts. The
-- older entry tables were never changed by this migration and stay as they
-- are. Take a backup first if the documents matter.
DROP TABLE memory_dm_receipts;
DROP TABLE memory_documents;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 52;
    END IF;
END $$;
