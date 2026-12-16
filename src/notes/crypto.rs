use super::*;
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, AeadCore, KeyInit, OsRng, Payload},
};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use zeroize::Zeroizing;

pub(crate) fn tag(config: &Config, value: impl Serialize) -> Result<Vec<u8>> {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&config.key).map_err(|_| Error::Storage)?;
    mac.update(b"hoot/notes/v1");
    mac.update(
        &serde_json::to_vec(&(&config.app_id, &config.team_id, config.generation, value))
            .map_err(|_| Error::Storage)?,
    );
    Ok(mac.finalize().into_bytes().to_vec())
}

pub(super) fn path_key(config: &Config, scope: &[u8], path: &str) -> Result<Vec<u8>> {
    tag(config, ("path", scope, path))
}
pub(super) fn actor_key(config: &Config, scope: &[u8], actor: &str) -> Result<Vec<u8>> {
    tag(config, ("actor", scope, actor))
}

#[rustfmt::skip]
fn index_aad(config: &Config, scope: &[u8], generation: i64) -> Result<Vec<u8>> {
    tag(config, ("index", &config.key_id, scope, generation))
}
#[rustfmt::skip]
pub(super) fn seal_index(config: &Config, scope: &[u8], generation: i64, bytes: &[u8]) -> Result<Vec<u8>> {
    let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
    let mut sealed = nonce.to_vec();
    sealed.extend(XChaCha20Poly1305::new((&config.key).into())
        .encrypt(&nonce, Payload { msg: bytes, aad: &index_aad(config, scope, generation)? })
        .map_err(|_| Error::Storage)?);
    Ok(sealed)
}
#[rustfmt::skip]
pub(super) fn open_index(config: &Config, scope: &[u8], generation: i64, sealed: &[u8]) -> Result<Vec<u8>> {
    let (nonce, msg) = sealed.split_at_checked(24).ok_or(Error::Storage)?;
    XChaCha20Poly1305::new((&config.key).into())
        .decrypt(XNonce::from_slice(nonce), Payload { msg, aad: &index_aad(config, scope, generation)? })
        .map_err(|_| Error::Storage)
}

#[rustfmt::skip]
fn contributor_aad(config: &Config, scope: &[u8], file_id: Uuid, revision: i64) -> Result<Vec<u8>> {
    tag(config, ("contributors", &config.key_id, scope, file_id, revision))
}
#[rustfmt::skip]
pub(crate) fn seal_contributors(config: &Config, scope: &[u8], file_id: Uuid, revision: i64, ids: &[(Uuid, i64)]) -> Result<Vec<u8>> {
    let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
    let bytes = Zeroizing::new(serde_json::to_vec(ids).map_err(|_| Error::Storage)?);
    let mut sealed = nonce.to_vec();
    sealed.extend(XChaCha20Poly1305::new((&config.key).into()).encrypt(&nonce,
        Payload { msg: &bytes, aad: &contributor_aad(config, scope, file_id, revision)? }).map_err(|_| Error::Storage)?);
    Ok(sealed)
}
#[rustfmt::skip]
pub(crate) fn open_contributors(config: &Config, scope: &[u8], file_id: Uuid, revision: i64, sealed: &[u8]) -> Result<Vec<(Uuid, i64)>> {
    let (nonce, msg) = sealed.split_at_checked(24).ok_or(Error::Storage)?;
    let bytes = Zeroizing::new(XChaCha20Poly1305::new((&config.key).into()).decrypt(XNonce::from_slice(nonce),
        Payload { msg, aad: &contributor_aad(config, scope, file_id, revision)? }).map_err(|_| Error::Storage)?);
    serde_json::from_slice(&bytes).map_err(|_| Error::Storage)
}
#[derive(sqlx::FromRow)]
pub(crate) struct Row {
    pub id: Uuid,
    pub revision: i64,
    pub expires_at: DateTime<Utc>,
    pub sealed: Vec<u8>,
    pub durable: bool,
}

impl Row {
    fn aad(&self, config: &Config, scope: &[u8]) -> Result<Vec<u8>> {
        tag(
            config,
            (
                "file",
                &config.key_id,
                scope,
                self.id,
                self.revision,
                self.expires_at.timestamp_micros(),
            ),
        )
    }

    pub fn seal(config: &Config, scope: &[u8], file: &File) -> Result<Self> {
        let mut row = Self {
            id: file.id,
            revision: file.current.revision,
            expires_at: file.current.expires_at,
            sealed: Vec::new(),
            durable: true,
        };
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let bytes = Zeroizing::new(serde_json::to_vec(file).map_err(|_| Error::Storage)?);
        row.sealed = nonce.to_vec();
        row.sealed.extend(
            XChaCha20Poly1305::new((&config.key).into())
                .encrypt(
                    &nonce,
                    Payload {
                        msg: &bytes,
                        aad: &row.aad(config, scope)?,
                    },
                )
                .map_err(|_| Error::Storage)?,
        );
        Ok(row)
    }

    pub fn open(self, config: &Config, scope: &[u8]) -> Result<File> {
        let (nonce, msg) = self.sealed.split_at_checked(24).ok_or(Error::Storage)?;
        let bytes = Zeroizing::new(
            XChaCha20Poly1305::new((&config.key).into())
                .decrypt(
                    XNonce::from_slice(nonce),
                    Payload {
                        msg,
                        aad: &self.aad(config, scope)?,
                    },
                )
                .map_err(|_| Error::Storage)?,
        );
        serde_json::from_slice(&bytes).map_err(|_| Error::Storage)
    }
}

#[rustfmt::skip]
#[derive(sqlx::FromRow)]
pub(super) struct RevisionRow {
    pub file_id: Uuid, pub revision: i64, pub path_key: Vec<u8>,
    pub expires_at: DateTime<Utc>, pub sealed: Vec<u8>,
}
#[rustfmt::skip]
impl RevisionRow {
    fn aad(&self, config: &Config, scope: &[u8]) -> Result<Vec<u8>> {
        tag(config, ("revision", &config.key_id, scope, self.file_id, self.revision,
            self.expires_at.timestamp_micros(), &self.path_key))
    }
    pub fn seal(config: &Config, scope: &[u8], file_id: Uuid, path_key: Vec<u8>, version: &Version) -> Result<Self> {
        let mut row = Self { file_id, revision: version.revision, path_key,
            expires_at: version.expires_at, sealed: Vec::new() };
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let bytes = Zeroizing::new(serde_json::to_vec(version).map_err(|_| Error::Storage)?);
        row.sealed = nonce.to_vec();
        row.sealed.extend(XChaCha20Poly1305::new((&config.key).into())
            .encrypt(&nonce, Payload { msg: &bytes, aad: &row.aad(config, scope)? })
            .map_err(|_| Error::Storage)?);
        Ok(row)
    }
    pub fn open(self, config: &Config, scope: &[u8]) -> Result<Version> {
        let (nonce, msg) = self.sealed.split_at_checked(24).ok_or(Error::Storage)?;
        let bytes = Zeroizing::new(XChaCha20Poly1305::new((&config.key).into())
            .decrypt(XNonce::from_slice(nonce), Payload { msg, aad: &self.aad(config, scope)? })
            .map_err(|_| Error::Storage)?);
        serde_json::from_slice(&bytes).map_err(|_| Error::Storage)
    }
}
