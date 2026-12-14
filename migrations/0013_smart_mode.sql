-- Keep existing channel choices. Broadening intake requires admin consent.
ALTER TABLE workspace
    DROP CONSTRAINT workspace_reply_mode_check,
    ADD CONSTRAINT workspace_reply_mode_check CHECK (reply_mode IN ('smart','threads','mentions','all')),
    ALTER COLUMN reply_mode SET DEFAULT 'mentions';
