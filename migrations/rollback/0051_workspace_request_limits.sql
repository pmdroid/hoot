ALTER TABLE workspace
  DROP COLUMN request_cost_micros,
  DROP COLUMN request_timeout_secs,
  DROP COLUMN request_limits_revision;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 51;
    END IF;
END $$;
