ALTER TABLE workspace
  ADD COLUMN request_cost_micros integer CHECK (request_cost_micros BETWEEN 100000 AND 3600000),
  ADD COLUMN request_timeout_secs integer CHECK (request_timeout_secs BETWEEN 5 AND 120),
  ADD COLUMN request_limits_revision bigint NOT NULL DEFAULT 0 CHECK (request_limits_revision >= 0);
