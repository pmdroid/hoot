-- Existing connections retain their approved visibility. New sources can be
-- configured independently while a channel continues using its approved set.
ALTER TABLE workspace ADD COLUMN pending_sources text[] NOT NULL DEFAULT '{}'
    CHECK (pending_sources <@ ARRAY['sentry','linear','datadog']::text[]);
