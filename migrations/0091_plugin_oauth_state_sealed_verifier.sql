-- The PKCE verifier of a pending plugin sign-in is stored encrypted with the
-- installation key, bound to the workspace, plugin, connection, browser
-- session and state digest. The older plain `verifier` column stays so a
-- sign-in that was started before the upgrade can still finish within its
-- ten minutes; new rows leave it empty.
ALTER TABLE plugin_oauth_state
    ADD COLUMN verifier_key_id text,
    ADD COLUMN verifier_nonce bytea CHECK (octet_length(verifier_nonce) = 24),
    ADD COLUMN verifier_ciphertext bytea CHECK (octet_length(verifier_ciphertext) >= 16),
    ADD CONSTRAINT plugin_oauth_state_sealed_verifier CHECK (
        num_nonnulls(verifier_key_id, verifier_nonce, verifier_ciphertext) IN (0, 3)
        AND (verifier IS NULL OR verifier_ciphertext IS NULL)
    );
