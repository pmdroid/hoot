ALTER TABLE queue_runs
    ADD COLUMN slack_parts jsonb,
    ADD COLUMN part_id uuid,
    ADD COLUMN part_receipts jsonb NOT NULL DEFAULT '{}';
CREATE UNIQUE INDEX queue_part_id ON queue_runs(part_id) WHERE part_id IS NOT NULL;
