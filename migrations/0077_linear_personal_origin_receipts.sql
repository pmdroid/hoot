-- A verified personal Linear handoff pins the local receipt to the exact paired
-- binding and requester grant revisions. Previously stored origin rows remain
-- inert; the consumer requires these fields before it can send a notice.
ALTER TABLE linear_paws_notification_origins
  ADD COLUMN binding_id uuid,
  ADD COLUMN binding_revision bigint,
  ADD COLUMN personal_connection_revision bigint,
  ADD COLUMN personal_grant_generation bigint,
  ADD COLUMN linear_user_id uuid,
  ADD COLUMN linear_organization_id uuid,
  ADD COLUMN issue_identifier text,
  ADD CONSTRAINT linear_paws_origin_personal_fence CHECK (
    (binding_id IS NULL AND binding_revision IS NULL AND personal_grant_generation IS NULL
      AND personal_connection_revision IS NULL AND linear_user_id IS NULL AND linear_organization_id IS NULL AND issue_identifier IS NULL)
    OR
    (binding_id IS NOT NULL AND binding_revision IS NOT NULL AND binding_revision>0
      AND personal_grant_generation IS NOT NULL AND personal_grant_generation>0
      AND personal_connection_revision IS NOT NULL AND personal_connection_revision>0
      AND linear_user_id IS NOT NULL AND linear_organization_id IS NOT NULL
      AND issue_identifier IS NOT NULL AND issue_identifier ~ '^[A-Za-z0-9][A-Za-z0-9_-]{0,31}-[0-9]{1,16}$')
  );
