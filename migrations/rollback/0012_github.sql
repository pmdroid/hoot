-- Rollback of 0012_github.sql. Stop every replica of the newer build,
-- then run as the migration role:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0012_github.sql
-- Data loss: the stored GitHub credential, the GitHub owner setting, pending
-- GitHub authorizations and GitHub's place among the sources that wait for
-- approval. The older checks cannot hold those values.
ALTER TABLE dashboard_session DROP COLUMN github_authorization;
DELETE FROM connection_credentials WHERE provider = 'github';
ALTER TABLE connection_credentials DROP CONSTRAINT connection_credentials_provider_check,
    ADD CONSTRAINT connection_credentials_provider_check CHECK (provider IN ('openrouter','sentry','linear','datadog'));
UPDATE workspace SET pending_sources=array_remove(pending_sources,'github')
 WHERE 'github' = ANY (pending_sources);
ALTER TABLE workspace DROP COLUMN github_owner, DROP COLUMN github_key_revision,
    DROP CONSTRAINT workspace_pending_sources_check,
    ADD CONSTRAINT workspace_pending_sources_check
        CHECK (pending_sources <@ ARRAY['sentry','linear','datadog']::text[]);
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 12;
    END IF;
END $$;
