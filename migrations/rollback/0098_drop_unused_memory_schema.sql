-- Stop all newer replicas. Run as the migration role with psql -1.
-- This recreates the dropped note tables and columns EMPTY, with their
-- definitions from 0023 to 0046. It cannot restore the data that 0098
-- deleted: restore that from a backup taken before the upgrade. The two
-- columns come back at the end of their tables and with their defaults. The
-- optional memory_vectors table is not recreated.
CREATE TABLE note_scopes (
    scope bytea PRIMARY KEY,
    purged_at timestamptz NOT NULL DEFAULT '-infinity',
    index_generation bigint NOT NULL DEFAULT 0,
    index_sealed bytea,
    consolidated_generation bigint NOT NULL DEFAULT 0,
    consolidated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    consolidation_owner uuid,
    consolidation_until timestamptz NOT NULL DEFAULT '-infinity'
);

CREATE TABLE note_files (
    scope bytea NOT NULL REFERENCES note_scopes ON DELETE CASCADE,
    id uuid NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    expires_at timestamptz NOT NULL,
    sealed bytea NOT NULL,
    path_key bytea,
    durable boolean NOT NULL DEFAULT false,
    contributors bytea,
    PRIMARY KEY (scope, id)
);
CREATE INDEX note_files_expiry ON note_files (expires_at);
CREATE UNIQUE INDEX note_files_live_path ON note_files (scope, path_key)
    WHERE path_key IS NOT NULL;

CREATE TABLE note_operations (
    scope bytea NOT NULL REFERENCES note_scopes ON DELETE CASCADE,
    operation bytea NOT NULL,
    restrictions bytea NOT NULL,
    expires_at timestamptz NOT NULL,
    consumed boolean NOT NULL DEFAULT false,
    request bytea,
    file_id uuid,
    revision bigint,
    PRIMARY KEY (scope, operation)
);
CREATE INDEX note_operations_expiry ON note_operations (expires_at);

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
    forgotten_at timestamptz,
    path_key bytea,
    PRIMARY KEY (scope, file_id)
);
CREATE INDEX note_deletions_expiry ON note_deletions (deleted_at);
CREATE INDEX note_deletions_forgotten
    ON note_deletions (scope, path_key, forgotten_at)
    WHERE forgotten_at IS NOT NULL;

CREATE TABLE note_maintenance (
    team_id text PRIMARY KEY,
    lease_owner uuid,
    lease_until timestamptz NOT NULL DEFAULT '-infinity'
);

CREATE FUNCTION note_files_bump_index() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        UPDATE note_scopes SET index_generation=index_generation+1, index_sealed=NULL
        WHERE scope=OLD.scope;
        RETURN OLD;
    END IF;
    UPDATE note_scopes SET index_generation=index_generation+1, index_sealed=NULL
    WHERE scope=NEW.scope;
    IF TG_OP = 'UPDATE' AND OLD.scope IS DISTINCT FROM NEW.scope THEN
        UPDATE note_scopes SET index_generation=index_generation+1, index_sealed=NULL
        WHERE scope=OLD.scope;
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER note_files_bump_index
AFTER INSERT OR UPDATE OR DELETE ON note_files
FOR EACH ROW EXECUTE FUNCTION note_files_bump_index();

ALTER TABLE queue_runs ADD COLUMN learn_pending boolean NOT NULL DEFAULT false;
CREATE INDEX queue_learning_ready ON queue_runs(team_id,generation,received_at,id)
    WHERE learn_pending AND stage='sent';
ALTER TABLE workspace ADD COLUMN workspace_memory boolean NOT NULL DEFAULT false;

DO $ledger$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 98;
    END IF;
END $ledger$;
