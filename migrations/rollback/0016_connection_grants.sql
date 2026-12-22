-- Manual rollback of 0016_connection_grants.sql before redeploying a build
-- without it. sqlx ignores this directory. Run as the migration role with
-- every replica of the newer build stopped:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0016_connection_grants.sql
-- The legacy workspace columns stayed authoritative for settings writes, so
-- no access data is lost. Grants with origin 'plugin' are dropped and the
-- restored provider checks fail while a non-legacy plugin ID is stored. In
-- that case remove those rows first.
DROP TRIGGER queue_runs_grants ON queue_runs;
DROP FUNCTION hoot_run_grants();
ALTER TABLE queue_runs DROP COLUMN grants;
ALTER TABLE audit_log DROP COLUMN plugin_id, DROP COLUMN connection_id, DROP COLUMN grant_revision;

DROP VIEW channel_workspace;
CREATE VIEW channel_workspace AS
 SELECT w.team_id,w.generation,w.active AND c.active AS active,c.channel,c.scope_revision,
        w.model_revision,w.model,w.tools,w.org,w.project,w.project_id,w.environment,w.revision,
        w.linear_scope,w.linear_oauth,w.linear_writes,c.reply_mode,w.github_owner,w.datadog_site,c.pending_sources
 FROM workspace w JOIN channel_settings c USING(team_id,generation);

DROP TRIGGER channel_settings_legacy_grants ON channel_settings;
DROP TRIGGER workspace_legacy_grants ON workspace;
DROP FUNCTION hoot_legacy_grants_trigger();
DROP FUNCTION hoot_sync_legacy_grants(text, bigint);
DROP TABLE channel_grants;

ALTER TABLE connection_credentials DROP CONSTRAINT connection_credentials_provider_check,
    ADD CONSTRAINT connection_credentials_provider_check
        CHECK (provider IN ('openrouter','sentry','linear','datadog','github'));
ALTER TABLE workspace ADD CONSTRAINT workspace_pending_sources_check
    CHECK (pending_sources <@ ARRAY['linear','datadog','sentry','github']::text[]);
ALTER TABLE channel_settings ADD CONSTRAINT channel_settings_pending_sources_check
    CHECK (pending_sources <@ ARRAY['linear','datadog','sentry','github']);
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 16;
    END IF;
END $$;
