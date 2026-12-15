ALTER TABLE queue_threads
    ADD COLUMN summary_run uuid,
    ADD COLUMN summary_token uuid,
    ADD COLUMN summary_until timestamptz,
    ADD COLUMN summary_attempt bigint NOT NULL DEFAULT 0,
    ADD COLUMN evidence_epoch uuid NOT NULL DEFAULT gen_random_uuid();
CREATE INDEX pending_summary ON queue_threads(team_id,generation,summary_until)
    WHERE summary_run IS NOT NULL;

ALTER TABLE queue_runs ADD COLUMN evidence_epoch uuid, ADD COLUMN evidence_until timestamptz;

-- Publishing a newer summary preserves evidence. Removing or restricting a
-- source invalidates even answers already waiting for another replica to send.
CREATE FUNCTION hoot_fence_summary() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.history_version <> OLD.history_version AND NEW.checkpoint IS NULL THEN
        NEW.evidence_epoch := gen_random_uuid();
        NEW.summary_token := NULL;
        NEW.summary_until := NULL;
        NEW.summary_attempt := 0;
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER fence_summary BEFORE UPDATE ON queue_threads
    FOR EACH ROW EXECUTE FUNCTION hoot_fence_summary();
