-- Run this manually, with the application stopped, before starting a binary
-- that does not contain migration 0091. Pending plugin sign-ins that hold an
-- encrypted verifier cannot be finished by the older binary, so they are
-- removed; the people concerned start the sign-in again.
DELETE FROM plugin_oauth_state WHERE verifier_ciphertext IS NOT NULL;
ALTER TABLE plugin_oauth_state
    DROP CONSTRAINT plugin_oauth_state_sealed_verifier,
    DROP COLUMN verifier_key_id,
    DROP COLUMN verifier_nonce,
    DROP COLUMN verifier_ciphertext;
DO $ledger$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 91;
    END IF;
END $ledger$;
