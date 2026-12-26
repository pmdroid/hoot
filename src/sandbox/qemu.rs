//! The fixed QEMU launch for one disposable microVM, the KVM preflight and
//! teardown.
//!
//! A guest gets direct kernel boot, a read-only root, its own writable workspace
//! disk, a virtio console written to a host file, one named virtio-serial
//! port for the guest daemon and no network card. The QMP socket stays on
//! the host: no guest device is connected to it. Every path QEMU sees lives
//! in one private runtime directory that teardown removes.
//!
//! There is no TCG fallback. [`require_kvm`] fails before launch when
//! `/dev/kvm` is missing or unusable, and production code can only ask for
//! [`Accel::Kvm`]. Tests may boot under TCG to check the plumbing, which says
//! nothing about KVM behavior or timing.
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
    },
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use tokio::process::{Child, Command};

use super::qmp::Qmp;

/// The name of the guest daemon's virtio-serial port, as the protocol crate
/// defines it.
pub const GUESTD_PORT: &str = hoot_sandbox_protocol::PORT_NAME;
/// Where Linux exposes KVM.
pub const KVM_DEVICE: &str = "/dev/kvm";

const KVM_GET_API_VERSION: libc::c_ulong = 0xAE00;
/// The only stable KVM API version Linux has shipped.
const KVM_API_VERSION: libc::c_int = 12;
/// How long QMP `quit` may take before the process is killed.
const QUIT_GRACE: Duration = Duration::from_secs(5);

/// How the guest runs. Production code can only choose KVM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accel {
    Kvm,
    /// Software emulation, for checking the launch and teardown plumbing on a
    /// machine without KVM. Never evidence of KVM behavior, isolation or speed.
    #[cfg(test)]
    TcgPlumbingOnly,
}

/// The immutable files a guest boots from.
#[derive(Clone, Debug)]
pub struct Image {
    pub kernel: PathBuf,
    pub root: PathBuf,
    /// An initial RAM disk, when the kernel needs one to find its root.
    pub initrd: Option<PathBuf>,
    /// The init program inside the root image, such as `/sbin/init`. Used
    /// only when the image brings no command line of its own.
    pub init: String,
    /// The image's own kernel command line, from its verified manifest.
    pub cmdline: Option<String>,
}

/// Per-guest resources.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub vcpus: u8,
    pub memory_mib: u32,
    pub workspace_bytes: u64,
}

impl Default for Limits {
    /// 2 vCPUs, 2 GiB of memory and an 8 GiB workspace.
    fn default() -> Self {
        Self {
            vcpus: 2,
            memory_mib: 2048,
            workspace_bytes: 8 << 30,
        }
    }
}

impl Limits {
    fn check(&self) -> Result<()> {
        ensure!((1..=16).contains(&self.vcpus), "vCPUs must be 1 to 16");
        ensure!(
            (128..=65536).contains(&self.memory_mib),
            "guest memory must be 128 MiB to 64 GiB"
        );
        ensure!(
            ((1 << 20)..=(1 << 40)).contains(&self.workspace_bytes),
            "the workspace must be 1 MiB to 1 TiB"
        );
        Ok(())
    }
}

/// Fails unless `device` is a KVM device this process can open read-write
/// and that speaks the stable KVM API. Call it before every launch: there is
/// no fallback to software emulation.
pub fn require_kvm(device: &Path) -> Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_CLOEXEC)
        .open(device)
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => anyhow::anyhow!(
                "{} is missing: this host has no KVM, so sandboxes cannot start",
                device.display()
            ),
            io::ErrorKind::PermissionDenied => anyhow::anyhow!(
                "{} exists but this account cannot open it read-write; add the service account to the kvm group or allow the device in its service unit",
                device.display()
            ),
            _ => anyhow::anyhow!("cannot open {}: {error}", device.display()),
        })?;
    // The file stays open for the duration of the call.
    let version = unsafe { libc::ioctl(file.as_raw_fd(), KVM_GET_API_VERSION as _, 0) };
    ensure!(
        version == KVM_API_VERSION,
        "{} answered KVM API version {version}, expected {KVM_API_VERSION}",
        device.display()
    );
    Ok(())
}

/// QEMU splits option values on commas and reads paths as text, so refuse
/// anything that would need quoting.
fn option_path(path: &Path) -> Result<&str> {
    let text = path
        .to_str()
        .with_context(|| format!("{} is not valid UTF-8", path.display()))?;
    ensure!(path.is_absolute(), "{text} is not an absolute path");
    ensure!(
        !text.chars().any(|c| c == ',' || c == '=' || c.is_control()),
        "{text} contains a character QEMU options cannot carry"
    );
    Ok(text)
}

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The guest's workspace disk in its runtime directory.
pub(super) const WORKSPACE: &str = "workspace.img";

/// One guest's private directory: the workspace disk, the console log, the
/// QMP and guest daemon sockets and QEMU's own error output. Only the
/// service account can enter it.
#[derive(Debug)]
pub struct Runtime {
    dir: PathBuf,
    saved: bool,
}

impl Runtime {
    /// Creates `base/id` with mode 0700 and an empty, sparse workspace disk.
    /// `base` must already exist, belong to this account and be private.
    pub fn create(base: &Path, id: &str, workspace_bytes: u64) -> Result<Self> {
        Self::with_disk(base, id, workspace_bytes, None)
    }

    pub(super) fn with_disk(
        base: &Path,
        id: &str,
        workspace_bytes: u64,
        saved: Option<&Path>,
    ) -> Result<Self> {
        ensure!(valid_id(id), "invalid sandbox runtime id");
        option_path(base)?;
        let meta = fs::symlink_metadata(base)
            .with_context(|| format!("sandbox runtime base {} is missing", base.display()))?;
        ensure!(meta.is_dir(), "{} is not a directory", base.display());
        ensure!(
            meta.uid() == unsafe { libc::geteuid() },
            "{} belongs to another account",
            base.display()
        );
        ensure!(
            meta.mode() & 0o077 == 0,
            "{} must not be readable or writable by other accounts",
            base.display()
        );
        let dir = base.join(id);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .with_context(|| format!("cannot create {}", dir.display()))?;
        let runtime = Self {
            dir,
            saved: saved.is_some(),
        };
        if let Some(path) = saved {
            fs::hard_link(path, runtime.workspace())?;
            return Ok(runtime);
        }
        let disk = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(runtime.workspace())?;
        disk.set_len(workspace_bytes)?;
        Ok(runtime)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
    pub fn workspace(&self) -> PathBuf {
        self.dir.join(WORKSPACE)
    }
    pub fn console(&self) -> PathBuf {
        self.dir.join("console.log")
    }
    pub fn qmp(&self) -> PathBuf {
        self.dir.join("qmp.sock")
    }
    pub fn preview(&self) -> PathBuf {
        self.dir.join("preview.sock")
    }
    pub fn outbound(&self) -> PathBuf {
        self.dir.join("outbound.sock")
    }
    pub fn guestd(&self) -> PathBuf {
        self.dir.join("guestd.sock")
    }
    fn stderr(&self) -> PathBuf {
        self.dir.join("qemu.log")
    }

    /// Removes the directory and everything in it, and checks that it is gone.
    pub fn remove(mut self) -> Result<()> {
        let dir = std::mem::take(&mut self.dir);
        match fs::remove_dir_all(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("cannot remove the sandbox runtime"),
        }
        ensure!(
            fs::symlink_metadata(&dir).is_err(),
            "{} still exists after teardown",
            dir.display()
        );
        Ok(())
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if !self.dir.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// Everything needed to start one guest.
#[derive(Clone, Debug)]
pub struct Launch {
    pub qemu: PathBuf,
    pub image: Image,
    pub limits: Limits,
    /// Extra `hoot.` kernel parameters for the guest, such as `hoot.mode=x`.
    pub guest_params: Vec<(String, String)>,
    /// A verified runtime disk from [`super::toolset`], attached read-only.
    /// It lives in the host cache, outside the runtime directory, and the
    /// guest cannot write it.
    pub runtimes: Option<PathBuf>,
    pub outbound: bool,
}

impl Launch {
    fn kernel_cmdline(&self) -> Result<String> {
        let mut line = match &self.image.cmdline {
            Some(line) => {
                ensure!(
                    !line.is_empty()
                        && line.len() <= 1024
                        && line.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
                        && !line.split(' ').any(|word| word.starts_with("hoot.")),
                    "invalid image command line"
                );
                line.clone()
            }
            None => {
                ensure!(
                    self.image.init.starts_with('/')
                        && self
                            .image
                            .init
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b)),
                    "invalid guest init path"
                );
                format!(
                    "console=hvc0 root=/dev/vda ro rootfstype=ext4 init={} panic=-1 quiet",
                    self.image.init
                )
            }
        };
        for (key, value) in &self.guest_params {
            let plain = |s: &str| {
                !s.is_empty()
                    && s.len() <= 64
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            };
            ensure!(plain(key) && plain(value), "invalid guest parameter");
            line.push_str(&format!(" hoot.{key}={value}"));
        }
        Ok(line)
    }

    /// The complete QEMU argument list. Nothing else is ever passed.
    pub fn args(&self, accel: Accel, runtime: &Runtime) -> Result<Vec<OsString>> {
        self.limits.check()?;
        let kernel = option_path(&self.image.kernel)?;
        let root = option_path(&self.image.root)?;
        let workspace = runtime.workspace();
        let console = runtime.console();
        let qmp = runtime.qmp();
        let guestd = runtime.guestd();
        let (machine, cpu) = match accel {
            Accel::Kvm => (
                "microvm,accel=kvm,pit=off,pic=off,isa-serial=off,rtc=on",
                "host",
            ),
            // Without KVM's clock the guest cannot calibrate its TSC, so the
            // emulated PIT stays on.
            #[cfg(test)]
            Accel::TcgPlumbingOnly => (
                "microvm,accel=tcg,pit=on,pic=off,isa-serial=off,rtc=on",
                "max",
            ),
        };
        let args: Vec<String> = vec![
            "-machine".into(),
            machine.into(),
            "-cpu".into(),
            cpu.into(),
            "-bios".into(),
            "qboot.rom".into(),
            "-smp".into(),
            self.limits.vcpus.to_string(),
            "-m".into(),
            format!("{}M", self.limits.memory_mib),
            "-nodefaults".into(),
            "-no-user-config".into(),
            "-display".into(),
            "none".into(),
            "-no-reboot".into(),
            "-nic".into(),
            "none".into(),
            "-kernel".into(),
            kernel.into(),
            "-append".into(),
            self.kernel_cmdline()?,
            "-drive".into(),
            format!("id=root,file={root},format=raw,if=none,readonly=on"),
            "-device".into(),
            "virtio-blk-device,drive=root".into(),
            "-drive".into(),
            format!(
                "id=workspace,file={},format=raw,if=none,discard=unmap",
                option_path(&workspace)?
            ),
            "-device".into(),
            "virtio-blk-device,drive=workspace".into(),
            "-device".into(),
            format!(
                "virtio-serial-device,max_ports={}",
                if self.outbound { 4 } else { 3 }
            ),
            "-chardev".into(),
            format!("file,id=console,path={}", option_path(&console)?),
            "-device".into(),
            "virtconsole,chardev=console".into(),
            "-chardev".into(),
            format!(
                "socket,id=guestd,path={},server=on,wait=off",
                option_path(&guestd)?
            ),
            "-device".into(),
            format!("virtserialport,chardev=guestd,name={GUESTD_PORT}"),
            "-chardev".into(),
            format!(
                "socket,id=preview,path={},server=on,wait=off",
                option_path(&runtime.preview())?
            ),
            "-device".into(),
            format!(
                "virtserialport,chardev=preview,name={}",
                hoot_sandbox_protocol::preview::PORT
            ),
            "-qmp".into(),
            format!("unix:{},server=on,wait=off", option_path(&qmp)?),
            "-sandbox".into(),
            "on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny".into(),
        ];
        let mut args = args;
        if self.outbound {
            args.extend([
                "-chardev".into(),
                format!(
                    "socket,id=outbound,path={},server=on,wait=off",
                    option_path(&runtime.outbound())?
                ),
                "-device".into(),
                format!(
                    "virtserialport,chardev=outbound,name={}",
                    hoot_sandbox_protocol::outbound::PORT
                ),
            ]);
        }
        if runtime.saved {
            // Pin the file driver and forbid a backing chain. Only this
            // VM's private link is in the QEMU process's Landlock rules.
            let drive = args
                .iter()
                .position(|a| a.starts_with("id=workspace,"))
                .unwrap();
            args[drive - 1] = "-blockdev".into();
            args[drive] = serde_json::json!({
                "driver":"qcow2", "node-name":"workspace", "backing":null,
                "discard":"unmap", "file":{"driver":"file","filename":option_path(&workspace)?}
            })
            .to_string();
        }
        if let Some(runtimes) = &self.runtimes {
            let at = args
                .iter()
                .position(|a| a == "virtio-blk-device,drive=workspace")
                .expect("workspace device")
                + 1;
            args.splice(
                at..at,
                [
                    "-drive".to_owned(),
                    format!(
                        "id=runtimes,file={},format=raw,if=none,readonly=on",
                        option_path(runtimes)?
                    ),
                    "-device".to_owned(),
                    "virtio-blk-device,drive=runtimes".to_owned(),
                ],
            );
        }
        if let Some(initrd) = &self.image.initrd {
            let at = args
                .iter()
                .position(|a| a == "-append")
                .expect("kernel arguments");
            args.splice(
                at..at,
                ["-initrd".to_owned(), option_path(initrd)?.to_owned()],
            );
        }
        Ok(args.into_iter().map(OsString::from).collect())
    }

    /// Starts the guest with an empty environment, no inherited standard
    /// streams and QEMU's errors written into the runtime directory.
    pub fn spawn(&self, accel: Accel, runtime: Runtime) -> Result<Vm> {
        self.spawn_with(accel, runtime, None)
    }

    /// Like [`Launch::spawn`], with QEMU placed in a cgroup and confined
    /// before it executes. See [`ChildSetup`].
    pub fn spawn_with(
        &self,
        accel: Accel,
        runtime: Runtime,
        setup: Option<ChildSetup>,
    ) -> Result<Vm> {
        if accel == Accel::Kvm {
            require_kvm(Path::new(KVM_DEVICE))?;
        }
        option_path(&self.qemu)?;
        let stderr = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(runtime.stderr())?;
        let mut command = Command::new(&self.qemu);
        command
            .args(self.args(accel, &runtime)?)
            .env_clear()
            .current_dir(runtime.dir())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr)
            .process_group(0)
            .kill_on_drop(true);
        if let Some(setup) = setup {
            // SAFETY: both steps only make system calls on descriptors the
            // parent keeps open until spawn returns.
            unsafe {
                command.pre_exec(move || {
                    if setup.cgroup_procs >= 0 {
                        super::cgroup::Group::join(setup.cgroup_procs)?;
                    }
                    super::confine::Confinement::apply(setup.landlock)
                });
            }
        }
        let child = command.spawn().context("cannot start QEMU")?;
        let pid = child.id().context("QEMU exited at once")?;
        Ok(Vm {
            child,
            pid,
            runtime: Some(runtime),
            started: Instant::now(),
        })
    }
}

/// What a child does between fork and exec, by descriptor: join the guest's
/// cgroup, then confine itself. The cgroup comes first because the
/// confinement no longer allows writing to the cgroup file system.
#[derive(Clone, Copy, Debug)]
pub struct ChildSetup {
    /// `cgroup.procs` of the guest's group, or -1 for none.
    pub cgroup_procs: libc::c_int,
    /// The prepared Landlock ruleset.
    pub landlock: libc::c_int,
}

/// How a guest stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// QEMU exited by itself, such as after the guest powered off.
    Exited,
    /// The guest did not stop in time and QMP `quit` ended QEMU.
    Quit,
    /// QEMU did not answer or exit and was killed.
    Killed,
}

/// A running guest. Dropping it kills QEMU and removes the runtime directory.
#[derive(Debug)]
pub struct Vm {
    child: Child,
    pid: u32,
    runtime: Option<Runtime>,
    started: Instant,
}

impl Vm {
    pub fn pid(&self) -> u32 {
        self.pid
    }
    pub fn started(&self) -> Instant {
        self.started
    }
    pub fn runtime(&self) -> &Runtime {
        self.runtime.as_ref().expect("runtime present until stop")
    }

    /// QEMU's peak resident memory so far, from `/proc`.
    pub fn peak_memory_kib(&self) -> Option<u64> {
        let status = fs::read_to_string(format!("/proc/{}/status", self.pid)).ok()?;
        status
            .lines()
            .find_map(|line| line.strip_prefix("VmHWM:"))?
            .trim()
            .strip_suffix("kB")?
            .trim()
            .parse()
            .ok()
    }

    /// Waits up to `grace` for QEMU to exit on its own, then asks it to quit
    /// over QMP, then kills it. Always removes the runtime directory.
    pub async fn stop(mut self, grace: Duration) -> Result<Stop> {
        let stop = if self.exited_within(grace).await? {
            Stop::Exited
        } else if self.quit().await && self.exited_within(QUIT_GRACE).await? {
            Stop::Quit
        } else {
            self.child.start_kill()?;
            self.child.wait().await?;
            Stop::Killed
        };
        self.runtime
            .take()
            .expect("runtime present until stop")
            .remove()?;
        Ok(stop)
    }

    /// Whether QEMU has already exited, without waiting.
    pub fn has_exited(&mut self) -> Result<bool> {
        Ok(self.child.try_wait()?.is_some())
    }

    async fn exited_within(&mut self, limit: Duration) -> Result<bool> {
        match tokio::time::timeout(limit, self.child.wait()).await {
            Ok(status) => {
                status?;
                Ok(true)
            }
            Err(_) => Ok(false),
        }
    }

    async fn quit(&self) -> bool {
        let Some(runtime) = self.runtime.as_ref() else {
            return false;
        };
        let attempt = async {
            let mut qmp = Qmp::connect(&runtime.qmp()).await?;
            qmp.quit().await
        };
        tokio::time::timeout(QUIT_GRACE, attempt)
            .await
            .is_ok_and(|result| result.is_ok())
    }
}

/// Reads QEMU's own error output for a report. Bounded and lossy.
pub fn qemu_errors(runtime: &Runtime) -> String {
    let text = fs::read(runtime.stderr()).unwrap_or_default();
    let tail = &text[text.len().saturating_sub(4096)..];
    String::from_utf8_lossy(tail).into_owned()
}

/// Fails unless the base directory for runtimes exists and is private,
/// creating it with mode 0700 when missing.
pub fn prepare_base(base: &Path) -> Result<()> {
    match fs::symlink_metadata(base) {
        Ok(meta) => {
            if !meta.is_dir() {
                bail!("{} is not a directory", base.display());
            }
            if meta.mode() & 0o077 != 0 {
                fs::set_permissions(base, fs::Permissions::from_mode(0o700))?;
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(base)?),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch() -> Launch {
        Launch {
            qemu: "/usr/bin/qemu-system-x86_64".into(),
            image: Image {
                kernel: "/var/lib/hoot/sandbox/vmlinuz".into(),
                root: "/var/lib/hoot/sandbox/root.img".into(),
                initrd: None,
                init: "/sbin/init".into(),
                cmdline: None,
            },
            limits: Limits::default(),
            guest_params: vec![],
            runtimes: None,
            outbound: false,
        }
    }

    #[test]
    fn https_only_adds_a_private_port_to_an_offline_vm() {
        let mut launch = launch();
        let dir = base();
        let runtime = Runtime::create(&dir.0, "vm-https", 1 << 20).unwrap();
        let args = |launch: &Launch| {
            launch
                .args(Accel::Kvm, &runtime)
                .unwrap()
                .into_iter()
                .map(|s| s.into_string().unwrap())
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert!(!args(&launch).contains("outbound"));
        launch.outbound = true;
        let line = args(&launch);
        assert!(line.contains("-nic none") && line.contains("outbound.sock"));
        assert!(line.contains("max_ports=4"));
        assert!(line.contains(hoot_sandbox_protocol::outbound::PORT));
        assert!(line.contains(hoot_sandbox_protocol::preview::PORT));
        runtime.remove().unwrap();
    }

    #[test]
    fn a_runtime_disk_is_attached_read_only_after_the_workspace() {
        let mut launch = launch();
        let dir = base();
        let runtime = Runtime::create(&dir.0, "vm-disk", 1 << 20).unwrap();
        let plain: Vec<String> = launch
            .args(Accel::Kvm, &runtime)
            .unwrap()
            .into_iter()
            .map(|a| a.into_string().unwrap())
            .collect();
        assert!(!plain.iter().any(|a| a.contains("drive=runtimes")));

        launch.runtimes = Some("/var/lib/hoot/sandbox-cache/blobs/sha256/ab".into());
        let args: Vec<String> = launch
            .args(Accel::Kvm, &runtime)
            .unwrap()
            .into_iter()
            .map(|a| a.into_string().unwrap())
            .collect();
        let at = args
            .iter()
            .position(|a| a == "virtio-blk-device,drive=workspace")
            .unwrap();
        assert_eq!(
            args[at + 1..at + 5],
            [
                "-drive",
                "id=runtimes,file=/var/lib/hoot/sandbox-cache/blobs/sha256/ab,format=raw,if=none,readonly=on",
                "-device",
                "virtio-blk-device,drive=runtimes",
            ]
        );
        launch.runtimes = Some("/srv/a,readonly=off/x".into());
        assert!(launch.args(Accel::Kvm, &runtime).is_err());
        launch.runtimes = Some("relative.ext4".into());
        assert!(launch.args(Accel::Kvm, &runtime).is_err());
    }

    fn base() -> tempfile_dir::Dir {
        tempfile_dir::Dir::new()
    }

    mod tempfile_dir {
        use super::*;
        pub struct Dir(pub PathBuf);
        impl Dir {
            pub fn new() -> Self {
                let path = std::env::temp_dir().join(format!("hoot-qemu-{}", uuid::Uuid::new_v4()));
                fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
                Self(path)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }

    fn joined(args: &[OsString]) -> String {
        args.iter()
            .map(|a| a.to_str().unwrap())
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn kvm_launch_is_fixed_offline_and_private() {
        let base = base();
        let runtime = Runtime::create(&base.0, "vm-1", 1 << 20).unwrap();
        let args = launch().args(Accel::Kvm, &runtime).unwrap();
        let line = joined(&args);
        assert!(line.contains("-machine microvm,accel=kvm,pit=off,pic=off,isa-serial=off"));
        assert!(!line.contains("tcg"));
        assert!(line.contains("-cpu host"));
        assert!(line.contains("-bios qboot.rom"));
        assert!(line.contains("-nic none"));
        assert!(line.contains("-nodefaults"));
        assert!(line.contains("-no-user-config"));
        assert!(
            line.contains("file=/var/lib/hoot/sandbox/root.img,format=raw,if=none,readonly=on")
        );
        assert!(line.contains(
            "-sandbox on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny"
        ));
        // Two virtio-mmio disks, one console and two named ports; nothing else.
        let devices: Vec<_> = args
            .windows(2)
            .filter(|w| w[0] == "-device")
            .map(|w| w[1].to_str().unwrap().split(',').next().unwrap().to_owned())
            .collect();
        assert_eq!(
            devices,
            [
                "virtio-blk-device",
                "virtio-blk-device",
                "virtio-serial-device",
                "virtconsole",
                "virtserialport",
                "virtserialport"
            ]
        );
        for flag in [
            "-netdev",
            "-fsdev",
            "-virtfs",
            "-object",
            "-monitor",
            "-serial",
            "-loadvm",
            "-incoming",
        ] {
            assert!(
                !args.iter().any(|a| a == flag),
                "{flag} must never be passed"
            );
        }
        // Every socket and writable file is inside the private runtime.
        let dir = runtime.dir().to_str().unwrap();
        for socket in [
            "qmp.sock",
            "guestd.sock",
            "preview.sock",
            "console.log",
            "workspace.img",
        ] {
            assert!(line.contains(&format!("{dir}/{socket}")));
        }
        assert!(line.contains(&format!("unix:{dir}/qmp.sock,server=on,wait=off")));
        assert!(line.contains(&format!("name={GUESTD_PORT}")));
        assert!(line.contains("root=/dev/vda ro rootfstype=ext4 init=/sbin/init panic=-1"));
        runtime.remove().unwrap();
    }

    #[test]
    fn launch_rejects_values_qemu_would_reparse() {
        let base = base();
        let runtime = Runtime::create(&base.0, "vm-2", 1 << 20).unwrap();
        let mut bad = launch();
        bad.image.root = "/srv/a,readonly=off/root.img".into();
        assert!(bad.args(Accel::Kvm, &runtime).is_err());
        let mut bad = launch();
        bad.image.kernel = "relative/vmlinuz".into();
        assert!(bad.args(Accel::Kvm, &runtime).is_err());
        let mut bad = launch();
        bad.guest_params = vec![("mode".into(), "x init=/bin/sh".into())];
        assert!(bad.args(Accel::Kvm, &runtime).is_err());
        let mut bad = launch();
        bad.image.init = "/sbin/init rw".into();
        assert!(bad.args(Accel::Kvm, &runtime).is_err());
        let mut bad = launch();
        bad.limits.vcpus = 0;
        assert!(bad.args(Accel::Kvm, &runtime).is_err());
        let mut ok = launch();
        ok.guest_params = vec![("smoke".into(), "hang".into())];
        assert!(joined(&ok.args(Accel::Kvm, &runtime).unwrap()).contains(" hoot.smoke=hang"));
    }

    #[test]
    fn an_image_brings_its_initrd_and_command_line() {
        let base = base();
        let runtime = Runtime::create(&base.0, "vm-7", 1 << 20).unwrap();
        let mut image = launch();
        image.image.initrd = Some("/var/lib/hoot/sandbox/initrd.img".into());
        image.image.cmdline = Some("console=hvc0 root=UUID=6f1d3b52 rootfstype=ext4 ro init=/usr/lib/hoot/init panic=-1 quiet".into());
        image.guest_params = vec![("mode".into(), "daemon".into())];
        let args = image.args(Accel::Kvm, &runtime).unwrap();
        let line = joined(&args);
        assert!(line.contains(
            "-initrd /var/lib/hoot/sandbox/initrd.img -append console=hvc0 root=UUID=6f1d3b52"
        ));
        assert!(line.contains("init=/usr/lib/hoot/init panic=-1 quiet hoot.mode=daemon"));
        // The image may not set Hoot's own parameters or carry control text.
        for bad in [
            "console=hvc0 hoot.mode=smoke",
            "console=hvc0\ninit=/bin/sh",
            "",
        ] {
            image.image.cmdline = Some(bad.into());
            assert!(image.args(Accel::Kvm, &runtime).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn saved_disk_uses_only_the_private_link_with_no_backing_chain() {
        let dir = base();
        let path = dir.0.join("saved.qcow2");
        fs::write(&path, b"disk").unwrap();
        let runtime = Runtime::with_disk(&dir.0, "vm-saved", 0, Some(&path)).unwrap();
        let args = launch().args(Accel::Kvm, &runtime).unwrap();
        let disk = args.windows(2).find(|a| a[0] == "-blockdev").unwrap();
        let disk: serde_json::Value = serde_json::from_str(disk[1].to_str().unwrap()).unwrap();
        assert_eq!(disk["driver"], "qcow2");
        assert_eq!(disk.get("backing"), Some(&serde_json::Value::Null));
        assert_eq!(
            disk["file"]["filename"],
            runtime.workspace().to_str().unwrap()
        );
        assert!(!joined(&args).contains("saved.qcow2"));
        assert!(joined(&args).contains("readonly=on"));
        runtime.remove().unwrap();
        assert_eq!(fs::read(path).unwrap(), b"disk");
    }

    #[test]
    fn runtime_is_private_and_removed_completely() {
        let base = base();
        assert!(Runtime::create(&base.0, "../escape", 1 << 20).is_err());
        let runtime = Runtime::create(&base.0, "vm-3", 4 << 20).unwrap();
        let meta = fs::metadata(runtime.dir()).unwrap();
        assert_eq!(meta.mode() & 0o777, 0o700);
        let disk = fs::metadata(runtime.workspace()).unwrap();
        assert_eq!(disk.len(), 4 << 20);
        assert_eq!(disk.mode() & 0o777, 0o600);
        // An existing directory is never reused.
        assert!(Runtime::create(&base.0, "vm-3", 1 << 20).is_err());
        fs::write(runtime.dir().join("leftover.sock"), b"").unwrap();
        let dir = runtime.dir().to_owned();
        runtime.remove().unwrap();
        assert!(!dir.exists());
        // Dropping an unremoved runtime cleans up too.
        let dropped = Runtime::create(&base.0, "vm-4", 1 << 20).unwrap();
        let dir = dropped.dir().to_owned();
        drop(dropped);
        assert!(!dir.exists());
    }

    #[test]
    fn runtime_base_must_be_private() {
        let base = base();
        fs::set_permissions(&base.0, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Runtime::create(&base.0, "vm-5", 1 << 20).is_err());
        prepare_base(&base.0).unwrap();
        assert!(Runtime::create(&base.0, "vm-5", 1 << 20).is_ok());
    }

    #[test]
    fn missing_kvm_stops_launch_without_fallback() {
        let error = require_kvm(Path::new("/nonexistent/kvm")).unwrap_err();
        assert!(error.to_string().contains("no KVM"), "{error}");
        // Any non-KVM device fails the API check rather than being trusted.
        let error = require_kvm(Path::new("/dev/null")).unwrap_err();
        assert!(error.to_string().contains("API version"), "{error}");
    }

    #[tokio::test]
    async fn kvm_spawn_checks_the_device_before_starting_qemu() {
        if Path::new(KVM_DEVICE).exists() {
            return;
        }
        let base = base();
        let runtime = Runtime::create(&base.0, "vm-6", 1 << 20).unwrap();
        let dir = runtime.dir().to_owned();
        let mut launch = launch();
        // QEMU must not even be looked for.
        launch.qemu = "/nonexistent/qemu".into();
        let error = launch.spawn(Accel::Kvm, runtime).unwrap_err();
        assert!(error.to_string().contains("no KVM"), "{error}");
        assert!(!dir.exists());
    }
}
