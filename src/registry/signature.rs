//! Operator-configured trust for signed plugin archives.
//!
//! A publisher signs the exact archive bytes with an Ed25519 key and ships the
//! detached signature as `plugin.hoot.sig`. The operator lists the public keys
//! trusted for each publisher in `HOOT_PLUGIN_SIGNATURES`. Every install and
//! update decision goes through [`Policy::admit`]; the signature check itself
//! is [`archive::verify`], shared with `hoot check-bundle`.
use crate::archive;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Where a verified signature is kept: beside the source evidence of a staged
/// review, and in the stored approval of an installed version.
pub(crate) const KEY: &str = "signature";
const MAX_KEYS: usize = 16;

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

struct Trusted {
    /// DER SubjectPublicKeyInfo, as written by `openssl pkey -pubout -outform DER`.
    der: Vec<u8>,
    /// Lowercase SHA-256 of `der`. Operators compare it with `sha256sum public.der`.
    id: String,
}

/// Which keys may sign archives for which publisher. Empty by default, so a
/// deployment without the setting keeps installing unsigned archives.
#[derive(Default)]
pub(crate) struct Policy {
    require: bool,
    publishers: BTreeMap<String, Vec<Trusted>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    #[serde(default)]
    require: bool,
    #[serde(default)]
    publishers: BTreeMap<String, Vec<String>>,
}

/// Parse `HOOT_PLUGIN_SIGNATURES`. A malformed value must stop startup rather
/// than silently trust nothing or everything.
pub(crate) fn parse(raw: &str) -> anyhow::Result<Policy> {
    use anyhow::{Context, ensure};
    let value: Value = serde_json::from_str(raw).context("expected JSON")?;
    ensure!(value.is_object(), "expected a JSON object");
    let raw: Raw = serde_json::from_value(value).context("unknown or invalid field")?;
    let mut publishers = BTreeMap::new();
    for (publisher, keys) in raw.publishers {
        ensure!(
            !publisher.trim().is_empty() && publisher.len() <= 128 && publisher != "embedded",
            "invalid publisher name"
        );
        ensure!(
            (1..=MAX_KEYS).contains(&keys.len()),
            "each publisher needs 1 to {MAX_KEYS} keys"
        );
        let mut trusted = Vec::new();
        for key in keys {
            let der = STANDARD
                .decode(&key)
                .ok()
                .filter(|der| archive::public_key(der).is_ok())
                .context("keys must be Base64 Ed25519 public keys in DER form")?;
            let id = hash(&der);
            ensure!(
                trusted.iter().all(|t: &Trusted| t.id != id),
                "duplicate key"
            );
            trusted.push(Trusted { der, id });
        }
        publishers.insert(publisher, trusted);
    }
    Ok(Policy {
        require: raw.require,
        publishers,
    })
}

/// What the host recorded when it accepted a signature.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    /// Fingerprint of the trusted key that verified the signature.
    pub key: String,
    /// SHA-256 of the signed bytes. For an archive whose destination was set
    /// during review this is the uploaded archive, not the installed one.
    pub digest: String,
    /// The detached signature in standard Base64.
    pub signature: String,
}

impl Record {
    pub(crate) fn from_value(value: &Value) -> Option<Self> {
        serde_json::from_value(value.clone()).ok()
    }
    pub(crate) fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("signature record")
    }
}

/// How a signature reaches the decision.
pub(crate) enum Proof<'a> {
    /// A detached signature that has not been checked yet.
    Detached(&'a [u8]),
    /// A record this host wrote when it verified the upload during staging.
    Staged(&'a Record),
}

/// Why an archive was refused. The messages are safe to show to an admin.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Rejected {
    /// A signature is present but no key trusted for the publisher verifies it.
    Untrusted,
    /// The operator requires a signature for this publisher and none came.
    Required,
    /// Earlier releases of the plugin were signed and this one is not.
    SignedBefore,
}

impl Rejected {
    pub(crate) fn message(&self) -> &'static str {
        match self {
            Self::Untrusted => {
                "The archive signature does not match a key trusted for this publisher. Check the signature file and the configured keys."
            }
            Self::Required => {
                "This deployment requires a signed archive from this publisher. Supply its plugin.hoot.sig signature."
            }
            Self::SignedBefore => {
                "Earlier releases of this app were signed. Supply a signature from a trusted key to replace it."
            }
        }
    }
}

impl Rejected {
    /// Record the refusal for operators. Only fixed values reach the log.
    pub(crate) fn log(&self, plugin: &str) {
        let reason = match self {
            Self::Untrusted => "untrusted_signature",
            Self::Required => "signature_required",
            Self::SignedBefore => "signed_before",
        };
        tracing::warn!(
            event = "plugins.signature",
            outcome = "rejected",
            reason,
            plugin,
            "Refused a plugin archive for its signature"
        );
    }
}

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for Rejected {}

impl Policy {
    fn verify(&self, publisher: &str, bytes: &[u8], signature: &[u8]) -> Option<Record> {
        let key = self
            .publishers
            .get(publisher)?
            .iter()
            .find(|key| archive::verify(&key.der, bytes, signature).is_ok())?;
        Some(Record {
            key: key.id.clone(),
            digest: hash(bytes),
            signature: STANDARD.encode(signature),
        })
    }

    /// The single install and update decision. `bytes` is the archive about
    /// to be accepted, and `signed_before` says whether any earlier release
    /// of the same plugin was admitted with a verified signature.
    ///
    /// * A signature that is present must verify against a key trusted for the
    ///   publisher. A failed check is never downgraded to "unsigned".
    /// * An unsigned archive is accepted only when the operator neither
    ///   requires signatures nor lists a key for the publisher, and the
    ///   plugin has no signed history.
    pub(crate) fn admit(
        &self,
        publisher: &str,
        bytes: &[u8],
        proof: Option<Proof<'_>>,
        signed_before: bool,
    ) -> Result<Option<Record>, Rejected> {
        match proof {
            Some(Proof::Detached(signature)) => self
                .verify(publisher, bytes, signature)
                .map(Some)
                .ok_or(Rejected::Untrusted),
            Some(Proof::Staged(record)) => {
                let signature = STANDARD
                    .decode(&record.signature)
                    .map_err(|_| Rejected::Untrusted)?;
                if record.digest == hash(bytes) {
                    // The staged bytes are the signed bytes: check them again.
                    return self
                        .verify(publisher, bytes, &signature)
                        .filter(|fresh| fresh == record)
                        .map(Some)
                        .ok_or(Rejected::Untrusted);
                }
                // The destination was set during review, so the installed
                // archive differs from the signed upload that staging
                // verified. The key must still be trusted for the publisher.
                let trusted = self
                    .publishers
                    .get(publisher)
                    .is_some_and(|keys| keys.iter().any(|key| key.id == record.key));
                if trusted && signature.len() == archive::SIGNATURE_LEN {
                    Ok(Some(record.clone()))
                } else {
                    Err(Rejected::Untrusted)
                }
            }
            None if self.require || self.publishers.contains_key(publisher) => {
                Err(Rejected::Required)
            }
            None if signed_before => Err(Rejected::SignedBefore),
            None => Ok(None),
        }
    }
}

/// The state shown in API responses and the dashboard.
pub(crate) fn describe(record: Option<&Record>) -> Value {
    match record {
        Some(record) => serde_json::json!({"state":"verified","key":record.key}),
        None => serde_json::json!({"state":"unsigned"}),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    /// A throwaway signing key. Nothing here is written to disk.
    pub(crate) struct Signer(Ed25519KeyPair);

    impl Signer {
        pub(crate) fn new() -> Self {
            let document =
                Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
            Self(Ed25519KeyPair::from_pkcs8(document.as_ref()).unwrap())
        }
        pub(crate) fn der(&self) -> Vec<u8> {
            let mut der = archive::ED25519_SPKI.to_vec();
            der.extend_from_slice(self.0.public_key().as_ref());
            der
        }
        pub(crate) fn public(&self) -> String {
            STANDARD.encode(self.der())
        }
        pub(crate) fn id(&self) -> String {
            hash(&self.der())
        }
        pub(crate) fn sign(&self, bytes: &[u8]) -> Vec<u8> {
            self.0.sign(bytes).as_ref().to_vec()
        }
    }

    pub(crate) fn policy(require: bool, publishers: &[(&str, &[&Signer])]) -> Policy {
        let publishers: BTreeMap<_, _> = publishers
            .iter()
            .map(|(name, keys)| (*name, keys.iter().map(|k| k.public()).collect::<Vec<_>>()))
            .collect();
        parse(&serde_json::json!({"require":require,"publishers":publishers}).to_string()).unwrap()
    }

    const ARCHIVE: &[u8] = b"archive bytes";

    #[test]
    fn a_valid_signature_from_a_trusted_key_is_recorded() {
        let (first, second) = (Signer::new(), Signer::new());
        let policy = policy(false, &[("acme", &[&first, &second])]);
        let signature = second.sign(ARCHIVE);
        let record = policy
            .admit("acme", ARCHIVE, Some(Proof::Detached(&signature)), false)
            .unwrap()
            .unwrap();
        assert_eq!(record.key, second.id());
        assert_eq!(record.digest, hash(ARCHIVE));
        assert_eq!(record.signature, STANDARD.encode(&signature));
        assert_eq!(
            describe(Some(&record)),
            serde_json::json!({"state":"verified","key":second.id()})
        );
        assert_eq!(Record::from_value(&record.to_value()), Some(record));
    }

    #[test]
    fn a_present_signature_must_verify() {
        let (trusted, other) = (Signer::new(), Signer::new());
        let policy = policy(false, &[("acme", &[&trusted]), ("other", &[&other])]);
        let good = trusted.sign(ARCHIVE);
        let reject = |publisher: &str, bytes: &[u8], signature: &[u8]| {
            assert_eq!(
                policy.admit(publisher, bytes, Some(Proof::Detached(signature)), false),
                Err(Rejected::Untrusted)
            );
        };
        // Signed by a key that is not trusted for this publisher.
        reject("acme", ARCHIVE, &other.sign(ARCHIVE));
        // A key trusted for one publisher says nothing about another.
        reject("other", ARCHIVE, &good);
        // No key is configured for the publisher at all.
        reject("unknown", ARCHIVE, &good);
        // The archive changed after it was signed.
        let mut tampered = ARCHIVE.to_vec();
        tampered[0] ^= 1;
        reject("acme", &tampered, &good);
        // A valid signature for a different archive.
        reject("acme", ARCHIVE, &trusted.sign(b"another archive"));
        // Malformed signatures.
        let mut flipped = good.clone();
        flipped[10] ^= 1;
        for bad in [
            &[][..],
            &good[..63],
            &[good.as_slice(), &[0]].concat(),
            &flipped,
        ] {
            reject("acme", ARCHIVE, bad);
        }
        // A failed check is not treated as an unsigned archive, even when the
        // operator configured no keys.
        assert_eq!(
            Policy::default().admit("acme", ARCHIVE, Some(Proof::Detached(&good)), false),
            Err(Rejected::Untrusted)
        );
    }

    #[test]
    fn unsigned_archives_follow_the_configured_keys() {
        let key = Signer::new();
        // No keys at all: unsigned archives install, marked as unsigned.
        let open = Policy::default();
        assert_eq!(open.admit("acme", ARCHIVE, None, false), Ok(None));
        assert_eq!(describe(None), serde_json::json!({"state":"unsigned"}));
        // A key for the publisher makes the signature mandatory.
        let keyed = policy(false, &[("acme", &[&key])]);
        assert_eq!(
            keyed.admit("acme", ARCHIVE, None, false),
            Err(Rejected::Required)
        );
        // Other publishers are unaffected.
        assert_eq!(keyed.admit("other", ARCHIVE, None, false), Ok(None));
        // The switch requires a signature from every publisher.
        let strict = policy(true, &[("acme", &[&key])]);
        assert_eq!(
            strict.admit("other", ARCHIVE, None, false),
            Err(Rejected::Required)
        );
        assert_eq!(
            parse(r#"{"require":true}"#)
                .unwrap()
                .admit("acme", ARCHIVE, None, false),
            Err(Rejected::Required)
        );
        let signature = key.sign(ARCHIVE);
        assert!(
            strict
                .admit("acme", ARCHIVE, Some(Proof::Detached(&signature)), false)
                .is_ok()
        );
    }

    #[test]
    fn a_signed_plugin_cannot_be_replaced_by_an_unsigned_archive() {
        let (old, new, stranger) = (Signer::new(), Signer::new(), Signer::new());
        // The operator removed every key after a signed release was installed.
        assert_eq!(
            Policy::default().admit("acme", ARCHIVE, None, true),
            Err(Rejected::SignedBefore)
        );
        // The replacement comes from a publisher without keys.
        let policy = policy(false, &[("acme", &[&new])]);
        assert_eq!(
            policy.admit("Local archive", ARCHIVE, None, true),
            Err(Rejected::SignedBefore)
        );
        // A different key is fine when the operator trusts it for the publisher.
        let rotated = new.sign(ARCHIVE);
        assert!(
            policy
                .admit("acme", ARCHIVE, Some(Proof::Detached(&rotated)), true)
                .is_ok()
        );
        // The previous key and an unknown key are not.
        for signer in [&old, &stranger] {
            let signature = signer.sign(ARCHIVE);
            assert_eq!(
                policy.admit("acme", ARCHIVE, Some(Proof::Detached(&signature)), true),
                Err(Rejected::Untrusted)
            );
        }
    }

    #[test]
    fn a_staged_record_is_checked_again_when_it_is_committed() {
        let key = Signer::new();
        let trusting = policy(false, &[("acme", &[&key])]);
        let signature = key.sign(ARCHIVE);
        let record = trusting
            .admit("acme", ARCHIVE, Some(Proof::Detached(&signature)), false)
            .unwrap()
            .unwrap();
        let staged = |policy: &Policy, publisher: &str, bytes: &[u8], record: &Record| {
            policy.admit(publisher, bytes, Some(Proof::Staged(record)), false)
        };
        assert_eq!(
            staged(&trusting, "acme", ARCHIVE, &record),
            Ok(Some(record.clone()))
        );
        // The key was removed, or belongs to another publisher, before approval.
        assert_eq!(
            staged(&Policy::default(), "acme", ARCHIVE, &record),
            Err(Rejected::Untrusted)
        );
        assert_eq!(
            staged(&trusting, "other", ARCHIVE, &record),
            Err(Rejected::Untrusted)
        );
        // A record that does not match the bytes it claims to cover.
        let mut forged = record.clone();
        forged.signature = STANDARD.encode(key.sign(b"another archive"));
        assert_eq!(
            staged(&trusting, "acme", ARCHIVE, &forged),
            Err(Rejected::Untrusted)
        );
        let mut renamed = record.clone();
        renamed.key = Signer::new().id();
        assert_eq!(
            staged(&trusting, "acme", ARCHIVE, &renamed),
            Err(Rejected::Untrusted)
        );
        // The destination was set during review: the installed bytes differ
        // from the signed upload, so only the key can be checked again.
        let bound = b"archive bytes with a destination";
        assert_eq!(
            staged(&trusting, "acme", bound, &record),
            Ok(Some(record.clone()))
        );
        assert_eq!(
            staged(&Policy::default(), "acme", bound, &record),
            Err(Rejected::Untrusted)
        );
        assert_eq!(
            staged(&trusting, "acme", bound, &renamed),
            Err(Rejected::Untrusted)
        );
        let mut malformed = record.clone();
        malformed.signature = "not base64".into();
        assert_eq!(
            staged(&trusting, "acme", bound, &malformed),
            Err(Rejected::Untrusted)
        );
    }

    #[test]
    fn malformed_settings_stop_startup() {
        let key = Signer::new();
        assert!(parse("{}").is_ok());
        assert!(
            parse(&format!(
                r#"{{"publishers":{{"acme":["{}"]}}}}"#,
                key.public()
            ))
            .is_ok()
        );
        let raw = STANDARD.encode(&key.der()[12..]);
        let mut wrong_type = key.der();
        wrong_type[8] = 0x71;
        let truncated = STANDARD.encode(&key.der()[..43]);
        let public = key.public();
        for bad in [
            String::new(),
            "[]".into(),
            r#"{"require":"yes"}"#.into(),
            r#"{"unknown":true}"#.into(),
            r#"{"publishers":{"acme":[]}}"#.into(),
            r#"{"publishers":{"acme":["not base64"]}}"#.into(),
            format!(r#"{{"publishers":{{"acme":["{raw}"]}}}}"#),
            format!(r#"{{"publishers":{{"acme":["{truncated}"]}}}}"#),
            format!(
                r#"{{"publishers":{{"acme":["{}"]}}}}"#,
                STANDARD.encode(&wrong_type)
            ),
            format!(r#"{{"publishers":{{"acme":["{public}","{public}"]}}}}"#),
            format!(r#"{{"publishers":{{"":["{public}"]}}}}"#),
            format!(r#"{{"publishers":{{"embedded":["{public}"]}}}}"#),
            format!(r#"{{"publishers":{{"{}":["{public}"]}}}}"#, "a".repeat(129)),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
    }
}
