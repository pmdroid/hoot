-- Sealed per-scope index cache keyed by a content generation marker.
ALTER TABLE note_scopes
    ADD COLUMN index_generation bigint NOT NULL DEFAULT 0,
    ADD COLUMN index_sealed bytea;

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
