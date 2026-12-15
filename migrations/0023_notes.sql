-- Opaque HMAC namespace and operation keys. No Slack identifiers, paths,
-- provenance, titles or bodies in cleartext. The namespace row serializes
-- writes and fences work admitted before a privacy purge.
CREATE TABLE note_scopes (
    scope bytea PRIMARY KEY,
    purged_at timestamptz NOT NULL DEFAULT '-infinity'
);

-- One authenticated envelope contains the index entry and all revisions.
CREATE TABLE note_files (
    scope bytea NOT NULL REFERENCES note_scopes ON DELETE CASCADE,
    id uuid NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    expires_at timestamptz NOT NULL,
    sealed bytea NOT NULL,
    PRIMARY KEY (scope, id)
);
CREATE INDEX note_files_expiry ON note_files (expires_at);

-- Pending work and consumed receipts contain no conversation data.
CREATE TABLE note_operations (
    scope bytea NOT NULL REFERENCES note_scopes ON DELETE CASCADE,
    operation bytea NOT NULL,
    restrictions bytea NOT NULL,
    expires_at timestamptz NOT NULL,
    consumed boolean NOT NULL DEFAULT false,
    PRIMARY KEY (scope, operation)
);
CREATE INDEX note_operations_expiry ON note_operations (expires_at);
