ALTER TABLE queue_runs DROP CONSTRAINT proposal_edit,
    DROP COLUMN edit_of, DROP COLUMN edit_ts, DROP COLUMN edit_version, DROP COLUMN edit_outcome;
