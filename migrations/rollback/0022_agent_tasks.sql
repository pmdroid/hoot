-- Manual rollback of 0022_agent_tasks.sql before redeploying a build
-- without it. sqlx ignores this directory. Run as the migration role with
-- every replica of the newer build stopped:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0022_agent_tasks.sql
-- Cloud agent grants, bindings and task records
-- are dropped. Saved Apps settings and encrypted keys stay in plugin_settings
-- and plugin_credentials, so re-applying 0022 and saving the setup again
-- restores access. Remote tasks keep running at the provider.
DROP TRIGGER IF EXISTS channel_settings_agent_grants ON channel_settings;
DROP TRIGGER IF EXISTS agent_bindings_grants ON agent_bindings;
DELETE FROM channel_grants WHERE origin = 'plugin' AND 'agents' = ANY (capabilities);
DROP FUNCTION IF EXISTS hoot_agent_grants_trigger();
DROP FUNCTION IF EXISTS hoot_sync_agent_grants(text);
DROP TABLE IF EXISTS agent_bindings;
DROP TABLE IF EXISTS agent_tasks;
DELETE FROM _sqlx_migrations WHERE version = 22;
