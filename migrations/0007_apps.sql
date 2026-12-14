ALTER TABLE connection_credentials DROP CONSTRAINT connection_credentials_provider_check,
    ADD CONSTRAINT connection_credentials_provider_check CHECK (provider IN ('openrouter','sentry','linear','datadog'));

ALTER TABLE workspace
    ADD COLUMN linear_project text NOT NULL DEFAULT '',
    ADD COLUMN linear_key_revision bigint NOT NULL DEFAULT 0,
    ADD COLUMN datadog_monitor text NOT NULL DEFAULT '',
    ADD COLUMN datadog_key_revision bigint NOT NULL DEFAULT 0;
