//! Host-only contract for a personal OAuth grant. Not wired to any routes.
//!
//! Storage must atomically take a pending row by hashed state, binding and
//! browser session, and commit a grant only with an exact fence match. Do not
//! use the existing shared connection key or pass these values to plugins.
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

const STATE_TTL: i64 = 600;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PersonalBinding {
    pub workspace: String,
    pub workspace_generation: i64,
    // Opaque, verified Hoot member identity, not a display name or email.
    pub member: String,
    pub provider: String,
    pub connection: String,
}

/// Persistence compares this atomically with the current row to finish
/// linking or refresh. Retain the generation on unlink (a tombstone) so a
/// stale refresh or callback cannot recreate the grant.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct GrantFence {
    pub connection_revision: i64,
    pub grant_generation: i64,
}

pub(crate) struct PersonalConsent {
    pub state_digest: String,
    pub binding: PersonalBinding,
    pub browser_session: String,
    pub fence: GrantFence,
    pub expires_at: i64,
    pub(crate) verifier: Zeroizing<String>,
}

pub(crate) struct StartProof {
    pub state: Zeroizing<String>,
    pub challenge: String,
}

pub(crate) struct ExchangePermit {
    binding: PersonalBinding,
    fence: GrantFence,
    pub verifier: Zeroizing<String>,
}

impl PersonalConsent {
    pub(crate) fn new(
        binding: PersonalBinding,
        browser_session: String,
        fence: GrantFence,
        now: i64,
    ) -> Result<(Self, StartProof)> {
        ensure!(
            !binding.workspace.is_empty()
                && !binding.member.is_empty()
                && !binding.provider.is_empty()
                && !binding.connection.is_empty()
                && !browser_session.is_empty(),
            "missing personal consent binding"
        );
        let expires_at = now
            .checked_add(STATE_TTL)
            .ok_or_else(|| anyhow::anyhow!("invalid consent clock"))?;
        let state = Zeroizing::new(URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>()));
        let verifier = Zeroizing::new(URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>()));
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        Ok((
            Self {
                state_digest: super::state_digest(&state),
                binding,
                browser_session,
                fence,
                expires_at,
                verifier,
            },
            StartProof { state, challenge },
        ))
    }

    /// Call only after atomically consuming the matching pending database row.
    /// The callback binding and browser session come from authenticated host
    /// context. Possession of a state or a workspace credential is not enough.
    pub(crate) fn authorize_exchange(
        self,
        state: &str,
        binding: &PersonalBinding,
        browser_session: &str,
        current: GrantFence,
        now: i64,
    ) -> Result<ExchangePermit> {
        ensure!(
            state.len() == 43
                && self.state_digest == super::state_digest(state)
                && &self.binding == binding
                && self.browser_session == browser_session
                && self.fence == current
                && now < self.expires_at,
            "stale or mismatched personal consent"
        );
        Ok(ExchangePermit {
            binding: self.binding,
            fence: self.fence,
            verifier: self.verifier,
        })
    }
}

impl ExchangePermit {
    /// Check again after verifying the remote human actor/org. Use this same
    /// binding/fence in the atomic write, not as a read-then-write substitute.
    pub(crate) fn commit_guard(
        &self,
        binding: &PersonalBinding,
        current: GrantFence,
    ) -> Result<()> {
        ensure!(
            &self.binding == binding && self.fence == current,
            "personal grant changed during exchange"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding() -> PersonalBinding {
        PersonalBinding {
            workspace: "workspace".into(),
            workspace_generation: 1,
            member: "requester".into(),
            provider: "provider".into(),
            connection: "connection".into(),
        }
    }

    const FENCE: GrantFence = GrantFence {
        connection_revision: 2,
        grant_generation: 3,
    };
    const SESSION: &str = "verified browser session";

    #[test]
    fn s256_and_stale_commit_guard() -> Result<()> {
        let bound = binding();
        let (pending, proof) = PersonalConsent::new(bound.clone(), SESSION.into(), FENCE, 100)?;
        let permit = pending.authorize_exchange(&proof.state, &bound, SESSION, FENCE, 699)?;
        assert_eq!(
            proof.challenge,
            URL_SAFE_NO_PAD.encode(Sha256::digest(permit.verifier.as_bytes()))
        );
        assert!(permit.commit_guard(&bound, FENCE).is_ok());
        assert!(
            permit
                .commit_guard(
                    &bound,
                    GrantFence {
                        grant_generation: 4,
                        ..FENCE
                    }
                )
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn state_and_verifier_are_separate_32_byte_secrets() -> Result<()> {
        let bound = binding();
        let (pending, proof) = PersonalConsent::new(bound.clone(), SESSION.into(), FENCE, 100)?;
        let url_safe = |value: &str| {
            value.len() == 43
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        };
        assert!(url_safe(&proof.state) && url_safe(&pending.verifier));
        assert_ne!(*proof.state, *pending.verifier);
        assert_eq!(
            pending.state_digest,
            super::super::state_digest(&proof.state)
        );
        assert_eq!(pending.expires_at, 700);
        // Only the exact 43 characters are a state, whatever the digest says.
        let mut longer = PersonalConsent::new(bound.clone(), SESSION.into(), FENCE, 100)?.0;
        let padded = format!("{}=", *proof.state);
        longer.state_digest = super::super::state_digest(&padded);
        assert!(
            longer
                .authorize_exchange(&padded, &bound, SESSION, FENCE, 101)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn callback_needs_exact_verified_binding() -> Result<()> {
        let bound = binding();
        for field in 0..5 {
            let mut wrong = bound.clone();
            match field {
                0 => wrong.member.push('x'),
                1 => wrong.workspace.push('x'),
                2 => wrong.workspace_generation += 1,
                3 => wrong.provider.push('x'),
                _ => wrong.connection.push('x'),
            }
            let (pending, proof) = PersonalConsent::new(bound.clone(), SESSION.into(), FENCE, 100)?;
            assert!(
                pending
                    .authorize_exchange(&proof.state, &wrong, SESSION, FENCE, 101)
                    .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn callback_rejects_other_session_state_expiry_and_changed_connection() -> Result<()> {
        let bound = binding();
        for case in 0..4 {
            let (pending, proof) = PersonalConsent::new(bound.clone(), SESSION.into(), FENCE, 100)?;
            let state = if case == 0 {
                &"z".repeat(43)
            } else {
                &proof.state
            };
            let session = if case == 1 { "other browser" } else { SESSION };
            let now = if case == 2 { 700 } else { 101 };
            let fence = if case == 3 {
                GrantFence {
                    connection_revision: 3,
                    ..FENCE
                }
            } else {
                FENCE
            };
            assert!(
                pending
                    .authorize_exchange(state, &bound, session, fence, now)
                    .is_err()
            );
        }
        Ok(())
    }
}
