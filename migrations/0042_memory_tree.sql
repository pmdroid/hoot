-- Keyed path lookup, immutable revisions and soft-delete tombstones. Paths,
-- titles, bodies and provenance stay inside authenticated envelopes.
ALTER TABLE note_files ADD COLUMN path_key bytea;
CREATE UNIQUE INDEX note_files_live_path ON note_files (scope, path_key)
    WHERE path_key IS NOT NULL;

CREATE TABLE note_revisions (
    scope bytea NOT NULL,
    file_id uuid NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    path_key bytea NOT NULL,
    source_run uuid,
    actor bytea,
    generation bigint NOT NULL,
    updated_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    sealed bytea NOT NULL,
    PRIMARY KEY (scope, file_id, revision)
);
CREATE INDEX note_revisions_expiry ON note_revisions (expires_at);

CREATE TABLE note_deletions (
    scope bytea NOT NULL,
    file_id uuid NOT NULL,
    deleted_at timestamptz NOT NULL,
    operation bytea,
    PRIMARY KEY (scope, file_id)
);
CREATE INDEX note_deletions_expiry ON note_deletions (deleted_at);

ALTER TABLE note_operations
    ADD COLUMN request bytea,
    ADD COLUMN file_id uuid,
    ADD COLUMN revision bigint;
