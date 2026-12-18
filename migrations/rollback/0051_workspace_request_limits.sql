ALTER TABLE workspace
  DROP COLUMN request_cost_micros,
  DROP COLUMN request_timeout_secs,
  DROP COLUMN request_limits_revision;
