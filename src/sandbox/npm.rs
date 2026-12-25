//! Locked npm packages for an offline `npm ci` in a sandbox (PAS-4551).
//!
//! Package access is separate from runtime selection: neither a runtime
//! declaration nor a lockfile the guest wrote grants it. The host starts from
//! an independently approved `package-lock.json` whose SHA-256 it pinned, and
//! [`verify`] refuses that file whole if its bytes differ. Each package entry
//! must then name an exact version, a `sha512` integrity and a tarball URL
//! that is exactly the one an approved registry serves for that name and
//! version. Entries with no integrity, Git or local sources, altered URLs or
//! other registries are left out and reported with a fixed reason, so a
//! guest's `npm ci` fails for them rather than reaching anything else.
//!
//! [`provision`] fetches the accepted tarballs through the [`cache`], which
//! checks each against its integrity on every use, and [`write_cache`] lays
//! them out as npm's own content-addressed cache (`_cacache/content-v2`). The
//! guest runs `npm ci --offline` against that read-only directory, so
//! lifecycle scripts run only inside the guest and the host runs no npm code
//! at all. Other package brokers wait until a job needs them.
use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
};

use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use super::cache::{self, Artifact, Authorize, Cache, Digest, Downloads, Entry, Fetch, Kind};

#[cfg(test)]
mod tests;

/// The largest lockfile the host reads.
pub const MAX_LOCKFILE_BYTES: usize = 16 << 20;
/// The most package entries one lockfile may list.
pub const MAX_PACKAGES: usize = 20_000;
/// The largest single tarball.
pub const MAX_TARBALL_BYTES: u64 = 64 << 20;
/// The registry used when the operator approves no other.
pub const DEFAULT_REGISTRY: &str = "https://registry.npmjs.org/";

/// Why a lockfile was refused whole. Fixed words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// The bytes differ from the approved digest.
    LockfileChanged,
    LockfileTooLarge,
    /// Not JSON, or not a lockfile with a `packages` map.
    LockfileUnreadable,
    /// `lockfileVersion` 1 has no `packages` map with integrity per path.
    LockfileVersionUnsupported,
    TooManyPackages,
}

impl Refusal {
    pub fn reason(self) -> &'static str {
        match self {
            Self::LockfileChanged => "lockfile_changed",
            Self::LockfileTooLarge => "lockfile_too_large",
            Self::LockfileUnreadable => "lockfile_unreadable",
            Self::LockfileVersionUnsupported => "lockfile_version_unsupported",
            Self::TooManyPackages => "lockfile_has_too_many_packages",
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(self.reason())
    }
}

impl std::error::Error for Refusal {}

/// Why one package was left out. Fixed words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    MissingIntegrity,
    /// An integrity other than one `sha512` value.
    UnsupportedIntegrity,
    MissingResolved,
    GitDependency,
    /// A `file:` tarball or a link outside the project.
    LocalDependency,
    /// Not HTTPS, or not an approved registry.
    UnapprovedRegistry,
    /// The URL is not the registry's own tarball for this name and version.
    AlteredUrl,
    /// A name or version that is not a plain npm name or exact version.
    InvalidEntry,
    /// Accepted, but the cache could not serve it (see the cache's reason).
    Unavailable,
}

impl Reason {
    pub fn reason(self) -> &'static str {
        match self {
            Self::MissingIntegrity => "missing_integrity",
            Self::UnsupportedIntegrity => "unsupported_integrity",
            Self::MissingResolved => "missing_resolved",
            Self::GitDependency => "git_dependency",
            Self::LocalDependency => "local_dependency",
            Self::UnapprovedRegistry => "unapproved_registry",
            Self::AlteredUrl => "altered_url",
            Self::InvalidEntry => "invalid_entry",
            Self::Unavailable => "unavailable",
        }
    }
}

/// The approved lockfile: its bytes and the SHA-256 the host pinned for it.
pub struct Approved<'a> {
    pub bytes: &'a [u8],
    pub sha256: &'a Digest,
}

/// The registries packages may come from: HTTPS base URLs, each ending in
/// `/`.
#[derive(Clone, Debug)]
pub struct Registries(Vec<Url>);

impl Default for Registries {
    fn default() -> Self {
        Self(vec![DEFAULT_REGISTRY.parse().expect("registry URL")])
    }
}

impl Registries {
    /// Accepts only `https` base URLs with no credentials, query or fragment.
    pub fn new(urls: impl IntoIterator<Item = Url>) -> Option<Self> {
        let mut list = Vec::new();
        for mut url in urls {
            if url.scheme() != "https"
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return None;
            }
            if !url.path().ends_with('/') {
                url.set_path(&format!("{}/", url.path()));
            }
            list.push(url);
        }
        (!list.is_empty()).then_some(Self(list))
    }

    /// The exact tarball URL `registry` serves for `name@version`.
    fn tarball(registry: &Url, name: &str, version: &str) -> Option<Url> {
        let base = name.rsplit('/').next()?;
        registry
            .join(&format!("{name}/-/{base}-{version}.tgz"))
            .ok()
    }

    /// Whether `url` is an approved registry's own tarball for the package.
    fn check(&self, url: &Url, name: &str, version: &str) -> Result<(), Reason> {
        if url.scheme() != "https" {
            return Err(Reason::UnapprovedRegistry);
        }
        let Some(registry) = self.0.iter().find(|r| {
            r.scheme() == url.scheme()
                && r.host_str() == url.host_str()
                && r.port_or_known_default() == url.port_or_known_default()
                && url.path().starts_with(r.path())
        }) else {
            return Err(Reason::UnapprovedRegistry);
        };
        match Self::tarball(registry, name, version) {
            Some(expected) if &expected == url => Ok(()),
            _ => Err(Reason::AlteredUrl),
        }
    }
}

/// One package the guest may install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    /// The lockfile path, such as `node_modules/@scope/name`.
    pub path: String,
    pub name: String,
    pub version: String,
    pub url: Url,
    pub integrity: Digest,
}

/// One package that was left out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Rejected {
    pub path: String,
    pub reason: Reason,
    /// The cache's reason, for [`Reason::Unavailable`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<&'static str>,
}

/// What a verified lockfile allows.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub packages: Vec<Package>,
    pub rejected: Vec<Rejected>,
}

#[derive(Deserialize)]
struct Lockfile {
    #[serde(rename = "lockfileVersion")]
    version: Option<u64>,
    packages: Option<BTreeMap<String, Value>>,
}

fn plain_name(name: &str) -> bool {
    let (scope, bare) = match name.strip_prefix('@') {
        Some(rest) => match rest.split_once('/') {
            Some((scope, bare)) => (Some(scope), bare),
            None => return false,
        },
        None => (None, name),
    };
    let part = |s: &str| {
        !s.is_empty()
            && !s.starts_with('.')
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-._~".contains(&b))
    };
    name.len() <= 214 && scope.is_none_or(part) && part(bare)
}

fn exact_version(version: &str) -> bool {
    // MAJOR.MINOR.PATCH with an optional prerelease and build.
    let core = version.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    version.len() <= 64
        && parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
}

fn git_source(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "git+",
        "git:",
        "git@",
        "github:",
        "gitlab:",
        "bitbucket:",
        "gist:",
        "ssh:",
    ]
    .iter()
    .any(|p| lower.starts_with(p))
        || lower.starts_with("https://codeload.github.com/")
        || lower.starts_with("https://github.com/")
        || lower.starts_with("https://gitlab.com/")
}

/// Reads the approved lockfile and decides each package.
pub fn verify(lockfile: Approved<'_>, registries: &Registries) -> Result<Plan, Refusal> {
    if lockfile.bytes.len() > MAX_LOCKFILE_BYTES {
        return Err(Refusal::LockfileTooLarge);
    }
    if &Digest::of(lockfile.sha256.algorithm, lockfile.bytes) != lockfile.sha256 {
        return Err(Refusal::LockfileChanged);
    }
    let parsed: Lockfile =
        serde_json::from_slice(lockfile.bytes).map_err(|_| Refusal::LockfileUnreadable)?;
    match parsed.version {
        Some(2 | 3) => {}
        Some(_) => return Err(Refusal::LockfileVersionUnsupported),
        None => return Err(Refusal::LockfileUnreadable),
    }
    let packages = parsed.packages.ok_or(Refusal::LockfileUnreadable)?;
    if packages.len() > MAX_PACKAGES {
        return Err(Refusal::TooManyPackages);
    }
    let mut plan = Plan::default();
    for (path, entry) in packages {
        // The root, and workspace packages that live in the project itself.
        let Some(at) = path.rfind("node_modules/") else {
            continue;
        };
        match decide(
            &path,
            &path[at + "node_modules/".len()..],
            &entry,
            registries,
        ) {
            Ok(Some(package)) => plan.packages.push(package),
            Ok(None) => {}
            Err(reason) => plan.rejected.push(Rejected {
                path,
                reason,
                detail: None,
            }),
        }
    }
    Ok(plan)
}

fn decide(
    path: &str,
    installed_as: &str,
    entry: &Value,
    registries: &Registries,
) -> Result<Option<Package>, Reason> {
    let entry = entry.as_object().ok_or(Reason::InvalidEntry)?;
    let text = |key: &str| entry.get(key).and_then(Value::as_str);
    let flag = |key: &str| entry.get(key).and_then(Value::as_bool).unwrap_or(false);

    // A package bundled inside its parent's tarball comes with the parent.
    if flag("inBundle") {
        return Ok(None);
    }
    let version = text("version").unwrap_or("");
    let resolved = text("resolved");
    if flag("link") {
        // A workspace link to a directory inside the project. Nothing to
        // fetch, but nothing outside the project either.
        let target = resolved.ok_or(Reason::MissingResolved)?;
        if target.starts_with('/') || target.contains(':') || target.split('/').any(|p| p == "..") {
            return Err(Reason::LocalDependency);
        }
        return Ok(None);
    }
    if git_source(version) || resolved.is_some_and(git_source) {
        return Err(Reason::GitDependency);
    }
    let resolved = resolved.ok_or(Reason::MissingResolved)?;
    if resolved.starts_with("file:") || !resolved.contains("://") {
        return Err(Reason::LocalDependency);
    }
    let integrity = text("integrity").ok_or(Reason::MissingIntegrity)?;
    let integrity = Digest::from_sri(integrity).ok_or(Reason::UnsupportedIntegrity)?;
    // An alias (`"x": "npm:real@1.0.0"`) installs `real` under another path.
    let name = text("name").unwrap_or(installed_as);
    if !plain_name(name) || !plain_name(installed_as) || !exact_version(version) {
        return Err(Reason::InvalidEntry);
    }
    let url: Url = resolved.parse().map_err(|_| Reason::AlteredUrl)?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(Reason::AlteredUrl);
    }
    registries.check(&url, name, version)?;
    Ok(Some(Package {
        path: path.to_owned(),
        name: name.to_owned(),
        version: version.to_owned(),
        url,
        integrity,
    }))
}

impl Package {
    /// The cache artifact for this package in `scope`.
    pub fn artifact(&self, scope: &str) -> Artifact {
        Artifact {
            scope: scope.to_owned(),
            kind: Kind::NpmPackage,
            name: self.name.clone(),
            version: self.version.clone(),
            platform: "any".into(),
            digest: self.integrity.clone(),
            url: Some(self.url.clone()),
            max_bytes: MAX_TARBALL_BYTES,
        }
    }
}

/// The verified tarballs of a plan, and the packages that could not be
/// served.
pub struct Provisioned {
    pub entries: Vec<(Package, Entry)>,
    pub rejected: Vec<Rejected>,
}

/// Serves every accepted package of `plan` from the cache, downloading on a
/// miss when `downloads` allows, a few at a time within the cache's own
/// download bound.
pub async fn provision(
    cache: &Cache,
    scope: &str,
    plan: Plan,
    auth: &dyn Authorize,
    fetch: &dyn Fetch,
    downloads: Downloads,
) -> Provisioned {
    let mut rejected = plan.rejected;
    let width = cache.limits().max_downloads.max(1) * 2;
    let results: Vec<(Package, Result<Entry, cache::Miss>)> = stream::iter(plan.packages)
        .map(|package| async move {
            let got = cache
                .get(&package.artifact(scope), auth, fetch, downloads)
                .await;
            (package, got)
        })
        .buffer_unordered(width)
        .collect()
        .await;
    let mut entries = Vec::new();
    for (package, got) in results {
        match got {
            Ok(entry) => entries.push((package, entry)),
            Err(miss) => rejected.push(Rejected {
                path: package.path,
                reason: Reason::Unavailable,
                detail: Some(miss.reason()),
            }),
        }
    }
    entries.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    rejected.sort_by(|a, b| a.path.cmp(&b.path));
    Provisioned { entries, rejected }
}

/// Where npm's cache keeps a tarball with this integrity.
fn content_path(dir: &Path, integrity: &Digest) -> PathBuf {
    let hex = integrity.hex();
    dir.join("_cacache/content-v2")
        .join(integrity.algorithm.name())
        .join(&hex[..2])
        .join(&hex[2..4])
        .join(&hex[4..])
}

/// Lays the tarballs out under `dir` as npm's content-addressed cache. npm
/// finds a locked package's tarball there by its integrity alone, so no index
/// or registry metadata is written. Each file is copied, readable by everyone,
/// since the guest's workload account must read it.
pub fn write_cache(dir: &Path, entries: &[(Package, Entry)]) -> io::Result<()> {
    for (_, entry) in entries {
        let target = content_path(dir, entry.digest());
        if target.exists() {
            continue;
        }
        let parent = target.parent().expect("content directory");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(parent)?;
        fs::copy(entry.path(), &target)?;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o444))?;
    }
    Ok(())
}
