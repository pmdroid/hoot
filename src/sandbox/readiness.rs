//! Whether this host can run QEMU sandboxes, as `hoot check` reports it.
//!
//! Each check names a precise reason when it fails. Sandbox tools are offered
//! only when [`Report::ready`] holds: a missing or tampered image, or a host
//! without KVM, QEMU, storage, confinement or delegated cgroups, keeps them
//! off. Nothing else in Hoot depends on this module, so ordinary startup and
//! the read-only tools work on hosts without QEMU.
//!
//! The image is the output of `images/guest/build.sh`. The operator points
//! `HOOT_SANDBOX_IMAGE` at its `manifest.json` and pins the manifest's
//! published digest in `HOOT_SANDBOX_IMAGE_SHA256`. Every artifact digest is
//! then checked against the pinned manifest.
use std::{
    collections::BTreeMap,
    ffi::{CString, OsString},
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
    },
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use serde::Deserialize;
use sha2::{Digest, Sha256};

/// The manifest schema this Hoot reads. `images/guest/manifest.py` writes it.
pub const SCHEMA: u32 = 1;
/// The writable workspace one VM gets by default. PAS-4542 makes it a setting.
pub const DEFAULT_WORKSPACE_BYTES: u64 = 8 << 30;
/// Disposable runtime files and sockets beside each workspace.
const RUNTIME_OVERHEAD_BYTES: u64 = 512 << 20;
/// Used for the QEMU check when the image cannot be read.
const DEFAULT_QEMU_MIN: (u32, u32) = (8, 2);
/// `KVM_GET_API_VERSION`, `_IO(KVMIO, 0x00)`. Every KVM kernel answers 12.
const KVM_GET_API_VERSION: libc::c_ulong = 0xAE00;
const KVM_API_VERSION: libc::c_int = 12;
/// cgroup v2 controllers a VM's limits need.
const CONTROLLERS: [&str; 3] = ["cpu", "memory", "pids"];
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
/// The artifacts a manifest lists, each at a fixed name beside it.
const ARTIFACTS: [(&str, &str); 4] = [
    ("kernel", "vmlinuz"),
    ("initrd", "initrd.img"),
    ("rootfs", "rootfs.ext4"),
    ("packages", "packages.lock"),
];

/// Where to find the image, QEMU and the per-VM storage. Read from the
/// environment by [`Settings::from_env`]; the host paths are fixed except in
/// tests.
#[derive(Clone, Debug)]
pub struct Settings {
    /// `HOOT_SANDBOX_IMAGE`: the image's `manifest.json`.
    pub image: Option<PathBuf>,
    /// `HOOT_SANDBOX_IMAGE_SHA256`: the manifest digest published with the image.
    pub image_sha256: Option<String>,
    /// `HOOT_SANDBOX_RUNTIME`: the private base directory that holds each
    /// VM's runtime directory with its workspace disk and sockets.
    pub runtime: Option<PathBuf>,
    /// `HOOT_SANDBOX_QEMU`, by default `qemu-system-x86_64` on `PATH`.
    pub qemu: PathBuf,
    /// `HOOT_SANDBOX_QEMU_IMG`, by default `qemu-img` on `PATH`.
    pub qemu_img: PathBuf,
    pub workspace_bytes: u64,
    pub kvm: PathBuf,
    pub cgroup_root: PathBuf,
    pub self_cgroup: PathBuf,
}

impl Settings {
    pub fn from_env(get: impl Fn(&str) -> Option<OsString>) -> Self {
        let path = |name| get(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        Settings {
            image: path("HOOT_SANDBOX_IMAGE"),
            image_sha256: get("HOOT_SANDBOX_IMAGE_SHA256").and_then(|v| v.into_string().ok()),
            runtime: path("HOOT_SANDBOX_RUNTIME"),
            qemu: path("HOOT_SANDBOX_QEMU").unwrap_or_else(|| "qemu-system-x86_64".into()),
            qemu_img: path("HOOT_SANDBOX_QEMU_IMG").unwrap_or_else(|| "qemu-img".into()),
            workspace_bytes: DEFAULT_WORKSPACE_BYTES,
            kvm: super::qemu::KVM_DEVICE.into(),
            cgroup_root: "/sys/fs/cgroup".into(),
            self_cgroup: "/proc/self/cgroup".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ready,
    /// Usable, with something the operator should know, such as an image
    /// that carries the development fixture in place of the guest daemon.
    Warning,
    Unavailable,
}

#[derive(Clone, Debug)]
pub struct Check {
    /// A fixed label: image, kvm, qemu, qemu_img, storage, confinement, cgroups.
    pub name: &'static str,
    pub status: Status,
    pub detail: String,
}

impl Check {
    fn ready(name: &'static str, detail: impl Into<String>) -> Self {
        let (status, detail) = (Status::Ready, detail.into());
        Check {
            name,
            status,
            detail,
        }
    }
    fn warning(name: &'static str, detail: impl Into<String>) -> Self {
        let (status, detail) = (Status::Warning, detail.into());
        Check {
            name,
            status,
            detail,
        }
    }
    fn unavailable(name: &'static str, detail: impl Into<String>) -> Self {
        let (status, detail) = (Status::Unavailable, detail.into());
        Check {
            name,
            status,
            detail,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Report {
    pub checks: Vec<Check>,
}

impl Report {
    /// True when sandbox tools may be offered on this host.
    pub fn ready(&self) -> bool {
        self.checks.iter().all(|c| c.status != Status::Unavailable)
    }
}

/// One line for the outcome, then one line per check.
impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.ready() {
            writeln!(f, "Sandbox: ready.")?;
        } else {
            writeln!(
                f,
                "Sandbox: unavailable. Sandbox tools stay off; the rest of Hoot works without them."
            )?;
        }
        for check in &self.checks {
            let status = match check.status {
                Status::Ready => "ok",
                Status::Warning => "warning",
                Status::Unavailable => "unavailable",
            };
            writeln!(f, "  {}: {status}: {}", check.name, check.detail)?;
        }
        Ok(())
    }
}

/// Run every check. Blocking: reads the whole image to verify its digests
/// and starts QEMU twice, so call it from a blocking thread.
pub fn check(settings: &Settings) -> Report {
    let (image, manifest) = image(settings);
    let qemu_min = manifest
        .as_ref()
        .and_then(|(m, _)| parse_version(&m.requirements.qemu_min))
        .unwrap_or(DEFAULT_QEMU_MIN);
    let (qemu_check, qemu_version) = qemu(&settings.qemu, qemu_min);
    let rootfs = manifest
        .as_ref()
        .map(|(m, dir)| (dir.join("rootfs.ext4"), m.rootfs.size));
    Report {
        checks: vec![
            image,
            kvm(&settings.kvm),
            qemu_check,
            qemu_img(&settings.qemu_img, qemu_version, rootfs),
            storage(settings.runtime.as_deref(), settings.workspace_bytes),
            confinement(),
            cgroups(&settings.cgroup_root, &settings.self_cgroup),
        ],
    }
}

/// The runtimes the verified image's manifest lists, name to version, or
/// none when the image cannot be verified. Blocking, like [`check`].
pub fn runtimes(settings: &Settings) -> BTreeMap<String, String> {
    image(settings)
        .1
        .map(|(manifest, _)| manifest.runtimes)
        .unwrap_or_default()
}

/// The verified image as QEMU boots it, or the reason it cannot be used.
/// Every artifact digest is checked against the pinned manifest first.
pub fn verified_image(settings: &Settings) -> Result<super::qemu::Image, String> {
    let (check, found) = image(settings);
    let Some((manifest, dir)) = found else {
        return Err(check.detail);
    };
    Ok(super::qemu::Image {
        kernel: dir.join("vmlinuz"),
        root: dir.join("rootfs.ext4"),
        initrd: Some(dir.join("initrd.img")),
        init: "/usr/lib/hoot/init".into(),
        cmdline: Some(manifest.kernel.cmdline),
    })
}

#[derive(Debug, Deserialize)]
pub struct Manifest {
    pub schema: u32,
    pub image: Image,
    pub kernel: Kernel,
    pub initrd: Artifact,
    pub rootfs: Artifact,
    pub packages: Artifact,
    pub daemon: Daemon,
    pub runtimes: BTreeMap<String, String>,
    pub requirements: Requirements,
}

#[derive(Debug, Deserialize)]
pub struct Image {
    pub name: String,
    pub version: String,
    pub debian_suite: String,
    pub debian_snapshot: String,
}

#[derive(Debug, Deserialize)]
pub struct Kernel {
    #[serde(flatten)]
    pub artifact: Artifact,
    pub version: String,
    pub cmdline: String,
}

#[derive(Debug, Deserialize)]
pub struct Artifact {
    pub file: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Deserialize)]
pub struct Daemon {
    /// `guestd` for the real daemon, `fixture` for the development stand-in.
    pub kind: String,
    pub version: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Requirements {
    pub qemu_min: String,
    pub sandbox_uid: u32,
}

impl Manifest {
    fn artifact(&self, key: &str) -> &Artifact {
        match key {
            "kernel" => &self.kernel.artifact,
            "initrd" => &self.initrd,
            "rootfs" => &self.rootfs,
            _ => &self.packages,
        }
    }
}

fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buf = vec![0; 1 << 20];
    loop {
        match file.read(&mut buf)? {
            0 => break,
            n => digest.update(&buf[..n]),
        }
    }
    Ok(hex(&digest.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Verify the pinned manifest and every artifact it lists. On success also
/// returns the manifest and its directory for the QEMU checks.
fn image(settings: &Settings) -> (Check, Option<(Manifest, PathBuf)>) {
    const NAME: &str = "image";
    let Some(path) = settings.image.as_deref() else {
        return (
            Check::unavailable(
                NAME,
                "not configured: set HOOT_SANDBOX_IMAGE to the image's manifest.json",
            ),
            None,
        );
    };
    let Some(pinned) = settings
        .image_sha256
        .as_deref()
        .map(str::to_ascii_lowercase)
    else {
        return (
            Check::unavailable(
                NAME,
                "HOOT_SANDBOX_IMAGE_SHA256 is not set: pin the manifest digest published with the image",
            ),
            None,
        );
    };
    if pinned.len() != 64 || !pinned.bytes().all(|b| b.is_ascii_hexdigit()) {
        return (
            Check::unavailable(
                NAME,
                "HOOT_SANDBOX_IMAGE_SHA256 must be 64 hexadecimal digits",
            ),
            None,
        );
    }
    let raw = match fs::read(path) {
        Ok(raw) => raw,
        Err(e) => {
            return (
                Check::unavailable(NAME, format!("cannot read {}: {e}", path.display())),
                None,
            );
        }
    };
    if hex(&Sha256::digest(&raw)) != pinned {
        return (
            Check::unavailable(
                NAME,
                format!(
                    "{} does not match HOOT_SANDBOX_IMAGE_SHA256: the manifest was changed or another image is installed",
                    path.display()
                ),
            ),
            None,
        );
    }
    let manifest: Manifest = match serde_json::from_slice(&raw) {
        Ok(m) => m,
        Err(e) => {
            return (
                Check::unavailable(NAME, format!("manifest.json is not a valid manifest: {e}")),
                None,
            );
        }
    };
    if manifest.schema != SCHEMA {
        return (
            Check::unavailable(
                NAME,
                format!(
                    "manifest schema {} is not supported; this Hoot reads schema {SCHEMA}",
                    manifest.schema
                ),
            ),
            None,
        );
    }
    let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
    for (key, expected) in ARTIFACTS {
        let entry = manifest.artifact(key);
        if entry.file != expected {
            return (
                Check::unavailable(
                    NAME,
                    format!("{key} must be the file {expected}, not {:?}", entry.file),
                ),
                None,
            );
        }
        let file = dir.join(expected);
        match fs::symlink_metadata(&file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return (
                    Check::unavailable(
                        NAME,
                        format!("{key} artifact {} is missing", file.display()),
                    ),
                    None,
                );
            }
            Err(e) => {
                return (
                    Check::unavailable(NAME, format!("cannot read {}: {e}", file.display())),
                    None,
                );
            }
            Ok(meta) if !meta.file_type().is_file() => {
                return (
                    Check::unavailable(
                        NAME,
                        format!("{key} artifact {} is not a regular file", file.display()),
                    ),
                    None,
                );
            }
            Ok(meta) if meta.len() != entry.size => {
                return (
                    Check::unavailable(
                        NAME,
                        format!(
                            "{key} artifact {} is {} bytes, the manifest says {}: it was changed or only partly copied",
                            file.display(),
                            meta.len(),
                            entry.size
                        ),
                    ),
                    None,
                );
            }
            Ok(_) => {}
        }
        match sha256_file(&file) {
            Ok(digest) if digest == entry.sha256 => {}
            Ok(_) => {
                return (
                    Check::unavailable(
                        NAME,
                        format!(
                            "{key} artifact {} digest differs from the manifest: it was changed",
                            file.display()
                        ),
                    ),
                    None,
                );
            }
            Err(e) => {
                return (
                    Check::unavailable(NAME, format!("cannot read {}: {e}", file.display())),
                    None,
                );
            }
        }
    }
    let runtimes = [
        "python",
        "node",
        "git",
        "ripgrep",
        "chromium",
        "playwright",
        "mise",
    ]
    .iter()
    .filter_map(|k| manifest.runtimes.get(*k).map(|v| format!("{k} {v}")))
    .collect::<Vec<_>>()
    .join(", ");
    let summary = format!(
        "{} {} (Debian {} snapshot {}), kernel {}; {runtimes}",
        manifest.image.name,
        manifest.image.version,
        manifest.image.debian_suite,
        manifest.image.debian_snapshot,
        manifest.kernel.version,
    );
    let check = match (
        manifest.daemon.kind.as_str(),
        manifest.daemon.version.as_deref(),
    ) {
        ("guestd", Some(v)) => Check::ready(NAME, format!("{summary}; hoot-guestd {v}")),
        ("fixture", _) => Check::warning(
            NAME,
            format!(
                "{summary}; carries the development fixture, not hoot-guestd, so it is not for a pilot"
            ),
        ),
        (kind, _) => {
            return (
                Check::unavailable(
                    NAME,
                    format!("unknown daemon kind {kind:?} in the manifest"),
                ),
                None,
            );
        }
    };
    (check, Some((manifest, dir)))
}

fn kvm(path: &Path) -> Check {
    const NAME: &str = "kvm";
    let device = match OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_CLOEXEC)
        .open(path)
    {
        Ok(device) => device,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Check::unavailable(
                NAME,
                format!(
                    "{} is missing: hardware virtualization is off in the firmware, the kvm module is not loaded, or the container hides the device",
                    path.display()
                ),
            );
        }
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let owner = fs::metadata(path)
                .map(|m| {
                    format!(
                        " (group {}, mode {:o})",
                        m.gid(),
                        m.permissions().mode() & 0o777
                    )
                })
                .unwrap_or_default();
            return Check::unavailable(
                NAME,
                format!(
                    "this account cannot open {} for reading and writing{owner}: add the service account to the group that owns it",
                    path.display()
                ),
            );
        }
        Err(e) => return Check::unavailable(NAME, format!("cannot open {}: {e}", path.display())),
    };
    match device.metadata() {
        Ok(m) if m.file_type().is_char_device() => {}
        _ => {
            return Check::unavailable(
                NAME,
                format!("{} is not a character device", path.display()),
            );
        }
    }
    // SAFETY: KVM_GET_API_VERSION takes no argument and only returns a number.
    let version = unsafe { libc::ioctl(device.as_raw_fd(), KVM_GET_API_VERSION as _, 0) };
    if version != KVM_API_VERSION {
        return Check::unavailable(
            NAME,
            format!(
                "{} answered KVM API version {version}, expected {KVM_API_VERSION}",
                path.display()
            ),
        );
    }
    Check::ready(
        NAME,
        format!(
            "{} readable and writable, KVM API {version}",
            path.display()
        ),
    )
}

/// Find a program the way a shell would, so it can then run with an empty
/// environment.
pub(super) fn resolve(program: &Path) -> Option<PathBuf> {
    if program.components().count() > 1 {
        return program.is_file().then(|| program.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

/// Standard output of a short command, with a clean environment and a
/// deadline.
fn output(program: &Path, args: &[&OsStrRef]) -> Result<String, String> {
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run {}: {e}", program.display()))?;
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    let mut stdout = child.stdout.take().expect("piped");
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        stdout.read_to_string(&mut text).map(|_| text)
    });
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "{} did not answer within {}s",
                program.display(),
                COMMAND_TIMEOUT.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let text = reader
        .join()
        .map_err(|_| "reader thread failed".to_string())?
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!("{} exited with {status}", program.display()));
    }
    Ok(text)
}

type OsStrRef = std::ffi::OsStr;

fn os(s: &str) -> &OsStrRef {
    OsStrRef::new(s)
}

/// The first `major.minor` in a version string, such as `8.2` in
/// "QEMU emulator version 8.2.2 (Debian 1:8.2.2+ds-0ubuntu1.20)".
fn parse_version(text: &str) -> Option<(u32, u32)> {
    let re = regex::Regex::new(r"(\d+)\.(\d+)").expect("static pattern");
    let caps = re.captures(text)?;
    Some((caps[1].parse().ok()?, caps[2].parse().ok()?))
}

fn qemu(program: &Path, min: (u32, u32)) -> (Check, Option<(u32, u32)>) {
    const NAME: &str = "qemu";
    let Some(path) = resolve(program) else {
        return (
            Check::unavailable(
                NAME,
                format!("{} is not installed or not on PATH", program.display()),
            ),
            None,
        );
    };
    let text = match output(&path, &[os("--version")]) {
        Ok(text) => text,
        Err(e) => return (Check::unavailable(NAME, e), None),
    };
    let first = text.lines().next().unwrap_or_default().trim().to_string();
    let Some(version) = first
        .strip_prefix("QEMU emulator version")
        .and_then(parse_version)
    else {
        return (
            Check::unavailable(
                NAME,
                format!("{} did not report a QEMU version", path.display()),
            ),
            None,
        );
    };
    if version < min {
        return (
            Check::unavailable(
                NAME,
                format!(
                    "QEMU {}.{} is older than the {}.{} the image needs",
                    version.0, version.1, min.0, min.1
                ),
            ),
            Some(version),
        );
    }
    let machines = match output(&path, &[os("-machine"), os("help")]) {
        Ok(text) => text,
        Err(e) => return (Check::unavailable(NAME, e), Some(version)),
    };
    if !machines
        .lines()
        .any(|l| l.split_whitespace().next() == Some("microvm"))
    {
        return (
            Check::unavailable(
                NAME,
                format!("{} was built without the microvm machine", path.display()),
            ),
            Some(version),
        );
    }
    let accels = match output(&path, &[os("-accel"), os("help")]) {
        Ok(text) => text,
        Err(e) => return (Check::unavailable(NAME, e), Some(version)),
    };
    if !accels.lines().any(|l| l.trim() == "kvm") {
        return (
            Check::unavailable(
                NAME,
                format!("{} was built without KVM acceleration", path.display()),
            ),
            Some(version),
        );
    }
    (
        Check::ready(
            NAME,
            format!("{} ({first}) with microvm and KVM", path.display()),
        ),
        Some(version),
    )
}

fn qemu_img(program: &Path, qemu: Option<(u32, u32)>, rootfs: Option<(PathBuf, u64)>) -> Check {
    const NAME: &str = "qemu_img";
    let Some(path) = resolve(program) else {
        return Check::unavailable(
            NAME,
            format!("{} is not installed or not on PATH", program.display()),
        );
    };
    let text = match output(&path, &[os("--version")]) {
        Ok(text) => text,
        Err(e) => return Check::unavailable(NAME, e),
    };
    let first = text.lines().next().unwrap_or_default().trim().to_string();
    let Some(version) = first
        .strip_prefix("qemu-img version")
        .and_then(parse_version)
    else {
        return Check::unavailable(
            NAME,
            format!("{} did not report a qemu-img version", path.display()),
        );
    };
    if let Some(qemu) = qemu
        && qemu != version
    {
        return Check::unavailable(
            NAME,
            format!(
                "qemu-img {}.{} and QEMU {}.{} are from different releases: install both from the same QEMU release",
                version.0, version.1, qemu.0, qemu.1
            ),
        );
    }
    let Some((rootfs, size)) = rootfs else {
        return Check::ready(
            NAME,
            format!("{first}; the image was not checked because it is unavailable"),
        );
    };
    let info = match output(
        &path,
        &[
            os("info"),
            os("--output=json"),
            os("-U"),
            os("-f"),
            os("raw"),
            rootfs.as_os_str(),
        ],
    ) {
        Ok(info) => info,
        Err(e) => return Check::unavailable(NAME, format!("cannot read the root image: {e}")),
    };
    let info: serde_json::Value = serde_json::from_str(&info).unwrap_or_default();
    if info["format"] != "raw" || info["virtual-size"].as_u64() != Some(size) {
        return Check::unavailable(
            NAME,
            "qemu-img does not read the root image as a raw disk of the manifest's size",
        );
    }
    Check::ready(
        NAME,
        format!("{first}; reads the root image ({size} bytes, raw)"),
    )
}

fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64)
}

fn writable(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: c is a valid NUL-terminated path.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

fn storage(runtime: Option<&Path>, workspace_bytes: u64) -> Check {
    const NAME: &str = "storage";
    let Some(dir) = runtime else {
        return Check::unavailable(
            NAME,
            "not configured: set HOOT_SANDBOX_RUNTIME to a private directory for VM workspaces",
        );
    };
    let meta = match fs::metadata(dir) {
        Ok(m) if m.is_dir() => m,
        Ok(_) => return Check::unavailable(NAME, format!("{} is not a directory", dir.display())),
        Err(e) => return Check::unavailable(NAME, format!("cannot read {}: {e}", dir.display())),
    };
    // SAFETY: geteuid has no preconditions.
    let euid = unsafe { libc::geteuid() };
    if meta.uid() != euid {
        return Check::unavailable(
            NAME,
            format!(
                "{} belongs to uid {}, not to this service account (uid {euid})",
                dir.display(),
                meta.uid()
            ),
        );
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Check::unavailable(
            NAME,
            format!(
                "{} is open to other accounts (mode {:o}): make it private with chmod 700",
                dir.display(),
                meta.permissions().mode() & 0o777
            ),
        );
    }
    if !writable(dir) {
        return Check::unavailable(NAME, format!("{} is not writable", dir.display()));
    }
    let Ok(c) = CString::new(dir.as_os_str().as_bytes()) else {
        return Check::unavailable(NAME, "the runtime path contains a NUL byte");
    };
    // SAFETY: c is a valid path and vfs is written by statvfs before use.
    let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut vfs) } != 0 {
        return Check::unavailable(
            NAME,
            format!(
                "cannot read free space of {}: {}",
                dir.display(),
                io::Error::last_os_error()
            ),
        );
    }
    let free = (vfs.f_bavail as u64).saturating_mul(vfs.f_frsize as u64);
    let need = workspace_bytes.saturating_add(RUNTIME_OVERHEAD_BYTES);
    if free < need {
        return Check::unavailable(
            NAME,
            format!(
                "{} free in {}, one VM needs {} for its workspace and runtime files",
                gib(free),
                dir.display(),
                gib(need)
            ),
        );
    }
    Check::ready(
        NAME,
        format!(
            "{} free in {} (private), room for {} VM(s) of {}",
            gib(free),
            dir.display(),
            free / need,
            gib(need)
        ),
    )
}

fn confinement() -> Check {
    const NAME: &str = "confinement";
    // SAFETY: PR_GET_SECCOMP only reads this thread's seccomp mode.
    let seccomp = unsafe { libc::prctl(libc::PR_GET_SECCOMP, 0, 0, 0, 0) };
    if seccomp < 0 {
        return Check::unavailable(
            NAME,
            "the kernel has no seccomp support, so QEMU cannot run with a system call filter",
        );
    }
    // LANDLOCK_CREATE_RULESET_VERSION asks only for the ABI version.
    // SAFETY: a null attribute pointer with size 0 is the documented query.
    let landlock = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<u8>(),
            0usize,
            1u32,
        )
    };
    let minimum = super::confine::MIN_ABI;
    if landlock < libc::c_long::from(minimum) {
        return Check::unavailable(
            NAME,
            format!(
                "Landlock ABI {minimum} or newer is needed to keep each QEMU process away from Hoot's files, other guests and the network; this kernel has {}",
                landlock.max(0)
            ),
        );
    }
    Check::ready(
        NAME,
        format!("seccomp and Landlock ABI {landlock} available"),
    )
}

fn cgroups(root: &Path, self_cgroup: &Path) -> Check {
    const NAME: &str = "cgroups";
    if !root.join("cgroup.controllers").is_file() {
        return Check::unavailable(
            NAME,
            format!(
                "cgroup v2 is not mounted at {} (cgroup v1 or a hybrid layout): enable the unified hierarchy",
                root.display()
            ),
        );
    }
    let membership = fs::read_to_string(self_cgroup).unwrap_or_default();
    let Some(path) = membership.lines().find_map(|l| l.strip_prefix("0::")) else {
        return Check::unavailable(NAME, "this process is not in a cgroup v2 group");
    };
    let relative = Path::new(path.trim_start_matches('/'));
    if relative
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Check::unavailable(NAME, format!("unexpected cgroup path {path}"));
    }
    let own = root.join(relative);
    let available = fs::read_to_string(own.join("cgroup.controllers")).unwrap_or_default();
    let available: Vec<&str> = available.split_whitespace().collect();
    let missing: Vec<&str> = CONTROLLERS
        .into_iter()
        .filter(|c| !available.contains(c))
        .collect();
    if !missing.is_empty() {
        return Check::unavailable(
            NAME,
            format!(
                "the {} controller(s) are not available in this service's cgroup {path}: delegate them, for example with Delegate=cpu memory pids in the systemd unit",
                missing.join(", ")
            ),
        );
    }
    if !(writable(&own)
        && writable(&own.join("cgroup.subtree_control"))
        && writable(&own.join("cgroup.procs")))
    {
        return Check::unavailable(
            NAME,
            format!(
                "this service cannot create child cgroups in {path}: delegate the group to it, for example with Delegate=yes in the systemd unit"
            ),
        );
    }
    let io = if available.contains(&"io") {
        ", io"
    } else {
        "; io is not available, so disk bandwidth is not limited"
    };
    Check::ready(
        NAME,
        format!("cgroup v2 group {path} is delegated with cpu, memory, pids{io}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("hoot-sandbox-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&dir).unwrap();
            Dir(dir)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn settings(dir: &Path) -> Settings {
        let mut s = Settings::from_env(|_| None);
        s.kvm = dir.join("no-kvm");
        s.cgroup_root = dir.join("no-cgroup");
        s.self_cgroup = dir.join("no-self-cgroup");
        s.qemu = dir.join("no-qemu");
        s.qemu_img = dir.join("no-qemu-img");
        s
    }

    /// A built image with small artifacts. Returns the pinned digest.
    fn image_dir(dir: &Path, daemon: &str) -> String {
        let mut entries = serde_json::Map::new();
        for (key, name) in ARTIFACTS {
            let body = format!("{key} bytes");
            fs::write(dir.join(name), &body).unwrap();
            entries.insert(
                key.into(),
                serde_json::json!({"file": name, "sha256": hex(&Sha256::digest(body.as_bytes())), "size": body.len()}),
            );
        }
        let mut manifest = serde_json::json!({
            "schema": 1,
            "image": {"name": "hoot-guest", "version": "test", "debian_suite": "trixie", "debian_snapshot": "20261215T000000Z", "source_date_epoch": 0},
            "daemon": serde_json::from_str::<serde_json::Value>(daemon).unwrap(),
            "runtimes": {"python": "3.13.5-1", "node": "20.19.2"},
            "requirements": {"qemu_min": "8.2", "sandbox_uid": 1000},
        });
        for (key, value) in entries {
            manifest[key] = value;
        }
        manifest["kernel"]["version"] = "6.12.0-cloud-amd64".into();
        manifest["kernel"]["cmdline"] = "console=ttyS0".into();
        let raw = serde_json::to_vec(&manifest).unwrap();
        fs::write(dir.join("manifest.json"), &raw).unwrap();
        hex(&Sha256::digest(&raw))
    }

    const GUESTD: &str = r#"{"kind": "guestd", "version": "0.1.0", "sha256": "00"}"#;

    fn image_check(dir: &Path, digest: &str) -> Check {
        let mut s = settings(dir);
        s.image = Some(dir.join("manifest.json"));
        s.image_sha256 = Some(digest.into());
        image(&s).0
    }

    #[test]
    fn verified_image_is_ready() {
        let dir = Dir::new();
        let digest = image_dir(&dir.0, GUESTD);
        let check = image_check(&dir.0, &digest.to_uppercase());
        assert_eq!(check.status, Status::Ready, "{}", check.detail);
        assert!(
            check.detail.contains("hoot-guestd 0.1.0"),
            "{}",
            check.detail
        );
        assert!(check.detail.contains("python 3.13.5-1"), "{}", check.detail);
    }

    #[test]
    fn fixture_image_is_flagged() {
        let dir = Dir::new();
        let digest = image_dir(&dir.0, r#"{"kind": "fixture"}"#);
        let check = image_check(&dir.0, &digest);
        assert_eq!(check.status, Status::Warning);
        assert!(check.detail.contains("not for a pilot"));
    }

    #[test]
    fn tampered_artifact_disables_the_sandbox() {
        let dir = Dir::new();
        let digest = image_dir(&dir.0, GUESTD);
        fs::write(dir.0.join("rootfs.ext4"), "rootfs BYTES").unwrap();
        let check = image_check(&dir.0, &digest);
        assert_eq!(check.status, Status::Unavailable);
        assert!(
            check.detail.contains("rootfs artifact") && check.detail.contains("digest differs"),
            "{}",
            check.detail
        );
    }

    #[test]
    fn missing_truncated_or_linked_artifacts_disable_the_sandbox() {
        let dir = Dir::new();
        let digest = image_dir(&dir.0, GUESTD);
        fs::remove_file(dir.0.join("initrd.img")).unwrap();
        let check = image_check(&dir.0, &digest);
        assert!(
            check.status == Status::Unavailable
                && check.detail.contains("initrd artifact")
                && check.detail.contains("missing"),
            "{}",
            check.detail
        );

        fs::write(dir.0.join("initrd.img"), "initrd").unwrap();
        let check = image_check(&dir.0, &digest);
        assert!(check.detail.contains("partly copied"), "{}", check.detail);

        fs::remove_file(dir.0.join("initrd.img")).unwrap();
        fs::write(dir.0.join("real"), "initrd bytes").unwrap();
        symlink(dir.0.join("real"), dir.0.join("initrd.img")).unwrap();
        let check = image_check(&dir.0, &digest);
        assert!(
            check.detail.contains("not a regular file"),
            "{}",
            check.detail
        );
    }

    #[test]
    fn manifest_must_match_the_pinned_digest() {
        let dir = Dir::new();
        let digest = image_dir(&dir.0, GUESTD);
        let check = image_check(&dir.0, &"0".repeat(64));
        assert!(
            check
                .detail
                .contains("does not match HOOT_SANDBOX_IMAGE_SHA256"),
            "{}",
            check.detail
        );
        let check = image_check(&dir.0, "abc");
        assert!(check.detail.contains("64 hexadecimal digits"));

        // A manifest that points an artifact elsewhere is refused even when pinned.
        let path = dir.0.join("manifest.json");
        let text = fs::read_to_string(&path)
            .unwrap()
            .replace("\"vmlinuz\"", "\"../vmlinuz\"");
        fs::write(&path, &text).unwrap();
        let check = image_check(&dir.0, &hex(&Sha256::digest(text.as_bytes())));
        assert!(
            check.detail.contains("kernel must be the file vmlinuz"),
            "{}",
            check.detail
        );
        let _ = digest;
    }

    #[test]
    fn example_manifest_matches_this_schema() {
        let manifest: Manifest =
            serde_json::from_str(include_str!("../../images/guest/manifest.example.json")).unwrap();
        assert_eq!(manifest.schema, SCHEMA);
        for (key, name) in ARTIFACTS {
            assert_eq!(manifest.artifact(key).file, name);
        }
        assert_eq!(parse_version(&manifest.requirements.qemu_min), Some((8, 2)));
    }

    #[test]
    fn unconfigured_host_is_not_ready_and_says_why() {
        let dir = Dir::new();
        let report = check(&settings(&dir.0));
        assert!(!report.ready());
        let text = report.to_string();
        assert!(text.starts_with("Sandbox: unavailable."), "{text}");
        for needle in [
            "image: unavailable: not configured",
            "kvm: unavailable:",
            "is missing",
            "qemu: unavailable:",
            "storage: unavailable: not configured",
            "cgroups: unavailable: cgroup v2 is not mounted",
        ] {
            assert!(text.contains(needle), "{needle} not in {text}");
        }
    }

    #[test]
    fn kvm_reasons() {
        let dir = Dir::new();
        let check = kvm(&dir.0.join("kvm"));
        assert!(check.detail.contains("is missing"), "{}", check.detail);
        fs::write(dir.0.join("kvm"), "").unwrap();
        let check = kvm(&dir.0.join("kvm"));
        assert!(
            check.detail.contains("not a character device"),
            "{}",
            check.detail
        );
    }

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    const QEMU: &str = r#"case "$1" in
--version) echo "QEMU emulator version 8.2.2 (Debian 1:8.2.2+ds-0ubuntu1.20)";;
-machine) printf 'Supported machines are:\nmicrovm              microvm (i386)\npc                   Standard PC\n';;
-accel) printf 'Accelerators supported in QEMU binary:\ntcg\nkvm\n';;
esac"#;

    #[test]
    fn qemu_version_machine_and_accelerator() {
        let dir = Dir::new();
        let qemu_path = script(&dir.0, "qemu", QEMU);
        let (check, version) = qemu(&qemu_path, (8, 2));
        assert_eq!(check.status, Status::Ready, "{}", check.detail);
        assert_eq!(version, Some((8, 2)));
        let (check, _) = qemu(&qemu_path, (9, 0));
        assert!(
            check.detail.contains("older than the 9.0"),
            "{}",
            check.detail
        );

        let no_microvm = script(&dir.0, "qemu-pc", &QEMU.replace("microvm   ", "q35       "));
        assert!(
            qemu(&no_microvm, (8, 2))
                .0
                .detail
                .contains("without the microvm machine")
        );
        let no_kvm = script(&dir.0, "qemu-tcg", &QEMU.replace("\\nkvm", ""));
        assert!(
            qemu(&no_kvm, (8, 2))
                .0
                .detail
                .contains("without KVM acceleration")
        );
        assert!(
            qemu(&dir.0.join("absent"), (8, 2))
                .0
                .detail
                .contains("not installed")
        );
        let hung = script(&dir.0, "qemu-hung", "exec sleep 60");
        let started = Instant::now();
        assert!(qemu(&hung, (8, 2)).0.detail.contains("did not answer"));
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn qemu_img_must_match_qemu_and_read_the_image() {
        let dir = Dir::new();
        let img = script(
            &dir.0,
            "qemu-img",
            r#"case "$1" in
--version) echo "qemu-img version 8.2.2 (Debian 1:8.2.2+ds-0ubuntu1.20)";;
info) echo '{"format": "raw", "virtual-size": 4096}';;
esac"#,
        );
        assert_eq!(qemu_img(&img, Some((8, 2)), None).status, Status::Ready);
        let check = qemu_img(&img, Some((9, 1)), None);
        assert!(
            check.detail.contains("different releases"),
            "{}",
            check.detail
        );
        let rootfs = dir.0.join("rootfs.ext4");
        assert_eq!(
            qemu_img(&img, Some((8, 2)), Some((rootfs.clone(), 4096))).status,
            Status::Ready
        );
        let check = qemu_img(&img, Some((8, 2)), Some((rootfs, 8192)));
        assert!(check.detail.contains("manifest's size"), "{}", check.detail);
    }

    #[test]
    fn storage_must_be_private_with_room_for_a_vm() {
        let dir = Dir::new();
        assert!(storage(None, 1).detail.contains("HOOT_SANDBOX_RUNTIME"));
        fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o700)).unwrap();
        let check = storage(Some(&dir.0), 1 << 20);
        assert_eq!(check.status, Status::Ready, "{}", check.detail);
        let check = storage(Some(&dir.0), u64::MAX / 2);
        assert!(check.detail.contains("one VM needs"), "{}", check.detail);
        fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(
            storage(Some(&dir.0), 1)
                .detail
                .contains("open to other accounts")
        );
        assert!(
            storage(Some(&dir.0.join("absent")), 1)
                .detail
                .contains("cannot read")
        );
    }

    #[test]
    fn cgroups_need_v2_with_delegated_controllers() {
        let dir = Dir::new();
        let root = dir.0.join("cgroup");
        let own = root.join("system.slice/hoot.service");
        fs::create_dir_all(&own).unwrap();
        let membership = dir.0.join("self");
        assert!(cgroups(&root, &membership).detail.contains("not mounted"));

        fs::write(root.join("cgroup.controllers"), "cpu io memory pids").unwrap();
        assert!(
            cgroups(&root, &membership)
                .detail
                .contains("not in a cgroup v2 group")
        );

        fs::write(&membership, "0::/system.slice/hoot.service\n").unwrap();
        fs::write(own.join("cgroup.controllers"), "cpu pids").unwrap();
        fs::write(own.join("cgroup.subtree_control"), "").unwrap();
        fs::write(own.join("cgroup.procs"), "").unwrap();
        let check = cgroups(&root, &membership);
        assert!(
            check
                .detail
                .contains("the memory controller(s) are not available"),
            "{}",
            check.detail
        );

        fs::write(own.join("cgroup.controllers"), "cpu memory pids").unwrap();
        let check = cgroups(&root, &membership);
        assert_eq!(check.status, Status::Ready, "{}", check.detail);
        assert!(check.detail.contains("io is not available"));

        fs::write(&membership, "0::/../escape\n").unwrap();
        assert!(
            cgroups(&root, &membership)
                .detail
                .contains("unexpected cgroup path")
        );
    }

    #[test]
    fn report_is_ready_with_warnings_only() {
        let report = Report {
            checks: vec![
                Check::ready("kvm", "ok"),
                Check::warning("image", "fixture"),
            ],
        };
        assert!(report.ready());
        assert!(report.to_string().contains("  image: warning: fixture"));
    }
}
