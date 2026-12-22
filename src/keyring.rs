//! The encryption key ring. One current key seals every new value. Older keys
//! are kept only to open what they sealed until `hoot rekey` has moved it.
//!
//! Every sealed value in Hoot is XChaCha20-Poly1305 with a 24-byte random
//! nonce. The call sites own their associated data and where the key ID is
//! recorded. This module owns the keys.
use crate::Config;
use anyhow::{Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, AeadCore, KeyInit, OsRng, Payload},
};
use hmac::{Hmac, Mac};
use zeroize::Zeroizing;

pub(crate) const NONCE: usize = 24;
pub(crate) const PREVIOUS: &str = "HOOT_ENCRYPTION_PREVIOUS_KEYS";
pub(crate) const INDEX: &str = "HOOT_ENCRYPTION_INDEX_KEY";
const MAX_PREVIOUS: usize = 8;

// Never derive Debug or Clone: this holds key material.
struct Entry {
    id: String,
    key: Zeroizing<[u8; 32]>,
}

/// Keys other than the current one. Empty for a deployment that never rotated.
#[derive(Default)]
pub struct OlderKeys {
    /// Accepted for opening, in the order they are tried for values that
    /// carry no key ID.
    previous: Vec<Entry>,
    /// Derives lookup identifiers. It never encrypts anything.
    index: Option<Entry>,
}

/// A borrowed key and the ID stored next to what it seals.
#[derive(Clone, Copy)]
pub(crate) struct Key<'a> {
    id: &'a str,
    bytes: &'a [u8; 32],
}

/// The stored key ID is absent from the ring. The text is safe to show an
/// operator: key IDs are labels stored in clear next to the ciphertext.
#[derive(Debug)]
pub(crate) struct UnknownKey(String);

impl std::fmt::Display for UnknownKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "sealed with encryption key {:?}, which is not configured",
            self.0
        )
    }
}
impl std::error::Error for UnknownKey {}

pub(crate) fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Shorten and escape a stored key ID before it is printed.
pub(crate) fn label(id: &str) -> String {
    let short: String = id.chars().take(64).collect();
    if valid_id(&short) && short.len() == id.len() {
        short
    } else {
        format!("{short:?}")
    }
}

/// `id:base64`. Errors name the variable and the position, never the value.
fn entry(raw: &str, name: &str, position: usize) -> Result<Entry> {
    let invalid =
        || anyhow!("{name} entry {position} must be ID:KEY with a 32-byte key in standard Base64");
    let (id, key) = raw.trim().split_once(':').ok_or_else(invalid)?;
    ensure!(
        valid_id(id),
        "{name} entry {position} has an invalid key ID. Use 1 to 64 letters, digits, '.', '_' or '-'"
    );
    let bytes = Zeroizing::new(STANDARD.decode(key.trim()).map_err(|_| invalid())?);
    let key: [u8; 32] = bytes.as_slice().try_into().map_err(|_| invalid())?;
    Ok(Entry {
        id: id.to_owned(),
        key: Zeroizing::new(key),
    })
}

impl OlderKeys {
    /// `previous` is a comma-separated list of `ID:KEY`. `index` is one
    /// `ID:KEY`. A deployment that sets neither behaves exactly as before.
    pub(crate) fn parse(
        current_id: &str,
        current: &[u8; 32],
        previous: Option<&str>,
        index: Option<&str>,
    ) -> Result<Self> {
        let previous = previous.map(str::trim).filter(|s| !s.is_empty());
        let index = index.map(str::trim).filter(|s| !s.is_empty());
        let mut keys = Vec::new();
        for (i, raw) in previous.into_iter().flat_map(|s| s.split(',')).enumerate() {
            ensure!(
                i < MAX_PREVIOUS,
                "{PREVIOUS} accepts at most {MAX_PREVIOUS} keys"
            );
            let next = entry(raw, PREVIOUS, i + 1)?;
            ensure!(
                next.id != current_id,
                "{PREVIOUS} repeats the current HOOT_ENCRYPTION_KEY_ID"
            );
            ensure!(
                keys.iter().all(|k: &Entry| k.id != next.id),
                "{PREVIOUS} lists a key ID more than once"
            );
            ensure!(
                *next.key != *current && keys.iter().all(|k: &Entry| *k.key != *next.key),
                "{PREVIOUS} entry {} repeats a key that is already configured under another ID",
                i + 1
            );
            keys.push(next);
        }
        let index = index.map(|raw| entry(raw, INDEX, 1)).transpose()?;
        if !keys.is_empty() || index.is_some() {
            ensure!(
                valid_id(current_id),
                "HOOT_ENCRYPTION_KEY_ID must be 1 to 64 letters, digits, '.', '_' or '-' when other keys are configured"
            );
        }
        // Lookup identifiers were derived from the first key. Guessing which
        // one that was would silently hide stored memory, so ask for it.
        ensure!(
            keys.is_empty() || index.is_some(),
            "{PREVIOUS} requires {INDEX}. Set it to the ID and key this installation started with"
        );
        if let Some(index) = &index {
            let same = std::iter::once((current_id, current))
                .chain(keys.iter().map(|k| (k.id.as_str(), &*k.key)))
                .find(|(id, _)| *id == index.id)
                .is_none_or(|(_, key)| *key == *index.key);
            ensure!(
                same,
                "{INDEX} reuses a configured key ID with a different key"
            );
        }
        Ok(Self {
            previous: keys,
            index,
        })
    }

    pub(crate) fn from_env(current_id: &str, current: &[u8; 32]) -> Result<Self> {
        let read = |name: &str| -> Result<Option<Zeroizing<String>>> {
            match std::env::var(name) {
                Ok(value) => Ok(Some(Zeroizing::new(value))),
                Err(std::env::VarError::NotPresent) => Ok(None),
                Err(std::env::VarError::NotUnicode(_)) => bail!("{name} is not valid text"),
            }
        };
        let previous = read(PREVIOUS)?;
        let index = read(INDEX)?;
        Self::parse(
            current_id,
            current,
            previous.as_ref().map(|s| s.as_str()),
            index.as_ref().map(|s| s.as_str()),
        )
    }
}

impl Config {
    /// The key every new value is sealed with.
    pub(crate) fn sealing_key(&self) -> Key<'_> {
        Key {
            id: &self.key_id,
            bytes: &self.key,
        }
    }

    /// The current key first, then older keys in configured order.
    pub(crate) fn opening_keys(&self) -> impl Iterator<Item = Key<'_>> {
        std::iter::once(self.sealing_key()).chain(self.older_keys.previous.iter().map(|k| Key {
            id: &k.id,
            bytes: &k.key,
        }))
    }

    /// The key a stored key ID names.
    pub(crate) fn opening_key(&self, id: &str) -> Result<Key<'_>, UnknownKey> {
        self.opening_keys()
            .find(|k| k.id == id)
            .ok_or_else(|| UnknownKey(id.chars().take(64).collect()))
    }

    /// Derives lookup identifiers such as memory scope keys. It stays the
    /// first key of the installation so those identifiers survive rotation.
    pub(crate) fn index_key(&self) -> Key<'_> {
        match &self.older_keys.index {
            Some(k) => Key {
                id: &k.id,
                bytes: &k.key,
            },
            None => self.sealing_key(),
        }
    }

    /// Test helper: this configuration after a rotation to a new current key.
    #[cfg(test)]
    pub(crate) fn rotated(mut self, id: &str, key: [u8; 32], keep_previous: bool) -> Self {
        let old = Entry {
            id: std::mem::replace(&mut self.key_id, id.into()),
            key: std::mem::replace(&mut self.key, Zeroizing::new(key)),
        };
        if self.older_keys.index.is_none() {
            self.older_keys.index = Some(Entry {
                id: old.id.clone(),
                key: old.key.clone(),
            });
        }
        if keep_previous {
            self.older_keys.previous.insert(0, old);
        } else {
            self.older_keys.previous.clear();
        }
        self
    }
}

impl<'a> Key<'a> {
    pub(crate) fn id(&self) -> &'a str {
        self.id
    }

    /// A fresh nonce and the ciphertext with its tag.
    pub(crate) fn seal(&self, aad: &[u8], msg: &[u8]) -> Result<([u8; NONCE], Vec<u8>)> {
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let ciphertext = XChaCha20Poly1305::new(self.bytes.into())
            .encrypt(&nonce, Payload { msg, aad })
            .map_err(|_| anyhow!("encryption failed"))?;
        Ok((nonce.into(), ciphertext))
    }

    /// The nonce followed by the ciphertext, the layout most columns store.
    pub(crate) fn seal_joined(&self, aad: &[u8], msg: &[u8]) -> Result<Vec<u8>> {
        let (nonce, ciphertext) = self.seal(aad, msg)?;
        let mut out = nonce.to_vec();
        out.extend(ciphertext);
        Ok(out)
    }

    /// `None` when the value does not authenticate under this key and data.
    pub(crate) fn open(&self, nonce: &[u8], aad: &[u8], msg: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        if nonce.len() != NONCE {
            return None;
        }
        XChaCha20Poly1305::new(self.bytes.into())
            .decrypt(XNonce::from_slice(nonce), Payload { msg, aad })
            .ok()
            .map(Zeroizing::new)
    }

    pub(crate) fn open_joined(&self, aad: &[u8], sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        let (nonce, msg) = sealed.split_at_checked(NONCE)?;
        self.open(nonce, aad, msg)
    }

    /// Keyed digest for identifiers that must not reveal what they name.
    pub(crate) fn mac(&self) -> Hmac<sha2::Sha256> {
        <Hmac<sha2::Sha256> as Mac>::new_from_slice(self.bytes).expect("HMAC accepts any key size")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b64(byte: u8) -> String {
        STANDARD.encode([byte; 32])
    }

    fn parse(previous: Option<&str>, index: Option<&str>) -> Result<OlderKeys> {
        OlderKeys::parse("v2", &[2; 32], previous, index)
    }

    #[test]
    fn a_single_key_deployment_needs_nothing_new() {
        let none = OlderKeys::parse("any label at all", &[1; 32], None, None).unwrap();
        assert!(none.previous.is_empty() && none.index.is_none());
        let blank = OlderKeys::parse("v1", &[1; 32], Some("  "), Some("")).unwrap();
        assert!(blank.previous.is_empty() && blank.index.is_none());
    }

    #[test]
    fn previous_keys_parse_in_order_and_need_an_index_key() {
        let previous = format!("v1:{}, v0:{}", b64(1), b64(9));
        let index = format!("v0:{}", b64(9));
        let keys = parse(Some(&previous), Some(&index)).unwrap();
        let ids: Vec<_> = keys.previous.iter().map(|k| k.id.as_str()).collect();
        assert_eq!(ids, ["v1", "v0"]);
        assert_eq!(*keys.previous[1].key, [9; 32]);
        assert_eq!(keys.index.as_ref().unwrap().id, "v0");
        let error = parse(Some(&previous), None).err().unwrap().to_string();
        assert!(error.contains(INDEX), "{error}");
        // The index key outlives the keys it once belonged to.
        assert!(parse(None, Some(&index)).is_ok());
    }

    #[test]
    fn invalid_rings_are_rejected_without_echoing_keys() {
        let secret = b64(1);
        let index = format!("v1:{secret}");
        let short = STANDARD.encode([1u8; 31]);
        let cases = [
            format!("v2:{secret}"),               // current ID again
            format!("v1:{secret},v1:{}", b64(3)), // duplicate ID
            format!("v1:{secret},v0:{secret}"),   // one key under two IDs
            format!("v1:{}", b64(2)),             // the current key under an old ID
            format!("bad id:{secret}"),
            format!(":{secret}"),
            format!("v1:{short}"),
            "v1:not base64!".to_owned(),
            format!("v1{secret}"),
            format!("{}:{secret}", "k".repeat(65)),
        ];
        for case in &cases {
            let error = parse(Some(case), Some(&index))
                .err()
                .expect(case)
                .to_string();
            assert!(
                !error.contains(&secret) && !error.contains(&short),
                "{error}"
            );
            assert!(!error.contains("not base64"), "{error}");
        }
        let many = (0..=MAX_PREVIOUS)
            .map(|i| format!("old{i}:{}", b64(100 + i as u8)))
            .collect::<Vec<_>>()
            .join(",");
        assert!(parse(Some(&many), Some(&index)).is_err());
        // An index entry may not contradict a ring key with the same ID.
        let wrong = format!("v1:{}", b64(8));
        assert!(parse(Some(&index), Some(&wrong)).is_err());
        assert!(parse(None, Some(&format!("v2:{}", b64(8)))).is_err());
        // A current ID outside the charset cannot be listed later.
        let odd = OlderKeys::parse("has space", &[2; 32], Some(&index), Some(&index));
        assert!(odd.is_err());
    }

    #[test]
    fn seals_with_the_current_key_and_opens_by_stored_id() {
        let old = crate::fixtures::config();
        let aad = b"bound";
        let sealed = old.sealing_key().seal_joined(aad, b"value").unwrap();
        assert_eq!(old.sealing_key().id(), "key1");

        let ring = crate::fixtures::config().rotated("key2", [8; 32], true);
        assert_eq!(ring.sealing_key().id(), "key2");
        let ids: Vec<_> = ring.opening_keys().map(|k| k.id()).collect();
        assert_eq!(ids, ["key2", "key1"]);
        // Opens what the old key sealed, and seals new values under the new one.
        let by_id = ring.opening_key("key1").unwrap();
        assert_eq!(
            by_id.open_joined(aad, &sealed).unwrap().as_slice(),
            b"value"
        );
        assert!(ring.sealing_key().open_joined(aad, &sealed).is_none());
        let fresh = ring.sealing_key().seal_joined(aad, b"value").unwrap();
        assert!(by_id.open_joined(aad, &fresh).is_none());
        assert!(
            ring.opening_key("key2")
                .unwrap()
                .open_joined(aad, &fresh)
                .is_some()
        );
        // Wrong data, a short value and a short nonce all fail cleanly.
        assert!(by_id.open_joined(b"other", &sealed).is_none());
        assert!(by_id.open_joined(aad, &sealed[..10]).is_none());
        assert!(by_id.open(&sealed[..12], aad, &sealed[24..]).is_none());
        // Identifiers keep using the first key after rotation.
        assert_eq!(ring.index_key().id(), "key1");
        assert_eq!(old.index_key().id(), "key1");

        let retired = crate::fixtures::config().rotated("key2", [8; 32], false);
        let error = retired.opening_key("key1").err().unwrap().to_string();
        assert_eq!(
            error,
            "sealed with encryption key \"key1\", which is not configured"
        );
        assert_eq!(retired.index_key().id(), "key1");
        let hostile = retired.opening_key(&"x\n".repeat(200)).err().unwrap();
        assert!(hostile.to_string().len() < 300 && !hostile.to_string().contains('\n'));
    }

    #[test]
    fn labels_are_bounded_and_escaped() {
        assert_eq!(label("v1"), "v1");
        assert_eq!(label("a b"), "\"a b\"");
        assert!(label(&"é\n".repeat(500)).len() < 600);
    }
}
