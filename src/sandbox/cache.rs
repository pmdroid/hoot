//! One verified host cache for the runtime archives and npm packages that
//! sandboxes may use (PAS-4551).
//!
//! The cache holds immutable, content-addressed files on the host. An entry
//! is keyed by its policy scope, kind, name, exact version, platform and
//! expected digest, so an approval in one scope never serves another, while
//! two scopes that approved the same bytes share one stored file.
//!
//! Every [`Cache::get`] checks the caller's current authorization first,
//! before it looks at the disk, and hashes the stored file again before it
//! hands it out, so a revoked approval or a file changed at rest is caught on
//! every use, not only on download. A miss downloads only when the caller
//! allows it, through the caller's [`Fetch`], which owns the network rules
//! (`src/egress.rs` and the channel policy). The download goes to a private
//! temporary file, is bounded in size, hashed while it streams and moved into
//! place only when its digest matches. Dropping the future cancels it and
//! removes the temporary file.
//!
//! The cache bounds its total size, the size of one entry, how many downloads
//! run at once and how long an unused entry is kept. Guests never see this
//! directory: QEMU opens a built runtime image read-only, and nothing here is
//! mounted into a guest or written by one.
use std::{
    collections::HashMap,
    fmt, fs,
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use async_trait::async_trait;
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256, Sha512};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use url::Url;
use uuid::Uuid;

#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
mod tests;

/// The digest algorithms the cache accepts. Runtime archives are pinned by
/// SHA-256; npm's lockfile integrity is SHA-512.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Algorithm {
    Sha256,
    Sha512,
}

impl Algorithm {
    pub fn name(self) -> &'static str {
        match self {
            Self::Sha256 => "sha256",
            Self::Sha512 => "sha512",
        }
    }

    fn len(self) -> usize {
        match self {
            Self::Sha256 => 32,
            Self::Sha512 => 64,
        }
    }
}

/// An expected digest.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Digest {
    pub algorithm: Algorithm,
    #[serde(with = "hex_bytes")]
    pub bytes: Vec<u8>,
}

impl fmt::Debug for Digest {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}:{}", self.algorithm.name(), self.hex())
    }
}

impl Digest {
    pub fn new(algorithm: Algorithm, bytes: Vec<u8>) -> Option<Self> {
        (bytes.len() == algorithm.len()).then_some(Self { algorithm, bytes })
    }

    /// A SHA-256 digest from 64 hexadecimal digits.
    pub fn sha256_hex(text: &str) -> Option<Self> {
        Self::new(Algorithm::Sha256, decode_hex(text)?)
    }

    /// One `sha512-<base64>` Subresource Integrity value, as npm lockfiles
    /// carry it. Anything else, a weaker algorithm or a list of several
    /// values included, is refused.
    pub fn from_sri(text: &str) -> Option<Self> {
        let encoded = text.strip_prefix("sha512-")?;
        if encoded.contains(char::is_whitespace) {
            return None;
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .ok()?;
        Self::new(Algorithm::Sha512, bytes)
    }

    pub fn hex(&self) -> String {
        self.bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn of(algorithm: Algorithm, data: &[u8]) -> Self {
        let mut hasher = Hasher::new(algorithm);
        hasher.update(data);
        hasher.finish()
    }

    /// Hashes a whole file.
    pub fn of_file(algorithm: Algorithm, path: &Path) -> io::Result<Self> {
        let mut file = fs::File::open(path)?;
        let mut hasher = Hasher::new(algorithm);
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let read = file.read(&mut buf)?;
            if read == 0 {
                break;
            }
            hasher.update(&buf[..read]);
        }
        Ok(hasher.finish())
    }
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

mod hex_bytes {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(bytes: &[u8], out: S) -> Result<S::Ok, S::Error> {
        out.serialize_str(&bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(input)?;
        super::decode_hex(&text).ok_or_else(|| D::Error::custom("invalid hex"))
    }
}

enum Hasher {
    Sha256(Sha256),
    Sha512(Sha512),
}

impl Hasher {
    fn new(algorithm: Algorithm) -> Self {
        match algorithm {
            Algorithm::Sha256 => Self::Sha256(Sha256::new()),
            Algorithm::Sha512 => Self::Sha512(Sha512::new()),
        }
    }

    fn update(&mut self, data: &[u8]) {
        match self {
            Self::Sha256(h) => h.update(data),
            Self::Sha512(h) => h.update(data),
        }
    }

    fn finish(self) -> Digest {
        match self {
            Self::Sha256(h) => Digest {
                algorithm: Algorithm::Sha256,
                bytes: h.finalize().to_vec(),
            },
            Self::Sha512(h) => Digest {
                algorithm: Algorithm::Sha512,
                bytes: h.finalize().to_vec(),
            },
        }
    }
}

/// What an entry holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A runtime archive from an approved source, as PAS-4550 selects it.
    Runtime,
    /// One npm package tarball named by a host-pinned lockfile.
    NpmPackage,
    /// A read-only runtime disk the host built from verified entries.
    Toolset,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Runtime => "runtime",
            Self::NpmPackage => "npm_package",
            Self::Toolset => "toolset",
        }
    }
}

/// One approved artifact, as the trusted selection names it. Nothing here
/// comes from a guest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Artifact {
    /// The policy scope that approved it, such as one channel's workspace
    /// policy. Opaque to the cache, but part of every key.
    pub scope: String,
    pub kind: Kind,
    /// The tool (`node`) or package (`@scope/name`).
    pub name: String,
    /// One exact version, never a range or a channel.
    pub version: String,
    /// The platform the bytes are for, such as `linux-x64`, or `any`.
    pub platform: String,
    pub digest: Digest,
    /// The approved source. Only [`Fetch`] reads it.
    pub url: Option<Url>,
    /// The most bytes this artifact may have.
    pub max_bytes: u64,
}

const MAX_FIELD: usize = 214;

fn plain_field(text: &str, extra: &[u8]) -> bool {
    !text.is_empty()
        && text.len() <= MAX_FIELD
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b) || extra.contains(&b))
}

impl Artifact {
    fn check(&self) -> Result<(), Miss> {
        let ok = plain_field(&self.scope, b":/")
            && plain_field(&self.name, b"@/")
            && self.name.split('/').count() <= 2
            && self
                .name
                .split('/')
                .all(|part| !part.is_empty() && part != "." && part != "..")
            && self
                .version
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric())
            && plain_field(&self.version, b"")
            && plain_field(&self.platform, b"")
            && self.max_bytes > 0;
        if ok { Ok(()) } else { Err(Miss::Invalid) }
    }

    /// The entry key: every field that must match for the entry to serve.
    pub fn key(&self) -> String {
        let mut hasher = Sha256::new();
        for part in [
            "hoot-cache-v1",
            &self.scope,
            self.kind.name(),
            &self.name,
            &self.version,
            &self.platform,
            self.digest.algorithm.name(),
            &self.digest.hex(),
        ] {
            hasher.update(part.len().to_le_bytes());
            hasher.update(part.as_bytes());
        }
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

/// Why an artifact could not be served. Each reason is a fixed word, safe to
/// log and to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Miss {
    /// The scope does not authorize it now, whatever is cached.
    NotAuthorized,
    /// Not cached, and this start may not download.
    DownloadsDisabled,
    /// The source has no such version or file.
    Unavailable,
    /// The network rules refused the download.
    DownloadDenied,
    TooLarge,
    /// The download's digest differs from the approved one.
    DigestMismatch,
    /// A transfer failed or timed out.
    DownloadFailed,
    /// The cache cannot make room within its bound.
    CacheFull,
    /// The artifact's fields are not plain values.
    Invalid,
    /// The cache directory could not be used.
    CacheUnavailable,
}

impl Miss {
    pub fn reason(self) -> &'static str {
        match self {
            Self::NotAuthorized => "not_authorized",
            Self::DownloadsDisabled => "downloads_disabled",
            Self::Unavailable => "version_unavailable",
            Self::DownloadDenied => "download_denied",
            Self::TooLarge => "artifact_too_large",
            Self::DigestMismatch => "digest_mismatch",
            Self::DownloadFailed => "download_failed",
            Self::CacheFull => "cache_full",
            Self::Invalid => "invalid_artifact",
            Self::CacheUnavailable => "cache_unavailable",
        }
    }
}

impl fmt::Display for Miss {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(self.reason())
    }
}

impl std::error::Error for Miss {}

/// Why a [`Fetch`] gave up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FetchError {
    /// The source answered that the file does not exist.
    NotFound,
    /// The destination, a redirect or the method was refused before transfer.
    Denied,
    /// The sink refused more bytes.
    TooLarge,
    Failed,
}

/// Where a download writes. It counts and hashes every chunk and refuses
/// bytes past the artifact's limit.
pub struct Sink {
    file: fs::File,
    written: u64,
    limit: u64,
    hasher: Hasher,
}

impl Sink {
    pub fn limit(&self) -> u64 {
        self.limit
    }

    pub fn write(&mut self, chunk: &[u8]) -> Result<(), FetchError> {
        let next = self.written.saturating_add(chunk.len() as u64);
        if next > self.limit {
            return Err(FetchError::TooLarge);
        }
        self.file.write_all(chunk).map_err(|_| FetchError::Failed)?;
        self.hasher.update(chunk);
        self.written = next;
        Ok(())
    }
}

/// Downloads an approved artifact. The implementation owns the network rules:
/// opt-in, checked HTTPS destinations, approved methods, redirects, byte
/// limits and revocation. It writes the body to `sink` and nothing else.
#[async_trait]
pub trait Fetch: Send + Sync {
    async fn fetch(&self, artifact: &Artifact, sink: &mut Sink) -> Result<(), FetchError>;
}

/// The caller's current authorization, asked on every use.
#[async_trait]
pub trait Authorize: Send + Sync {
    async fn allows(&self, artifact: &Artifact) -> bool;
}

/// Whether a miss may download.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Downloads {
    Allowed,
    Disabled,
}

/// The cache's bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Everything stored, files and records together.
    pub max_bytes: u64,
    /// One entry.
    pub max_entry_bytes: u64,
    /// Downloads in flight at once.
    pub max_downloads: usize,
    /// How long an entry may go unused before it is removed.
    pub retention: Duration,
}

impl Default for Limits {
    /// 8 GiB in all, 2 GiB an entry, 2 downloads at once, 14 days unused.
    fn default() -> Self {
        Self {
            max_bytes: 8 << 30,
            max_entry_bytes: 2 << 30,
            max_downloads: 2,
            retention: Duration::from_secs(14 * 24 * 3600),
        }
    }
}

impl Limits {
    /// `HOOT_SANDBOX_CACHE_GIB`, `HOOT_SANDBOX_CACHE_ENTRY_MIB`,
    /// `HOOT_SANDBOX_CACHE_DOWNLOADS` and `HOOT_SANDBOX_CACHE_RETENTION_DAYS`
    /// over the defaults. A value that does not parse keeps the default.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut limits = Self::default();
        let num = |name: &str| get(name).and_then(|v| v.trim().parse::<u64>().ok());
        if let Some(gib) = num("HOOT_SANDBOX_CACHE_GIB").filter(|v| (1..=4096).contains(v)) {
            limits.max_bytes = gib << 30;
        }
        if let Some(mib) =
            num("HOOT_SANDBOX_CACHE_ENTRY_MIB").filter(|v| (1..=64 * 1024).contains(v))
        {
            limits.max_entry_bytes = mib << 20;
        }
        if let Some(n) = num("HOOT_SANDBOX_CACHE_DOWNLOADS").filter(|v| (1..=16).contains(v)) {
            limits.max_downloads = n as usize;
        }
        if let Some(days) =
            num("HOOT_SANDBOX_CACHE_RETENTION_DAYS").filter(|v| (1..=365).contains(v))
        {
            limits.retention = Duration::from_secs(days * 24 * 3600);
        }
        limits.max_entry_bytes = limits.max_entry_bytes.min(limits.max_bytes);
        limits
    }
}

/// An entry's record, next to its file.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
    v: u32,
    scope: String,
    kind: Kind,
    name: String,
    version: String,
    platform: String,
    digest: Digest,
    size: u64,
    created: u64,
    last_used: u64,
}

/// A verified file, held for as long as this value lives. Eviction skips
/// entries that are held.
pub struct Entry {
    path: PathBuf,
    digest: Digest,
    size: u64,
    _hold: Hold,
}

impl fmt::Debug for Entry {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Entry")
            .field("digest", &self.digest)
            .field("size", &self.size)
            .finish()
    }
}

impl Entry {
    /// The verified file. Read it only; it is mode 0400.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn digest(&self) -> &Digest {
        &self.digest
    }

    pub fn size(&self) -> u64 {
        self.size
    }
}

struct Hold {
    held: Arc<Mutex<HashMap<String, usize>>>,
    blob: String,
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = held.get_mut(&self.blob) {
            *count -= 1;
            if *count == 0 {
                held.remove(&self.blob);
            }
        }
    }
}

/// Removes a temporary file unless it was moved into place.
struct Temp(Option<PathBuf>);

impl Drop for Temp {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// The host cache.
pub struct Cache {
    root: PathBuf,
    limits: Limits,
    downloads: Semaphore,
    /// One download per digest at a time.
    flights: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    /// Blobs handed out and not yet dropped.
    held: Arc<Mutex<HashMap<String, usize>>>,
    /// Serializes record writes and eviction in this process.
    store: Mutex<()>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Fails unless `dir` is a directory this account owns that no one else can
/// enter. Creates it, mode 0700, when it is missing.
fn private_dir(dir: &Path) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(dir)?;
        }
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    let meta = fs::symlink_metadata(dir)?;
    let uid = unsafe { libc::geteuid() };
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} must be a directory owned by this account with mode 0700",
                dir.display()
            ),
        ));
    }
    Ok(())
}

impl Cache {
    /// Opens the cache at `root`, which must be private to this account.
    pub fn open(root: impl Into<PathBuf>, limits: Limits) -> io::Result<Self> {
        let root = root.into();
        if !root.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the cache directory must be an absolute path",
            ));
        }
        private_dir(&root)?;
        for sub in [
            "entries",
            "blobs",
            "blobs/sha256",
            "blobs/sha512",
            "pointers",
            "tmp",
        ] {
            private_dir(&root.join(sub))?;
        }
        // Temporary files left by a process that stopped mid-download.
        for leftover in fs::read_dir(root.join("tmp"))?.flatten() {
            let _ = fs::remove_file(leftover.path());
        }
        Ok(Self {
            root,
            limits,
            downloads: Semaphore::new(limits.max_downloads.max(1)),
            flights: Mutex::default(),
            held: Arc::default(),
            store: Mutex::new(()),
        })
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// A private scratch directory inside the cache, for building derived
    /// entries such as runtime disks. Removed when the value drops.
    pub fn scratch(&self) -> io::Result<Scratch> {
        let path = self.root.join("tmp").join(Uuid::new_v4().to_string());
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Scratch(path))
    }

    fn blob_path(&self, digest: &Digest) -> PathBuf {
        self.root
            .join("blobs")
            .join(digest.algorithm.name())
            .join(digest.hex())
    }

    fn record_path(&self, key: &str) -> PathBuf {
        self.root.join("entries").join(format!("{key}.json"))
    }

    fn hold(&self, digest: &Digest) -> Hold {
        let blob = format!("{}/{}", digest.algorithm.name(), digest.hex());
        *self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(blob.clone())
            .or_default() += 1;
        Hold {
            held: self.held.clone(),
            blob,
        }
    }

    fn read_record(&self, key: &str) -> Option<Record> {
        let text = fs::read(self.record_path(key)).ok()?;
        let record: Record = serde_json::from_slice(&text).ok()?;
        (record.v == 1).then_some(record)
    }

    fn write_record(&self, key: &str, record: &Record) -> io::Result<()> {
        let tmp = self
            .root
            .join("tmp")
            .join(format!("{}.json", Uuid::new_v4()));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&serde_json::to_vec(record).map_err(io::Error::other)?)?;
        file.sync_all()?;
        fs::rename(&tmp, self.record_path(key))
    }

    /// Hashes the stored file. A file that no longer matches is removed with
    /// every record that names it, and treated as absent.
    async fn verified(&self, digest: &Digest) -> Option<u64> {
        let path = self.blob_path(digest);
        let expected = digest.clone();
        let checked = tokio::task::spawn_blocking(move || {
            let meta = fs::symlink_metadata(&path).ok()?;
            if !meta.is_file() {
                return Some(Err(()));
            }
            match Digest::of_file(expected.algorithm, &path) {
                Ok(actual) if actual == expected => Some(Ok(meta.len())),
                Ok(_) => Some(Err(())),
                Err(_) => None,
            }
        })
        .await
        .ok()
        .flatten();
        match checked {
            Some(Ok(size)) => Some(size),
            Some(Err(())) => {
                tracing::warn!(
                    digest = ?digest,
                    "a sandbox cache file no longer matches its digest; removing it"
                );
                self.forget_blob(digest);
                None
            }
            None => None,
        }
    }

    fn forget_blob(&self, digest: &Digest) {
        let _guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let _ = fs::remove_file(self.blob_path(digest));
        for (key, record) in self.records() {
            if &record.digest == digest {
                let _ = fs::remove_file(self.record_path(&key));
            }
        }
    }

    fn records(&self) -> Vec<(String, Record)> {
        let Ok(dir) = fs::read_dir(self.root.join("entries")) else {
            return Vec::new();
        };
        dir.flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let key = name.strip_suffix(".json")?.to_owned();
                let record = self.read_record(&key)?;
                Some((key, record))
            })
            .collect()
    }

    fn entry(&self, digest: &Digest, size: u64) -> Entry {
        Entry {
            path: self.blob_path(digest),
            digest: digest.clone(),
            size,
            _hold: self.hold(digest),
        }
    }

    fn touch(&self, artifact: &Artifact, size: u64) -> io::Result<()> {
        let key = artifact.key();
        let _guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let created = self
            .read_record(&key)
            .map(|r| r.created)
            .unwrap_or_else(now);
        self.write_record(
            &key,
            &Record {
                v: 1,
                scope: artifact.scope.clone(),
                kind: artifact.kind,
                name: artifact.name.clone(),
                version: artifact.version.clone(),
                platform: artifact.platform.clone(),
                digest: artifact.digest.clone(),
                size,
                created,
                last_used: now(),
            },
        )
    }

    /// Serves `artifact` from the cache, downloading it on a miss when
    /// `downloads` allows. Authorization is asked first on every call, and
    /// again after a download, before anything is handed out.
    pub async fn get(
        &self,
        artifact: &Artifact,
        auth: &dyn Authorize,
        fetch: &dyn Fetch,
        downloads: Downloads,
    ) -> Result<Entry, Miss> {
        artifact.check()?;
        if !auth.allows(artifact).await {
            return Err(Miss::NotAuthorized);
        }
        let key = artifact.key();
        if self.read_record(&key).is_some()
            && let Some(size) = self.verified(&artifact.digest).await
        {
            self.touch(artifact, size)
                .map_err(|_| Miss::CacheUnavailable)?;
            return Ok(self.entry(&artifact.digest, size));
        }
        if downloads == Downloads::Disabled {
            return Err(Miss::DownloadsDisabled);
        }
        let limit = artifact.max_bytes.min(self.limits.max_entry_bytes);

        // One download per digest. A second caller waits and then finds it.
        let flight = self
            .flights
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(format!(
                "{}/{}",
                artifact.digest.algorithm.name(),
                artifact.digest.hex()
            ))
            .or_default()
            .clone();
        let _flight = flight.lock().await;

        // Another scope, or the caller ahead of this one, may have stored
        // the same bytes already.
        let size = match self.verified(&artifact.digest).await {
            Some(size) => size,
            None => self.download(artifact, fetch, limit).await?,
        };
        if !auth.allows(artifact).await {
            return Err(Miss::NotAuthorized);
        }
        self.touch(artifact, size)
            .map_err(|_| Miss::CacheUnavailable)?;
        Ok(self.entry(&artifact.digest, size))
    }

    async fn download(
        &self,
        artifact: &Artifact,
        fetch: &dyn Fetch,
        limit: u64,
    ) -> Result<u64, Miss> {
        let _permit = self
            .downloads
            .acquire()
            .await
            .map_err(|_| Miss::CacheUnavailable)?;
        let tmp = Temp(Some(self.root.join("tmp").join(Uuid::new_v4().to_string())));
        let path = tmp.0.clone().expect("temporary path");
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|_| Miss::CacheUnavailable)?;
        let mut sink = Sink {
            file,
            written: 0,
            limit,
            hasher: Hasher::new(artifact.digest.algorithm),
        };
        fetch
            .fetch(artifact, &mut sink)
            .await
            .map_err(|e| match e {
                FetchError::NotFound => Miss::Unavailable,
                FetchError::Denied => Miss::DownloadDenied,
                FetchError::TooLarge => Miss::TooLarge,
                FetchError::Failed => Miss::DownloadFailed,
            })?;
        let Sink {
            file,
            written,
            hasher,
            ..
        } = sink;
        if hasher.finish() != artifact.digest {
            return Err(Miss::DigestMismatch);
        }
        file.sync_all().map_err(|_| Miss::CacheUnavailable)?;
        drop(file);
        self.store_file(Temp(tmp.0.clone()), &artifact.digest, written)?;
        std::mem::forget(tmp);
        Ok(written)
    }

    /// Makes room for `size` more bytes and moves the file into place.
    fn store_file(&self, mut tmp: Temp, digest: &Digest, size: u64) -> Result<(), Miss> {
        let path = tmp.0.clone().expect("temporary path");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400))
            .map_err(|_| Miss::CacheUnavailable)?;
        self.make_room(size)?;
        fs::rename(&path, self.blob_path(digest)).map_err(|_| Miss::CacheUnavailable)?;
        tmp.0 = None;
        Ok(())
    }

    /// Stores a file the host built itself, such as a runtime disk, as an
    /// entry of `artifact`, whose digest must match the file. The file is
    /// moved, not copied.
    pub async fn insert(&self, artifact: &Artifact, file: PathBuf) -> Result<Entry, Miss> {
        artifact.check()?;
        let algorithm = artifact.digest.algorithm;
        let probe = file.clone();
        let (actual, size) = tokio::task::spawn_blocking(move || {
            let size = fs::metadata(&probe)?.len();
            Ok::<_, io::Error>((Digest::of_file(algorithm, &probe)?, size))
        })
        .await
        .map_err(|_| Miss::CacheUnavailable)?
        .map_err(|_| Miss::CacheUnavailable)?;
        if actual != artifact.digest {
            return Err(Miss::DigestMismatch);
        }
        if size > artifact.max_bytes.min(self.limits.max_entry_bytes) {
            return Err(Miss::TooLarge);
        }
        if self.verified(&artifact.digest).await.is_none() {
            self.store_file(Temp(Some(file)), &artifact.digest, size)?;
        } else {
            let _ = fs::remove_file(file);
        }
        self.touch(artifact, size)
            .map_err(|_| Miss::CacheUnavailable)?;
        Ok(self.entry(&artifact.digest, size))
    }

    /// The digest last stored under a derived entry's key, such as a runtime
    /// disk's selection key. Only a hint: the entry is still looked up, and
    /// checked, by its full artifact.
    pub fn pointer(&self, key: &str) -> Option<Digest> {
        if !plain_field(key, b"") {
            return None;
        }
        let text = fs::read(self.root.join("pointers").join(key)).ok()?;
        serde_json::from_slice(&text).ok()
    }

    pub fn set_pointer(&self, key: &str, digest: &Digest) -> io::Result<()> {
        if !plain_field(key, b"") {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid key"));
        }
        let tmp = self
            .root
            .join("tmp")
            .join(format!("{}.ptr", Uuid::new_v4()));
        fs::write(&tmp, serde_json::to_vec(digest).map_err(io::Error::other)?)?;
        fs::rename(tmp, self.root.join("pointers").join(key))
    }

    /// The bytes stored: files and records.
    pub fn usage(&self) -> u64 {
        let mut total = 0;
        for sub in ["blobs/sha256", "blobs/sha512", "entries"] {
            if let Ok(dir) = fs::read_dir(self.root.join(sub)) {
                total += dir
                    .flatten()
                    .filter_map(|e| e.metadata().ok())
                    .map(|m| m.len())
                    .sum::<u64>();
            }
        }
        total
    }

    /// Removes entries unused for longer than the retention period, then the
    /// least recently used entries until `incoming` more bytes fit. Held
    /// entries stay. Files no record names any more are removed.
    fn make_room(&self, incoming: u64) -> Result<(), Miss> {
        if incoming > self.limits.max_bytes {
            return Err(Miss::CacheFull);
        }
        let _guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
        self.prune_locked(now());
        let mut records = self.records();
        records.sort_by_key(|(_, r)| r.last_used);
        let mut usage = self.usage();
        let held = self.held.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for (key, record) in records {
            if usage + incoming <= self.limits.max_bytes {
                break;
            }
            let blob = format!("{}/{}", record.digest.algorithm.name(), record.digest.hex());
            if held.contains_key(&blob) {
                continue;
            }
            let _ = fs::remove_file(self.record_path(&key));
            usage = usage.saturating_sub(record.size);
            self.sweep_locked();
            usage = self.usage().min(usage);
        }
        if usage + incoming > self.limits.max_bytes {
            return Err(Miss::CacheFull);
        }
        Ok(())
    }

    /// Removes entries unused for longer than the retention period, and
    /// files no record names. Held entries stay.
    pub fn prune(&self) {
        let _guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
        self.prune_locked(now());
    }

    fn prune_locked(&self, now: u64) {
        let horizon = now.saturating_sub(self.limits.retention.as_secs());
        let held = self.held.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for (key, record) in self.records() {
            let blob = format!("{}/{}", record.digest.algorithm.name(), record.digest.hex());
            if record.last_used < horizon && !held.contains_key(&blob) {
                let _ = fs::remove_file(self.record_path(&key));
            }
        }
        self.sweep_locked();
    }

    /// Removes files that no record names and nobody holds.
    fn sweep_locked(&self) {
        let named: std::collections::HashSet<String> = self
            .records()
            .into_iter()
            .map(|(_, r)| format!("{}/{}", r.digest.algorithm.name(), r.digest.hex()))
            .collect();
        let held = self.held.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for algorithm in [Algorithm::Sha256, Algorithm::Sha512] {
            let dir = self.root.join("blobs").join(algorithm.name());
            let Ok(list) = fs::read_dir(&dir) else {
                continue;
            };
            for file in list.flatten() {
                let Ok(name) = file.file_name().into_string() else {
                    continue;
                };
                let blob = format!("{}/{name}", algorithm.name());
                if !named.contains(&blob) && !held.contains_key(&blob) {
                    let _ = fs::remove_file(file.path());
                }
            }
        }
    }

    #[cfg(test)]
    fn age(&self, artifact: &Artifact, seconds: u64) {
        let key = artifact.key();
        let mut record = self.read_record(&key).expect("record");
        record.last_used = record.last_used.saturating_sub(seconds);
        self.write_record(&key, &record).unwrap();
    }
}

/// A private directory under the cache, removed when it drops.
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Files a build made read-only must be writable again to be removed.
        fn open_up(dir: &Path) {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
            if let Ok(list) = fs::read_dir(dir) {
                for entry in list.flatten() {
                    if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                        open_up(&entry.path());
                    }
                }
            }
        }
        open_up(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}
