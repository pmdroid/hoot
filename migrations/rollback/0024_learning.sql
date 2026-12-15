-- Stop newer replicas and run as the migration role with psql -1.
ALTER TABLE queue_runs DROP COLUMN learn_pending;
DELETE FROM _sqlx_migrations WHERE version = 24;
