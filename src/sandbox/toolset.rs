//! The read-only runtime disk a sandbox gets from verified cache entries
//! (PAS-4551).
//!
//! PAS-4550 resolves a job's runtimes once, before launch, to exact versions,
//! platforms and digests from approved sources. [`prepare`] serves each of
//! those archives from the [`cache`], which checks the current authorization
//! and the stored digest on every use, unpacks them on the host into mise's
//! data directory layout (`installs/<tool>/<version>/`), adds the verified
//! npm tarballs of an approved lockfile as npm's offline cache, writes a
//! trusted mise configuration, and builds one ext4 image of the result with
//! `mke2fs -d`. The image is itself a cache entry, keyed by everything that
//! went into it, so the next job with the same selection reuses it without
//! unpacking or downloading anything.
//!
//! The guest gets that image as one more `virtio-blk` disk opened
//! `readonly=on`, mounted read-only at [`GUEST_ROOT`]. No host directory is
//! shared and nothing in it carries a credential. Commands in the guest get
//! [`Toolset::env`]: the selected runtimes first on `PATH`, mise pointed at
//! the read-only data and its trusted configuration with automatic
//! installation off, and npm pointed at the offline cache. Build output and
//! mise's or npm's writable state stay on the disposable workspace and the
//! guest's tmpfs.
//!
//! [`Inventory`] reports what a start actually got: each runtime's exact
//! version, each tool that is missing and why, and the npm packages left out,
//! so `sandbox_start` can say so honestly. A start with nothing selected gets
//! no disk at all, as before.
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde::Serialize;
use sha2::{Digest as _, Sha256};

use super::cache::{
    self, Algorithm, Artifact, Authorize, Cache, Digest, Downloads, Entry, Fetch, Kind,
};
use super::npm;

#[cfg(test)]
mod tests;

/// Where the guest mounts the runtime disk, read-only.
pub const GUEST_ROOT: &str = "/opt/hoot/runtimes";
/// The runtime disk's file system label, which the guest's init looks for.
pub const LABEL: &str = "hoot-runtimes";
/// The `PATH` a guest command gets after the selected runtimes. The same
/// list the guest daemon uses on its own.
pub const BASE_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
/// The largest runtime archive the host downloads.
pub const MAX_ARCHIVE_BYTES: u64 = 1 << 30;
/// The largest runtime disk the host builds.
pub const MAX_IMAGE_BYTES: u64 = 8 << 30;
/// The most bytes and entries one archive may unpack to.
const MAX_UNPACKED_BYTES: u64 = 4 << 30;
const MAX_ENTRIES: usize = 250_000;
const MAX_PATH_BYTES: usize = 1024;
/// How long `mke2fs` may take.
const MKFS_TIMEOUT: Duration = Duration::from_secs(300);
/// Bump when the disk's layout changes, so older images are not reused.
const LAYOUT: &str = "hoot-toolset-v1";

/// An archive format the host can unpack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    TarGz,
    /// Unpacked with the host's `xz`, as Node and Rust publish them.
    TarXz,
    Tar,
}

/// How an archive's paths map onto the install root.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    /// Drop this many leading components, such as Node's
    /// `node-v24.12.0-linux-x64/` or an npm tarball's `package/`.
    Strip(u8),
    /// A Rust distribution tarball: `rust-<version>-<target>/<component>/...`,
    /// merged into one tree as its `install.sh` would, without the
    /// documentation components.
    RustDist,
}

impl Layout {
    /// The path an archive entry unpacks to, relative to the install root.
    /// `None` skips the entry; an error refuses the archive.
    fn map(self, raw: &Path) -> Result<Option<PathBuf>, Failure> {
        let parts = entry_parts(raw)?;
        match self {
            Self::Strip(strip) => {
                let strip = usize::from(strip);
                Ok((parts.len() > strip).then(|| parts[strip..].iter().collect()))
            }
            Self::RustDist => {
                // Top-level files (install.sh, components) and each
                // component's own manifest stay out.
                if parts.len() < 3 {
                    return Ok(None);
                }
                let component = parts[1].to_str().unwrap_or("");
                if component.starts_with("rust-docs")
                    || (parts.len() == 3 && parts[2] == "manifest.in")
                {
                    return Ok(None);
                }
                Ok(Some(parts[2..].iter().collect()))
            }
        }
    }
}

/// One resolved runtime, as PAS-4550's trusted selection hands it over.
#[derive(Clone, Debug)]
pub struct Runtime {
    /// The approved archive. Its kind is [`Kind::Runtime`].
    pub artifact: Artifact,
    pub format: Format,
    pub layout: Layout,
    /// Directories under the install root that go on `PATH`, such as `bin`.
    pub bin: Vec<String>,
}

/// A tool the selection could not provide, from PAS-4550 or from here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Missing {
    pub tool: String,
    /// The version that was asked for, when there was one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// A fixed word, such as `version_unavailable` or `not_authorized`.
    pub reason: &'static str,
}

/// An approved npm lockfile and where its packages may come from.
pub struct Lockfile {
    pub bytes: Vec<u8>,
    pub sha256: Digest,
    pub registries: npm::Registries,
}

/// What a start asks for. Built on the host from trusted inputs only.
pub struct Selection {
    /// The policy scope every artifact was approved under.
    pub scope: String,
    /// The guest's platform, such as `linux-x64`.
    pub platform: String,
    pub runtimes: Vec<Runtime>,
    /// Tools the selection already knows it cannot provide.
    pub missing: Vec<Missing>,
    pub lockfile: Option<Lockfile>,
}

impl Selection {
    /// The selection for a plan that PAS-4550's resolver produced, approved
    /// under `scope`. Every resolved tool becomes one runtime with the
    /// archive layout its source publishes; every rejected one is reported
    /// as missing with its own reason.
    pub fn from_plan(scope: &str, plan: &super::runtimes::resolve::Plan) -> Self {
        use super::runtimes::{Tool, resolve::Digest as Published};
        let mut runtimes = Vec::new();
        let mut missing = Vec::new();
        for resolved in &plan.runtimes {
            let digest = match &resolved.digest {
                Published::Sha256(hex) => Digest::sha256_hex(hex),
                Published::Sha512(hex) => cache::Digest::new(
                    Algorithm::Sha512,
                    (0..hex.len())
                        .step_by(2)
                        .filter_map(|i| hex.get(i..i + 2))
                        .filter_map(|pair| u8::from_str_radix(pair, 16).ok())
                        .collect(),
                ),
            };
            let (format, layout) = match resolved.tool {
                // nodejs.org's `node-v<version>-linux-x64.tar.xz`.
                Tool::Node => (Format::TarXz, Layout::Strip(1)),
                // The npm registry's `@oven/bun-linux-x64` tarball, `package/bin/bun`.
                Tool::Bun => (Format::TarGz, Layout::Strip(1)),
                // static.rust-lang.org's `rust-<version>-<target>.tar.xz`.
                Tool::Rust => (Format::TarXz, Layout::RustDist),
            };
            let (Some(digest), Ok(url)) = (digest, resolved.url.parse()) else {
                missing.push(Missing {
                    tool: resolved.tool.name().into(),
                    version: Some(resolved.version.clone()),
                    reason: "invalid_selection",
                });
                continue;
            };
            runtimes.push(Runtime {
                artifact: Artifact {
                    scope: scope.to_owned(),
                    kind: Kind::Runtime,
                    name: resolved.tool.name().into(),
                    version: resolved.version.clone(),
                    platform: resolved.platform.into(),
                    digest,
                    url: Some(url),
                    max_bytes: MAX_ARCHIVE_BYTES,
                },
                format,
                layout,
                bin: vec!["bin".into()],
            });
        }
        for rejected in &plan.rejected {
            missing.push(Missing {
                tool: rejected.tool.clone(),
                version: None,
                reason: rejected.reason.as_str(),
            });
        }
        if let Some(unreadable) = plan.unreadable {
            missing.push(Missing {
                tool: super::runtimes::MISE_TOML.into(),
                version: None,
                reason: unreadable.as_str(),
            });
        }
        Self {
            scope: scope.to_owned(),
            platform: super::runtimes::PLATFORM.into(),
            runtimes,
            missing,
            lockfile: None,
        }
    }
}

/// One runtime the guest has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Provided {
    pub tool: String,
    pub version: String,
    pub platform: String,
}

/// What the npm part of a start came to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct NpmInventory {
    /// Packages verified and available offline.
    pub packages: usize,
    /// Packages left out, with their reasons.
    pub missing: Vec<npm::Rejected>,
    /// Set when the lockfile itself was refused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused: Option<&'static str>,
}

/// What a start actually got, for `sandbox_start` to report.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Inventory {
    pub runtimes: Vec<Provided>,
    pub missing: Vec<Missing>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub npm: Option<NpmInventory>,
}

/// A built, verified runtime disk.
pub struct Toolset {
    image: Entry,
    pub inventory: Inventory,
    bins: Vec<String>,
    npm: bool,
}

impl std::fmt::Debug for Toolset {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("Toolset")
            .field("image", &self.image)
            .field("inventory", &self.inventory)
            .finish()
    }
}

impl Toolset {
    /// The image QEMU opens read-only. Held, so the cache keeps it, while
    /// this value lives.
    pub fn image(&self) -> &Path {
        self.image.path()
    }

    pub fn digest(&self) -> &Digest {
        self.image.digest()
    }

    /// The environment every guest command gets with this disk attached.
    /// Writable state goes to the guest's tmpfs.
    pub fn env(&self) -> Vec<(String, String)> {
        let mut path: Vec<String> = self.bins.clone();
        path.push(BASE_PATH.into());
        let mut env = vec![
            ("PATH".to_owned(), path.join(":")),
            ("MISE_DATA_DIR".to_owned(), GUEST_ROOT.to_owned()),
            ("MISE_CONFIG_DIR".to_owned(), format!("{GUEST_ROOT}/mise")),
            (
                "MISE_GLOBAL_CONFIG_FILE".to_owned(),
                format!("{GUEST_ROOT}/mise/config.toml"),
            ),
            ("MISE_CACHE_DIR".to_owned(), "/tmp/mise/cache".to_owned()),
            ("MISE_STATE_DIR".to_owned(), "/tmp/mise/state".to_owned()),
            ("MISE_OFFLINE".to_owned(), "1".to_owned()),
            ("MISE_AUTO_INSTALL".to_owned(), "0".to_owned()),
            ("MISE_EXEC_AUTO_INSTALL".to_owned(), "0".to_owned()),
            ("MISE_NOT_FOUND_AUTO_INSTALL".to_owned(), "0".to_owned()),
            ("MISE_TASK_RUN_AUTO_INSTALL".to_owned(), "0".to_owned()),
            ("MISE_PARANOID".to_owned(), "1".to_owned()),
        ];
        if self.npm {
            env.extend(
                [
                    ("npm_config_cache", format!("{GUEST_ROOT}/npm")),
                    ("npm_config_offline", "true".into()),
                    ("npm_config_audit", "false".into()),
                    ("npm_config_fund", "false".into()),
                    ("npm_config_update_notifier", "false".into()),
                    ("npm_config_logs_dir", "/tmp/npm-logs".into()),
                ]
                .map(|(k, v)| (k.to_owned(), v)),
            );
        }
        env
    }
}

/// The host programs a build uses.
#[derive(Clone, Debug)]
pub struct Tools {
    /// `HOOT_SANDBOX_MKE2FS`, by default `mke2fs` on `PATH`.
    pub mke2fs: PathBuf,
    /// `HOOT_SANDBOX_XZ`, by default `xz` on `PATH`, for `.tar.xz` archives.
    pub xz: PathBuf,
}

impl Default for Tools {
    fn default() -> Self {
        Self {
            mke2fs: "mke2fs".into(),
            xz: "xz".into(),
        }
    }
}

impl Tools {
    pub fn from_env(get: impl Fn(&str) -> Option<std::ffi::OsString>) -> Self {
        let path = |name: &str, default: &str| {
            get(name)
                .filter(|v| !v.is_empty())
                .map_or_else(|| default.into(), PathBuf::from)
        };
        Self {
            mke2fs: path("HOOT_SANDBOX_MKE2FS", "mke2fs"),
            xz: path("HOOT_SANDBOX_XZ", "xz"),
        }
    }
}

/// Why a runtime disk could not be built. Fixed words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Cache(cache::Miss),
    /// `mke2fs` failed, timed out or is missing.
    Image,
    TooLarge,
}

impl Failure {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Cache(miss) => miss.reason(),
            Self::Image => "runtime_image_failed",
            Self::TooLarge => "runtime_image_too_large",
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(self.reason())
    }
}

impl std::error::Error for Failure {}

fn tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
}

fn plain_dir(dir: &str) -> bool {
    !dir.is_empty()
        && dir.len() <= 128
        && Path::new(dir)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        && dir
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
}

/// Serves, unpacks and builds the selection's runtime disk. Tools that
/// cannot be served are reported in the inventory and left out; the rest
/// still start. With nothing to provide, there is no disk.
///
/// A disk built before for the same selection is reused after its own
/// digest check and a fresh authorization of every artifact in it, without
/// reading the archives again.
pub async fn prepare(
    cache: &Cache,
    tools: &Tools,
    selection: Selection,
    auth: &dyn Authorize,
    fetch: &dyn Fetch,
    downloads: Downloads,
) -> Result<(Option<Toolset>, Inventory), Failure> {
    let mut missing = selection.missing.clone();
    let mut runtimes: Vec<Runtime> = Vec::new();
    for runtime in selection.runtimes {
        let artifact = &runtime.artifact;
        let reject = |reason: &'static str| Missing {
            tool: artifact.name.clone(),
            version: Some(artifact.version.clone()),
            reason,
        };
        if artifact.kind != Kind::Runtime
            || artifact.scope != selection.scope
            || artifact.platform != selection.platform
            || !tool_name(&artifact.name)
            || !runtime.bin.iter().all(|b| plain_dir(b))
        {
            missing.push(reject("invalid_selection"));
        } else if runtimes.iter().any(|r| r.artifact.name == artifact.name) {
            missing.push(reject("duplicate_tool"));
        } else {
            runtimes.push(runtime);
        }
    }
    runtimes.sort_by(|a, b| a.artifact.name.cmp(&b.artifact.name));

    let mut plan = None;
    let mut npm_report = None;
    if let Some(lockfile) = &selection.lockfile {
        let approved = npm::Approved {
            bytes: &lockfile.bytes,
            sha256: &lockfile.sha256,
        };
        match npm::verify(approved, &lockfile.registries) {
            Ok(verified) => plan = Some(verified),
            Err(refusal) => {
                npm_report = Some(NpmInventory {
                    refused: Some(refusal.reason()),
                    ..NpmInventory::default()
                })
            }
        }
    }
    let disk = Disk {
        scope: &selection.scope,
        platform: &selection.platform,
    };

    // Warm: the whole selection was built before.
    if !runtimes.is_empty() || plan.as_ref().is_some_and(|p| !p.packages.is_empty()) {
        let packages: Vec<npm::Package> = plan.iter().flat_map(|p| p.packages.clone()).collect();
        let refs: Vec<&Runtime> = runtimes.iter().collect();
        let mut allowed = true;
        for artifact in runtimes
            .iter()
            .map(|r| r.artifact.clone())
            .chain(packages.iter().map(|p| p.artifact(&selection.scope)))
        {
            if !auth.allows(&artifact).await {
                allowed = false;
                break;
            }
        }
        if allowed && let Some(image) = disk.reuse(cache, &refs, &packages, auth, fetch).await {
            let mut inventory = Inventory {
                runtimes: provided(&refs),
                missing,
                npm: npm_report.or_else(|| {
                    plan.as_ref().map(|p| NpmInventory {
                        packages: p.packages.len(),
                        missing: p.rejected.clone(),
                        refused: None,
                    })
                }),
            };
            inventory.missing.sort_by(|a, b| a.tool.cmp(&b.tool));
            let toolset = Toolset {
                image,
                inventory: inventory.clone(),
                bins: bins(&refs),
                npm: !packages.is_empty(),
            };
            return Ok((Some(toolset), inventory));
        }
    }

    // Cold: serve each archive and package, then build.
    let mut served: Vec<(Runtime, Entry)> = Vec::new();
    for runtime in runtimes {
        match cache.get(&runtime.artifact, auth, fetch, downloads).await {
            Ok(entry) => served.push((runtime, entry)),
            Err(miss) => missing.push(Missing {
                tool: runtime.artifact.name.clone(),
                version: Some(runtime.artifact.version.clone()),
                reason: miss.reason(),
            }),
        }
    }
    let mut packages = Vec::new();
    if let Some(plan) = plan {
        let got = npm::provision(cache, &selection.scope, plan, auth, fetch, downloads).await;
        npm_report = Some(NpmInventory {
            packages: got.entries.len(),
            missing: got.rejected,
            refused: None,
        });
        packages = got.entries;
    }
    let refs: Vec<&Runtime> = served.iter().map(|(r, _)| r).collect();
    let mut inventory = Inventory {
        runtimes: provided(&refs),
        missing,
        npm: npm_report,
    };
    inventory.missing.sort_by(|a, b| a.tool.cmp(&b.tool));
    if served.is_empty() && packages.is_empty() {
        return Ok((None, inventory));
    }
    let package_list: Vec<npm::Package> = packages.iter().map(|(p, _)| p.clone()).collect();
    // A partial selection may have been built before too.
    let image = match disk.reuse(cache, &refs, &package_list, auth, fetch).await {
        Some(image) => image,
        None => {
            disk.build(cache, tools, &served, &packages, &inventory, auth, fetch)
                .await?
        }
    };
    let toolset = Toolset {
        image,
        inventory: inventory.clone(),
        bins: bins(&refs),
        npm: !packages.is_empty(),
    };
    Ok((Some(toolset), inventory))
}

fn provided(runtimes: &[&Runtime]) -> Vec<Provided> {
    runtimes
        .iter()
        .map(|r| Provided {
            tool: r.artifact.name.clone(),
            version: r.artifact.version.clone(),
            platform: r.artifact.platform.clone(),
        })
        .collect()
}

fn bins(runtimes: &[&Runtime]) -> Vec<String> {
    runtimes
        .iter()
        .flat_map(|r| {
            r.bin.iter().map(|b| {
                format!(
                    "{GUEST_ROOT}/installs/{}/{}/{b}",
                    r.artifact.name, r.artifact.version
                )
            })
        })
        .collect()
}

/// One scope and platform's runtime disks.
struct Disk<'a> {
    scope: &'a str,
    platform: &'a str,
}

impl Disk<'_> {
    fn artifact(&self, key: &str, digest: Digest) -> Artifact {
        Artifact {
            scope: self.scope.to_owned(),
            kind: Kind::Toolset,
            name: "toolset".into(),
            version: key.to_owned(),
            platform: self.platform.to_owned(),
            digest,
            url: None,
            max_bytes: MAX_IMAGE_BYTES,
        }
    }

    /// The disk built before for exactly these runtimes and packages, after
    /// the cache's authorization and digest checks.
    async fn reuse(
        &self,
        cache: &Cache,
        runtimes: &[&Runtime],
        packages: &[npm::Package],
        auth: &dyn Authorize,
        fetch: &dyn Fetch,
    ) -> Option<Entry> {
        let key = selection_key(self.scope, self.platform, runtimes, packages);
        let digest = cache.pointer(&key)?;
        cache
            .get(
                &self.artifact(&key, digest),
                auth,
                fetch,
                Downloads::Disabled,
            )
            .await
            .ok()
    }

    #[allow(clippy::too_many_arguments)]
    async fn build(
        &self,
        cache: &Cache,
        tools: &Tools,
        served: &[(Runtime, Entry)],
        packages: &[(npm::Package, Entry)],
        inventory: &Inventory,
        auth: &dyn Authorize,
        fetch: &dyn Fetch,
    ) -> Result<Entry, Failure> {
        let refs: Vec<&Runtime> = served.iter().map(|(r, _)| r).collect();
        let package_list: Vec<npm::Package> = packages.iter().map(|(p, _)| p.clone()).collect();
        let key = selection_key(self.scope, self.platform, &refs, &package_list);
        let config = mise_config(&refs);
        let scratch = cache
            .scratch()
            .map_err(|_| Failure::Cache(cache::Miss::CacheUnavailable))?;
        let image = scratch.path().join("runtimes.ext4");
        let build = {
            let stage = scratch.path().join("stage");
            let image = image.clone();
            let tools = tools.clone();
            let runtimes: Vec<(Runtime, PathBuf)> = served
                .iter()
                .map(|(r, e)| (r.clone(), e.path().to_owned()))
                .collect();
            let tarballs: Vec<(Digest, PathBuf)> = packages
                .iter()
                .map(|(_, e)| (e.digest().clone(), e.path().to_owned()))
                .collect();
            let inventory = inventory.clone();
            tokio::task::spawn_blocking(move || {
                stage_disk(&tools, &stage, &runtimes, &tarballs, &config, &inventory)?;
                build_image(&tools.mke2fs, &stage, &image)?;
                Digest::of_file(Algorithm::Sha256, &image).map_err(|_| Failure::Image)
            })
        };
        let digest = build
            .await
            .map_err(|_| Failure::Image)?
            .inspect_err(|failure| {
                tracing::warn!(
                    reason = failure.reason(),
                    "could not build a sandbox runtime disk"
                );
            })?;
        let artifact = self.artifact(&key, digest);
        let entry = cache
            .insert(&artifact, image)
            .await
            .map_err(Failure::Cache)?;
        cache
            .set_pointer(&key, entry.digest())
            .map_err(|_| Failure::Cache(cache::Miss::CacheUnavailable))?;
        drop(entry);
        // Checked like any other use before it is handed out.
        cache
            .get(&artifact, auth, fetch, Downloads::Disabled)
            .await
            .map_err(Failure::Cache)
    }
}

/// The trusted mise configuration: exactly the tools on the disk.
fn mise_config(runtimes: &[&Runtime]) -> String {
    let mut text = String::from("# Written by the Hoot host. Read-only in the guest.\n[tools]\n");
    for runtime in runtimes {
        text.push_str(&format!(
            "{} = \"{}\"\n",
            runtime.artifact.name, runtime.artifact.version
        ));
    }
    text
}

/// Everything that goes into a disk: the layout, scope and platform, each
/// runtime's exact version, digest, format and `PATH` entries, and each
/// package's integrity.
fn selection_key(
    scope: &str,
    platform: &str,
    runtimes: &[&Runtime],
    packages: &[npm::Package],
) -> String {
    let mut hasher = Sha256::new();
    let mut part = |text: &str| {
        hasher.update(text.len().to_le_bytes());
        hasher.update(text.as_bytes());
    };
    for text in [LAYOUT, scope, platform] {
        part(text);
    }
    for runtime in runtimes {
        part(&runtime.artifact.name);
        part(&runtime.artifact.version);
        part(&format!("{:?}", runtime.artifact.digest));
        part(&format!("{:?}/{:?}", runtime.format, runtime.layout));
        part(&runtime.bin.join(":"));
    }
    let mut digests: Vec<String> = packages
        .iter()
        .map(|p| format!("{:?}", p.integrity))
        .collect();
    digests.sort();
    digests.dedup();
    for digest in digests {
        part(&digest);
    }
    hasher
        .finalize()
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn mkdir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(path)
}

/// Lays out the disk's contents under `stage`.
fn stage_disk(
    tools: &Tools,
    stage: &Path,
    runtimes: &[(Runtime, PathBuf)],
    tarballs: &[(Digest, PathBuf)],
    config: &str,
    inventory: &Inventory,
) -> Result<(), Failure> {
    let io = |_: io::Error| Failure::Image;
    mkdir(&stage.join("installs")).map_err(io)?;
    mkdir(&stage.join("mise")).map_err(io)?;
    for (runtime, archive) in runtimes {
        let root = stage
            .join("installs")
            .join(&runtime.artifact.name)
            .join(&runtime.artifact.version);
        mkdir(&root).map_err(io)?;
        let layout = runtime.layout;
        match runtime.format {
            Format::TarGz => {
                let file = fs::File::open(archive).map_err(io)?;
                unpack(flate2::read::GzDecoder::new(file), &root, layout)?;
            }
            Format::Tar => unpack(fs::File::open(archive).map_err(io)?, &root, layout)?,
            Format::TarXz => unpack_xz(&tools.xz, archive, &root, layout)?,
        }
    }
    if !tarballs.is_empty() {
        let dir = stage.join("npm");
        for (digest, path) in tarballs {
            let hex = digest.hex();
            let target = dir
                .join("_cacache/content-v2")
                .join(digest.algorithm.name())
                .join(&hex[..2])
                .join(&hex[2..4]);
            mkdir(&target).map_err(io)?;
            let target = target.join(&hex[4..]);
            fs::copy(path, &target).map_err(io)?;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o444)).map_err(io)?;
        }
    }
    fs::write(stage.join("mise/config.toml"), config).map_err(io)?;
    fs::write(
        stage.join("inventory.json"),
        serde_json::to_vec_pretty(inventory).map_err(|_| Failure::Image)?,
    )
    .map_err(io)?;
    for file in ["mise/config.toml", "inventory.json"] {
        fs::set_permissions(stage.join(file), fs::Permissions::from_mode(0o444)).map_err(io)?;
    }
    Ok(())
}

/// An archive path's components, refusing absolute paths and `..`.
fn entry_parts(raw: &Path) -> Result<Vec<&std::ffi::OsStr>, Failure> {
    let text = raw.to_str().ok_or(Failure::Image)?;
    if text.len() > MAX_PATH_BYTES {
        return Err(Failure::Image);
    }
    let mut parts = Vec::new();
    for component in raw.components() {
        match component {
            Component::Normal(part) => parts.push(part),
            Component::CurDir => {}
            _ => return Err(Failure::Image),
        }
    }
    Ok(parts)
}

/// Unpacks a `.tar.xz` through the host's `xz`, with an empty environment.
fn unpack_xz(xz: &Path, archive: &Path, root: &Path, layout: Layout) -> Result<(), Failure> {
    let mut child = std::process::Command::new(xz)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .args(["-dc", "--"])
        .arg(archive)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Failure::Image)?;
    let stdout = child.stdout.take().ok_or(Failure::Image)?;
    let unpacked = unpack(stdout, root, layout);
    if unpacked.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|_| Failure::Image)?;
    unpacked?;
    if status.success() {
        Ok(())
    } else {
        Err(Failure::Image)
    }
}

/// Whether a link at `at` (relative to the root) pointing to `target` stays
/// inside the root.
fn link_stays_inside(at: &Path, target: &Path) -> bool {
    if target.is_absolute() {
        return false;
    }
    let mut depth: isize = at.components().count() as isize - 1;
    for component in target.components() {
        match component {
            Component::Normal(_) => depth += 1,
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            Component::CurDir => {}
            _ => return false,
        }
    }
    true
}

/// Unpacks a tar stream under `root`. Only directories, regular files and
/// relative links that stay inside the root are accepted; nothing is written
/// through a link.
fn unpack(reader: impl Read, root: &Path, layout: Layout) -> Result<(), Failure> {
    let mut archive = tar::Archive::new(reader);
    let mut total: u64 = 0;
    let mut count = 0usize;
    let entries = archive.entries().map_err(|_| Failure::Image)?;
    for entry in entries {
        let mut entry = entry.map_err(|_| Failure::Image)?;
        count += 1;
        if count > MAX_ENTRIES {
            return Err(Failure::TooLarge);
        }
        let raw = entry.path().map_err(|_| Failure::Image)?.into_owned();
        let Some(relative) = layout.map(&raw)? else {
            continue;
        };
        let target = root.join(&relative);
        // Never write below a link.
        let mut walk = root.to_path_buf();
        for part in relative.parent().into_iter().flat_map(Path::components) {
            walk.push(part);
            if fs::symlink_metadata(&walk).is_ok_and(|m| !m.is_dir()) {
                return Err(Failure::Image);
            }
        }
        let kind = entry.header().entry_type();
        let mode = entry.header().mode().unwrap_or(0o644);
        if kind.is_dir() {
            mkdir(&target).map_err(|_| Failure::Image)?;
        } else if kind.is_file() {
            let size = entry.size();
            total = total.saturating_add(size);
            if total > MAX_UNPACKED_BYTES {
                return Err(Failure::TooLarge);
            }
            if let Some(parent) = target.parent() {
                mkdir(parent).map_err(|_| Failure::Image)?;
            }
            if fs::symlink_metadata(&target).is_ok() {
                return Err(Failure::Image);
            }
            let mut out = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .map_err(|_| Failure::Image)?;
            io::copy(&mut entry, &mut out).map_err(|_| Failure::Image)?;
            let mode = if mode & 0o111 != 0 { 0o555 } else { 0o444 };
            fs::set_permissions(&target, fs::Permissions::from_mode(mode))
                .map_err(|_| Failure::Image)?;
        } else if kind.is_symlink() {
            let link = entry
                .link_name()
                .map_err(|_| Failure::Image)?
                .ok_or(Failure::Image)?
                .into_owned();
            if !link_stays_inside(&relative, &link) {
                return Err(Failure::Image);
            }
            if let Some(parent) = target.parent() {
                mkdir(parent).map_err(|_| Failure::Image)?;
            }
            std::os::unix::fs::symlink(&link, &target).map_err(|_| Failure::Image)?;
        } else if matches!(
            kind,
            tar::EntryType::XGlobalHeader | tar::EntryType::XHeader
        ) {
            continue;
        } else {
            // Hard links, devices, FIFOs and anything else.
            return Err(Failure::Image);
        }
    }
    Ok(())
}

fn tree_bytes(dir: &Path) -> io::Result<(u64, u64)> {
    let mut bytes = 0;
    let mut inodes = 1;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        inodes += 1;
        if meta.is_dir() {
            let (b, i) = tree_bytes(&entry.path())?;
            bytes += b;
            inodes += i;
        } else {
            // Rounded up to whole 4 KiB blocks.
            bytes += meta.len().div_ceil(4096) * 4096;
        }
    }
    Ok((bytes, inodes))
}

/// Builds a read-only ext4 image of `stage` with `mke2fs -d`, sized to fit.
fn build_image(mke2fs: &Path, stage: &Path, image: &Path) -> Result<(), Failure> {
    let (bytes, inodes) = tree_bytes(stage).map_err(|_| Failure::Image)?;
    // Room for metadata, directories and inode tables, with a margin.
    let size = (bytes + inodes * 512 + (16 << 20)) * 11 / 10;
    if size > MAX_IMAGE_BYTES {
        return Err(Failure::TooLarge);
    }
    let size_kib = size.div_ceil(1024);
    let mut command = std::process::Command::new(mke2fs);
    command
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("E2FSPROGS_FAKE_TIME", "0")
        .args(["-q", "-F", "-t", "ext4", "-L", LABEL, "-m", "0"])
        .args(["-O", "^has_journal", "-b", "4096"])
        .arg("-N")
        .arg((inodes + 1024).to_string())
        .args([
            "-U",
            "clear",
            "-E",
            "root_owner=0:0,hash_seed=6f1d3b52-0000-4000-8000-000000000000",
        ])
        .arg("-d")
        .arg(stage)
        .arg(image)
        .arg(format!("{size_kib}k"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|_| Failure::Image)?;
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => {
                let mut err = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut err);
                }
                tracing::warn!(stderr = %err.chars().take(500).collect::<String>(), "mke2fs failed");
                return Err(Failure::Image);
            }
            Ok(None) if started.elapsed() > MKFS_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::Image);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return Err(Failure::Image),
        }
    }
}
