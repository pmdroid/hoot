//! Exact versions, artifacts and digests for a [`Selection`], from the
//! operator-approved sources.
//!
//! | Tool | Source | Versions | Artifact and digest |
//! | --- | --- | --- | --- |
//! | `node` | `nodejs.org/dist/index.json` | releases with a `linux-x64` build | `node-vX.Y.Z-linux-x64.tar.xz`, SHA-256 from that release's `SHASUMS256.txt` |
//! | `bun` | the npm registry's `@oven/bun-linux-x64` | plain `X.Y.Z` releases; `latest` is its `latest` tag | the registry tarball, SHA-512 from its `integrity` |
//! | `rust` | `static.rust-lang.org/dist/channel-rust-*.toml` | the channel's `rust` package | `rust-X.Y.Z-x86_64-unknown-linux-gnu.tar.xz`, SHA-256 from the channel |
//!
//! [`resolve`] reads each selected tool's source once and keeps the answer
//! in the [`Plan`]: one exact version, [`PLATFORM`], the artifact's URL and
//! its digest. An artifact URL that is not exactly where the source keeps
//! that version's file is refused, so an altered index cannot point the
//! download elsewhere.
//!
//! Before every request [`Permit::allow`] asks the sandbox policy, which
//! audits the decision with no URL, tool or version in it. A request goes
//! only to an [`APPROVED_HOSTS`] host over HTTPS, through
//! [`crate::egress`]: the whole DNS answer must be public, no redirect is
//! followed, nothing is uploaded and the only header is a fixed `Accept`.
//! Each answer has a byte limit and [`DEADLINE`], and a revocation stops it
//! mid-transfer ([`Permit::revoked`]).
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use serde::{Deserialize, Serialize};
use url::Url;

use super::{Origin, PLATFORM, Reason, Rejected, Request, Selection, Tool, Unreadable, Version};

/// The only hosts a runtime request reaches.
pub const APPROVED_HOSTS: [&str; 3] = ["nodejs.org", "registry.npmjs.org", "static.rust-lang.org"];

/// The longest one source request may take.
pub const DEADLINE: Duration = Duration::from_secs(20);

const NODE_INDEX: &str = "https://nodejs.org/dist/index.json";
const BUN_PACKAGE: &str = "https://registry.npmjs.org/@oven%2fbun-linux-x64";
const RUST_DIST: &str = "https://static.rust-lang.org/dist/";
const RUST_TARGET: &str = "x86_64-unknown-linux-gnu";

const INDEX_BYTES: usize = 8 * 1024 * 1024;
const SUMS_BYTES: usize = 64 * 1024;

/// An artifact's digest, as its source publishes it, in hex.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "algorithm", content = "hex", rename_all = "lowercase")]
pub enum Digest {
    Sha256(String),
    Sha512(String),
}

/// One tool, resolved.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Resolved {
    pub tool: Tool,
    /// What was asked, such as `24`.
    pub request: Request,
    pub origin: Origin,
    /// The exact version, such as `24.24.0`.
    pub version: String,
    pub platform: &'static str,
    /// Where the source keeps this version's artifact.
    pub url: String,
    pub digest: Digest,
}

/// A job's runtimes, resolved once before its VM boots.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct Plan {
    pub runtimes: Vec<Resolved>,
    /// Every tool asked for and not provided, with its reason.
    pub rejected: Vec<Rejected>,
    pub excluded: Vec<&'static str>,
    pub unreadable: Option<Unreadable>,
}

/// What an answer is, which picks the one `Accept` header sent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Format {
    Json,
    /// The npm registry's abbreviated package document.
    NpmAbbreviated,
    Text,
}

impl Format {
    pub fn accept(self) -> &'static str {
        match self {
            Self::Json => "application/json",
            Self::NpmAbbreviated => "application/vnd.npm.install-v1+json",
            Self::Text => "text/plain",
        }
    }
}

/// Why a source request failed. Carries no detail on purpose.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    /// Not an approved HTTPS host, or not a public address.
    Refused,
    Redirect,
    TooLarge,
    /// The source has no such file.
    Missing,
    Failed,
}

impl From<Failure> for Reason {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Refused => Reason::SourceRefused,
            Failure::Redirect => Reason::SourceRedirect,
            Failure::TooLarge => Reason::SourceTooLarge,
            Failure::Missing => Reason::Unavailable,
            Failure::Failed => Reason::SourceFailed,
        }
    }
}

/// Reads one source document.
#[async_trait]
pub trait Fetch: Send + Sync {
    /// GET `url` with `format`'s `Accept` header and nothing else, and return
    /// at most `limit` bytes of a successful answer.
    async fn get(&self, url: &Url, format: Format, limit: usize) -> Result<Vec<u8>, Failure>;
}

/// The job's permission to fetch.
#[async_trait]
pub trait Permit: Send + Sync {
    /// Asked, and audited, before every request. `false` stops resolution.
    async fn allow(&self) -> bool;
    /// Completes when the job is revoked or cancelled during a request.
    async fn revoked(&self) {
        std::future::pending::<()>().await
    }
}

/// Whether `url` is an HTTPS URL on an approved host, with no credentials,
/// port or fragment.
pub fn approved(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.fragment().is_none()
        && url
            .host_str()
            .is_some_and(|host| APPROVED_HOSTS.contains(&host))
}

/// Resolves every selected tool. A revocation rejects the tool it stopped
/// and every tool after it.
pub async fn resolve(selection: Selection, fetch: &dyn Fetch, permit: &dyn Permit) -> Plan {
    let mut plan = Plan {
        runtimes: Vec::new(),
        rejected: selection.rejected,
        excluded: selection.excluded,
        unreadable: selection.unreadable,
    };
    let source = Source { fetch, permit };
    let mut revoked = false;
    for (tool, selected) in selection.tools {
        let resolved = if revoked {
            Err(Reason::Revoked)
        } else {
            match tool {
                Tool::Node => source.node(&selected.request).await,
                Tool::Bun => source.bun(&selected.request).await,
                Tool::Rust => source.rust(&selected.request).await,
            }
        };
        match resolved {
            Ok((version, url, digest)) => plan.runtimes.push(Resolved {
                tool,
                request: selected.request,
                origin: selected.origin,
                version: version.to_string(),
                platform: PLATFORM,
                url,
                digest,
            }),
            Err(reason) => {
                revoked |= reason == Reason::Revoked;
                plan.rejected.push(Rejected {
                    tool: tool.name().to_owned(),
                    origin: selected.origin,
                    reason,
                });
            }
        }
    }
    plan
}

/// The newest version that matches `request`. `latest` is the newest of
/// all and `lts` the newest of `lts`.
fn newest(request: &Request, versions: impl Iterator<Item = (Version, bool)>) -> Option<Version> {
    versions
        .filter(|(version, lts)| match request {
            Request::Exact(exact) => version == exact,
            Request::Prefix(prefix) => version.starts_with(prefix),
            Request::Latest | Request::Stable => true,
            Request::Lts => *lts,
        })
        .map(|(version, _)| version)
        .max()
}

fn is_hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

struct Source<'a> {
    fetch: &'a dyn Fetch,
    permit: &'a dyn Permit,
}

impl Source<'_> {
    async fn get(&self, url: &str, format: Format, limit: usize) -> Result<Vec<u8>, Reason> {
        let url = Url::parse(url).map_err(|_| Reason::SourceRefused)?;
        if !approved(&url) {
            return Err(Reason::SourceRefused);
        }
        if !self.permit.allow().await {
            return Err(Reason::Revoked);
        }
        tokio::select! {
            answer = tokio::time::timeout(DEADLINE, self.fetch.get(&url, format, limit)) => {
                match answer {
                    Ok(Ok(bytes)) if bytes.len() <= limit => Ok(bytes),
                    Ok(Ok(_)) => Err(Reason::SourceTooLarge),
                    Ok(Err(failure)) => Err(failure.into()),
                    Err(_) => Err(Reason::SourceFailed),
                }
            }
            () = self.permit.revoked() => Err(Reason::Revoked),
        }
    }

    async fn node(&self, request: &Request) -> Result<(Version, String, Digest), Reason> {
        #[derive(Deserialize)]
        struct Release {
            version: String,
            #[serde(default)]
            lts: serde_json::Value,
            #[serde(default)]
            files: Vec<String>,
        }
        let index = self.get(NODE_INDEX, Format::Json, INDEX_BYTES).await?;
        let releases: Vec<Release> =
            serde_json::from_slice(&index).map_err(|_| Reason::SourceUnreadable)?;
        let version = newest(
            request,
            releases.iter().filter_map(|release| {
                let version = Version::parse(release.version.strip_prefix('v')?)?;
                let built = release.files.iter().any(|file| file == PLATFORM);
                built.then_some((version, release.lts.is_string()))
            }),
        )
        .ok_or(Reason::Unavailable)?;
        let base = format!("https://nodejs.org/dist/v{version}/");
        let file = format!("node-v{version}-{PLATFORM}.tar.xz");
        let sums = self
            .get(&format!("{base}SHASUMS256.txt"), Format::Text, SUMS_BYTES)
            .await?;
        let sums = std::str::from_utf8(&sums).map_err(|_| Reason::SourceUnreadable)?;
        let digest = sums
            .lines()
            .find_map(|line| {
                let (hex, name) = line.split_once("  ")?;
                (name == file && is_hex(hex, 64)).then(|| hex.to_owned())
            })
            .ok_or(Reason::SourceUnreadable)?;
        Ok((version, format!("{base}{file}"), Digest::Sha256(digest)))
    }

    async fn bun(&self, request: &Request) -> Result<(Version, String, Digest), Reason> {
        #[derive(Deserialize)]
        struct Package {
            #[serde(rename = "dist-tags", default)]
            tags: std::collections::BTreeMap<String, String>,
            #[serde(default)]
            versions: std::collections::BTreeMap<String, Release>,
        }
        #[derive(Deserialize)]
        struct Release {
            dist: Dist,
        }
        #[derive(Deserialize)]
        struct Dist {
            #[serde(default)]
            integrity: String,
            #[serde(default)]
            tarball: String,
        }
        let document = self
            .get(BUN_PACKAGE, Format::NpmAbbreviated, INDEX_BYTES)
            .await?;
        let package: Package =
            serde_json::from_slice(&document).map_err(|_| Reason::SourceUnreadable)?;
        let version = match request {
            Request::Latest => package
                .tags
                .get("latest")
                .and_then(|tag| Version::parse(tag))
                .filter(|tag| package.versions.contains_key(&tag.to_string())),
            _ => newest(
                request,
                package
                    .versions
                    .keys()
                    .filter_map(|key| Some((Version::parse(key)?, false))),
            ),
        }
        .ok_or(Reason::Unavailable)?;
        let dist = &package.versions[&version.to_string()].dist;
        let url = format!(
            "https://registry.npmjs.org/@oven/bun-{PLATFORM}/-/bun-{PLATFORM}-{version}.tgz"
        );
        if dist.tarball != url {
            return Err(Reason::SourceUnreadable);
        }
        let digest = dist
            .integrity
            .split_whitespace()
            .find_map(|item| item.strip_prefix("sha512-"))
            .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
            .filter(|bytes| bytes.len() == 64)
            .map(|bytes| crate::sandbox::seed::tree::hex(&bytes))
            .ok_or(Reason::SourceUnreadable)?;
        Ok((version, url, Digest::Sha512(digest)))
    }

    async fn rust(&self, request: &Request) -> Result<(Version, String, Digest), Reason> {
        let channel = match request {
            Request::Stable | Request::Latest => "stable".to_owned(),
            Request::Exact(_) | Request::Prefix(_) => request.to_string(),
            Request::Lts => return Err(Reason::Unavailable),
        };
        let manifest = self
            .get(
                &format!("{RUST_DIST}channel-rust-{channel}.toml"),
                Format::Text,
                INDEX_BYTES,
            )
            .await?;
        let manifest = std::str::from_utf8(&manifest).map_err(|_| Reason::SourceUnreadable)?;
        let package = format!("[pkg.rust.target.{RUST_TARGET}]");
        let (mut table, mut version, mut available, mut url, mut hash) =
            ("", None, false, None, None);
        for line in manifest.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                table = line;
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim().trim_matches('"');
            match (table, key.trim()) {
                ("[pkg.rust]", "version") => {
                    version = value.split_whitespace().next().and_then(Version::parse);
                }
                (table, "available") if table == package => available = value == "true",
                (table, "xz_url") if table == package => url = Some(value.to_owned()),
                (table, "xz_hash") if table == package => hash = Some(value.to_owned()),
                _ => {}
            }
        }
        let version = version.ok_or(Reason::SourceUnreadable)?;
        if newest(request, std::iter::once((version, false))).is_none() {
            return Err(Reason::SourceUnreadable);
        }
        if !available {
            return Err(Reason::Unavailable);
        }
        let file = format!("/rust-{version}-{RUST_TARGET}.tar.xz");
        let url = url
            .filter(|url| {
                url.starts_with(RUST_DIST)
                    && url.ends_with(&file)
                    && !url.contains(['?', '#', '%'])
                    && !url.contains("..")
                    && Url::parse(url).is_ok_and(|url| approved(&url))
            })
            .ok_or(Reason::SourceUnreadable)?;
        let hash = hash
            .filter(|hash| is_hex(hash, 64))
            .ok_or(Reason::SourceUnreadable)?;
        Ok((version, url, Digest::Sha256(hash)))
    }
}

/// Source requests through [`crate::egress`].
pub struct Egress(crate::egress::Client);

impl Egress {
    pub fn new(app: &crate::App) -> Self {
        Self(app.egress.clone())
    }

    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self(crate::egress::Client::new().unwrap())
    }
}

#[async_trait]
impl Fetch for Egress {
    async fn get(&self, url: &Url, format: Format, limit: usize) -> Result<Vec<u8>, Failure> {
        if !approved(url) || crate::egress::admit(url).is_err() {
            return Err(Failure::Refused);
        }
        let mut response = self
            .0
            .get(url.clone())
            .header(reqwest::header::ACCEPT, format.accept())
            .send()
            .await
            .map_err(|error| match crate::egress::refused(&error) {
                true => Failure::Refused,
                false => Failure::Failed,
            })?;
        let status = response.status();
        if status.is_redirection() {
            return Err(Failure::Redirect);
        }
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(Failure::Missing);
        }
        if !status.is_success() {
            return Err(Failure::Failed);
        }
        if response
            .content_length()
            .is_some_and(|length| length > limit as u64)
        {
            return Err(Failure::TooLarge);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Failed)? {
            if chunk.len() > limit - body.len() {
                return Err(Failure::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}

/// The sandbox policy for a claimed chat run: an audited
/// [`crate::sandbox::policy::Action::Fetch`] check before each request, and
/// an unaudited check every two seconds while one runs.
pub struct JobPermit<'a> {
    pub app: &'a crate::App,
    pub job: &'a crate::Job,
}

#[async_trait]
impl Permit for JobPermit<'_> {
    async fn allow(&self) -> bool {
        use crate::sandbox::policy::{self, Action};
        policy::recheck(self.app, self.job, Action::Fetch)
            .await
            .allowed
    }

    async fn revoked(&self) {
        use crate::sandbox::policy::{self, Action, Mode, Request};
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let request = Request::job(self.job, Action::Fetch, Mode::Scratch, 0);
            if !policy::peek(self.app, &request).await.allowed {
                return;
            }
        }
    }
}
