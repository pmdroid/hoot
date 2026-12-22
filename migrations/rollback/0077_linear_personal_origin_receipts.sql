ALTER TABLE linear_paws_notification_origins
  DROP CONSTRAINT linear_paws_origin_personal_fence,
  DROP COLUMN issue_identifier,
  DROP COLUMN linear_organization_id,
  DROP COLUMN linear_user_id,
  DROP COLUMN personal_grant_generation,
  DROP COLUMN personal_connection_revision,
  DROP COLUMN binding_revision,
  DROP COLUMN binding_id;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 77;
    END IF;
END $$;
