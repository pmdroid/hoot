-- A second queue on confirmed rows. No backfill or additional copy of evidence.
ALTER TABLE queue_runs ADD COLUMN learn_pending boolean NOT NULL DEFAULT false;
CREATE INDEX queue_learning_ready ON queue_runs(team_id,generation,received_at,id)
    WHERE learn_pending AND stage='sent';
