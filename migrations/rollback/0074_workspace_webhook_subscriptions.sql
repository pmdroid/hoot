LOCK TABLE paws_webhook_bindings IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
  IF EXISTS (SELECT 1 FROM paws_webhook_bindings
             WHERE subscription IS NOT NULL AND project_id IS NULL) THEN
    RAISE EXCEPTION 'disconnect workspace webhook subscriptions before rollback';
  END IF;
END $$;
ALTER TABLE paws_webhook_bindings DROP CONSTRAINT paws_webhook_bindings_scope_check;
ALTER TABLE paws_webhook_bindings ADD CONSTRAINT paws_webhook_bindings_check CHECK (
    (expires_at IS NOT NULL AND subscription IS NULL AND workspace_id IS NULL
        AND project_id IS NULL AND subscription_revision IS NULL)
    OR (expires_at IS NULL AND subscription IS NOT NULL AND workspace_id IS NOT NULL
        AND project_id IS NOT NULL AND subscription_revision > 0 AND subscription_revision IS NOT NULL)
);
ALTER TABLE paws_notification_events DROP COLUMN project_id;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 74;
    END IF;
END $$;
