-- New rows separate durable provenance from raw source admission expiry.
-- Existing rows default to legacy semantics and keep their recorded deadlines.
ALTER TABLE note_files ADD COLUMN durable boolean NOT NULL DEFAULT false;

-- Per-path forget provenance fences old work without storing content. The
-- tombstone hides rows immediately; cleanup removes ciphertext separately.
ALTER TABLE note_deletions
    ADD COLUMN forgotten_at timestamptz,
    ADD COLUMN path_key bytea;
CREATE INDEX note_deletions_forgotten
    ON note_deletions (scope, path_key, forgotten_at)
    WHERE forgotten_at IS NOT NULL;

-- A short replica-safe lease for scheduled note maintenance.
CREATE TABLE note_maintenance (
    team_id text PRIMARY KEY,
    lease_owner uuid,
    lease_until timestamptz NOT NULL DEFAULT '-infinity'
);
