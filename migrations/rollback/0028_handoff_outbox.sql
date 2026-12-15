DELETE FROM handoff_destinations;
ALTER TABLE handoff_destinations DROP COLUMN state, DROP COLUMN draft, DROP COLUMN grant_digest,
    DROP COLUMN continuing, DROP COLUMN reply_ts;
ALTER TABLE queue_runs DROP COLUMN handoff_evidence;
