ALTER TABLE connection_credentials DROP CONSTRAINT connection_credentials_provider_check,
    ADD CONSTRAINT connection_credentials_provider_check CHECK (provider IN ('openrouter','sentry','linear','datadog','github'));
ALTER TABLE workspace ADD COLUMN github_owner text NOT NULL DEFAULT '',
    ADD COLUMN github_key_revision bigint NOT NULL DEFAULT 0,
    DROP CONSTRAINT workspace_pending_sources_check,
    ADD CONSTRAINT workspace_pending_sources_check CHECK (pending_sources <@ ARRAY['linear','datadog','sentry','github']::text[]);
ALTER TABLE dashboard_session ADD COLUMN github_authorization jsonb;
