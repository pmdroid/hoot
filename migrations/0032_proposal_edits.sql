-- The deciding run owns delivery, under its existing channel and retention window.
ALTER TABLE queue_runs
    ADD COLUMN edit_of uuid,
    ADD COLUMN edit_ts text,
    ADD COLUMN edit_version smallint,
    ADD COLUMN edit_outcome jsonb,
    ADD CONSTRAINT proposal_edit CHECK (
        (edit_of IS NULL AND edit_ts IS NULL AND edit_version IS NULL AND edit_outcome IS NULL)
        OR (edit_of IS NOT NULL AND edit_ts IS NOT NULL AND edit_ts <> root
            AND edit_version IS NOT NULL AND
            ((edit_version = 1 AND edit_outcome IS NULL AND stage IN ('read','cancelled'))
             OR (edit_version = 2 AND edit_outcome IS NOT NULL AND stage <> 'read')))
    );
