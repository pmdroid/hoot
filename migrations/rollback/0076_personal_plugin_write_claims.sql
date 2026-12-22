-- Do not roll back a deployment with live write claims: removing their
-- tombstones would permit duplicate submission of approved receipts.
LOCK TABLE personal_plugin_write_claims IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
  IF EXISTS (SELECT 1 FROM personal_plugin_write_claims) THEN
    RAISE EXCEPTION 'personal plugin write claims are not empty';
  END IF;
END $$;
DROP TABLE personal_plugin_write_claims;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 76;
    END IF;
END $$;
