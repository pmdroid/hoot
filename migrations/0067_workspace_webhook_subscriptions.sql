-- A verified subscription may cover a whole workspace. Pending bindings
-- continue to have no subscription identity or authenticated event access.
ALTER TABLE paws_webhook_bindings DROP CONSTRAINT paws_webhook_bindings_check;
ALTER TABLE paws_webhook_bindings ADD CONSTRAINT paws_webhook_bindings_scope_check CHECK (
    (expires_at IS NOT NULL AND subscription IS NULL AND workspace_id IS NULL
        AND project_id IS NULL AND subscription_revision IS NULL)
    OR (expires_at IS NULL AND subscription IS NOT NULL AND workspace_id IS NOT NULL
        AND subscription_revision > 0 AND subscription_revision IS NOT NULL)
);
-- Existing inbox receipts have no saved project, but were verified against
-- their exact project-scoped tag. Only those bindings may read legacy rows.
ALTER TABLE paws_notification_events ADD COLUMN project_id text;
