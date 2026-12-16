-- Optional operator-applied DDL for PAS-4091. Never run by `hoot migrate`.
-- Install pgvector first, apply this as the schema owner, then grant the
-- runtime role SELECT, INSERT, UPDATE, DELETE on memory_vectors.
CREATE EXTENSION IF NOT EXISTS vector;

CREATE TABLE memory_vectors (
    scope bytea NOT NULL,
    file_id uuid NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    model_key bytea NOT NULL,
    dimensions integer NOT NULL CHECK (dimensions > 0),
    embedding vector NOT NULL,
    PRIMARY KEY (scope, file_id, revision, model_key, dimensions)
);
REVOKE ALL ON memory_vectors FROM PUBLIC;
