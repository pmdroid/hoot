-- Do not roll back a deployment with live write claims: removing their
-- tombstones would permit duplicate submission of approved receipts.
BEGIN;
LOCK TABLE personal_plugin_write_claims IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
  IF EXISTS (SELECT 1 FROM personal_plugin_write_claims) THEN
    RAISE EXCEPTION 'personal plugin write claims are not empty';
  END IF;
END $$;
DROP TABLE personal_plugin_write_claims;
DELETE FROM _sqlx_migrations WHERE version = 76;
COMMIT;
