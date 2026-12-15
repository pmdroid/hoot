-- Manual rollback of 0018_plugin_broker.sql before redeploying a build
-- without it. sqlx ignores this directory. Run as the migration role with
-- every replica of the newer build stopped:
--   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0018_plugin_broker.sql
-- Bundled providers keep their grants in connection_credentials and
-- plugin_credentials, which this migration did not change. Review
-- plugin_write_receipts rows in 'started' or 'uncertain' first: they are
-- writes whose external effect is unknown.
DROP TABLE plugin_write_receipts;
DROP TABLE plugin_grants;
DROP TABLE plugin_oauth_state;
DELETE FROM _sqlx_migrations WHERE version = 18;
