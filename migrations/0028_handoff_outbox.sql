ALTER TABLE handoff_destinations
    ADD COLUMN state text NOT NULL DEFAULT 'resolved'
        CHECK (state IN ('resolved','preview','approved','cancelled','reconcile','sent','closed')),
    ADD COLUMN grant_digest bytea,
    ADD COLUMN draft bytea,
    ADD COLUMN continuing boolean NOT NULL DEFAULT false,
    ADD COLUMN reply_ts text;

CREATE INDEX handoff_continuations ON handoff_destinations(channel,root,target_revision)
    WHERE continuing AND reply_ts IS NOT NULL;

ALTER TABLE queue_runs ADD COLUMN handoff_evidence boolean NOT NULL DEFAULT false;
