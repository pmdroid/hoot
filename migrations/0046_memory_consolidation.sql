-- Per-audience consolidation lease and trigger state. Encrypted contributor
-- revision IDs support forget propagation without plaintext provenance.
ALTER TABLE note_scopes
    ADD COLUMN consolidated_generation bigint NOT NULL DEFAULT 0,
    ADD COLUMN consolidated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    ADD COLUMN consolidation_owner uuid,
    ADD COLUMN consolidation_until timestamptz NOT NULL DEFAULT '-infinity';
ALTER TABLE note_files ADD COLUMN contributors bytea;
