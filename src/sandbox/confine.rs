//! Confinement for each QEMU process, applied between fork and exec.
//!
//! Every guest's QEMU runs as Hoot's service account, so the kernel's own
//! access checks cannot keep it from Hoot's files or from another guest.
//! Landlock does that instead: a QEMU process may read and execute only the
//! system directories it needs, read only its own guest image, use only
//! `/dev/kvm` and a few pseudo-devices, and write only inside its own runtime
//! directory. It can make no TCP connection, reach no abstract unix socket and
//! signal no process outside itself. It also gets `no_new_privs`, inherits no
//! descriptor beyond its standard streams and dumps no core.
//!
//! [`Confinement::prepare`] does the work that may allocate or fail in the
//! parent: it opens each allowed path and builds the Landlock ruleset.
//! [`Confinement::apply`] runs in the child and only makes system calls.
use std::{
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::OpenOptionsExt,
    },
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};

const LANDLOCK_CREATE_RULESET_VERSION: libc::c_uint = 1;
const LANDLOCK_RULE_PATH_BENEATH: libc::c_int = 1;

const EXECUTE: u64 = 1 << 0;
const WRITE_FILE: u64 = 1 << 1;
const READ_FILE: u64 = 1 << 2;
const READ_DIR: u64 = 1 << 3;
/// Every filesystem right of ABI 1.
const FS_V1: u64 = (1 << 13) - 1;
const REFER: u64 = 1 << 13;
const TRUNCATE: u64 = 1 << 14;
const IOCTL_DEV: u64 = 1 << 15;
/// The rights a rule may grant on a file rather than a directory.
const FILE_RIGHTS: u64 = EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE | IOCTL_DEV;
/// ABI 4: TCP bind and connect.
const NET_TCP: u64 = 0b11;
/// ABI 6: abstract unix sockets and signals aimed outside the domain.
const SCOPE: u64 = 0b11;
/// The newest ABI whose rights are listed above.
const KNOWN_ABI: libc::c_long = 7;
/// Landlock ABI 4 is the first that can also deny TCP. Older kernels would
/// leave a confined QEMU able to connect out, which the guest cannot reach
/// but a compromised QEMU could.
pub const MIN_ABI: u8 = 4;

#[repr(C)]
#[derive(Default)]
struct RulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
    scoped: u64,
}

#[repr(C, packed)]
struct PathBeneath {
    allowed_access: u64,
    parent_fd: i32,
}

/// What one QEMU process may reach.
#[derive(Clone, Debug, Default)]
pub struct Paths {
    /// Directories or files it may read and execute.
    pub read_exec: Vec<PathBuf>,
    /// Directories or files it may only read.
    pub read: Vec<PathBuf>,
    /// Device files it may read, write and control.
    pub devices: Vec<PathBuf>,
    /// The one directory it may change: its runtime directory.
    pub write: Vec<PathBuf>,
}

impl Paths {
    /// The system paths QEMU needs to start and the given guest files.
    /// Optional paths missing on this host are skipped. Nothing under `/etc`
    /// beyond the dynamic loader's cache is allowed, so service
    /// configuration and credentials stay out of reach.
    pub fn for_qemu(qemu: &Path, image: &[&Path], runtime: &Path, kvm: &Path) -> Self {
        let mut paths = Self {
            read_exec: vec![qemu.to_owned()],
            read: image.iter().map(|path| path.to_path_buf()).collect(),
            devices: vec![kvm.to_owned()],
            write: vec![runtime.to_owned()],
        };
        for system in ["/usr", "/lib", "/lib64", "/lib32", "/libx32"] {
            if Path::new(system).exists() {
                paths.read_exec.push(system.into());
            }
        }
        for read in [
            "/etc/ld.so.cache",
            "/etc/localtime",
            "/proc",
            "/sys/devices/system/cpu",
            "/sys/module/kvm",
            "/sys/module/kvm_intel",
            "/sys/module/kvm_amd",
        ] {
            if Path::new(read).exists() {
                paths.read.push(read.into());
            }
        }
        for device in ["/dev/null", "/dev/zero", "/dev/urandom", "/dev/random"] {
            paths.devices.push(device.into());
        }
        paths
    }
}

/// The kernel's Landlock ABI version, or 0 without Landlock.
pub fn landlock_abi() -> u8 {
    // SAFETY: the version query takes no attribute and creates nothing.
    let abi = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<RulesetAttr>(),
            0usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    };
    abi.clamp(0, KNOWN_ABI) as u8
}

/// A prepared Landlock ruleset. Holds one descriptor, closed on drop and
/// marked close-on-exec, so QEMU never inherits it.
#[derive(Debug)]
pub struct Confinement {
    ruleset: OwnedFd,
    abi: u8,
}

impl Confinement {
    /// Builds the ruleset in the parent. Fails when Landlock is missing or
    /// older than [`MIN_ABI`], or when a required path cannot be opened.
    pub fn prepare(paths: &Paths) -> Result<Self> {
        let abi = landlock_abi();
        ensure!(
            abi >= MIN_ABI,
            "Landlock ABI {MIN_ABI} or newer is required to confine QEMU, this kernel has {abi}"
        );
        let mut attr = RulesetAttr {
            handled_access_fs: FS_V1 | REFER | TRUNCATE,
            handled_access_net: NET_TCP,
            ..Default::default()
        };
        if abi >= 5 {
            attr.handled_access_fs |= IOCTL_DEV;
        }
        if abi >= 6 {
            attr.scoped = SCOPE;
        }
        // SAFETY: `attr` is valid for the size given, and an older kernel
        // accepts the longer structure while its unknown fields are zero.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &attr,
                size_of::<RulesetAttr>(),
                0u32,
            )
        } as libc::c_int;
        if fd < 0 {
            return Err(io::Error::last_os_error()).context("cannot create a Landlock ruleset");
        }
        // SAFETY: the kernel just returned this descriptor, close-on-exec.
        let ruleset = unsafe { OwnedFd::from_raw_fd(fd) };
        let handled = attr.handled_access_fs;
        let confinement = Self { ruleset, abi };
        let read = READ_FILE | READ_DIR;
        for path in &paths.read_exec {
            confinement.allow(path, (read | EXECUTE) & handled)?;
        }
        for path in &paths.read {
            confinement.allow(path, read & handled)?;
        }
        for path in &paths.devices {
            confinement.allow(path, (READ_FILE | WRITE_FILE | IOCTL_DEV) & handled)?;
        }
        for path in &paths.write {
            confinement.allow(path, handled)?;
        }
        Ok(confinement)
    }

    pub fn abi(&self) -> u8 {
        self.abi
    }

    fn allow(&self, path: &Path, mut access: u64) -> Result<()> {
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
            .open(path)
            .with_context(|| format!("cannot open {} for the QEMU confinement", path.display()))?;
        if !file.metadata()?.is_dir() {
            access &= FILE_RIGHTS;
        }
        let rule = PathBeneath {
            allowed_access: access,
            parent_fd: file.as_raw_fd(),
        };
        // SAFETY: both descriptors are open for the call and `rule` matches
        // the kernel's packed `struct landlock_path_beneath_attr`.
        let added = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                self.ruleset.as_raw_fd(),
                LANDLOCK_RULE_PATH_BENEATH,
                &rule,
                0u32,
            )
        };
        if added != 0 {
            let error = io::Error::last_os_error();
            bail!("cannot allow {} for QEMU: {error}", path.display());
        }
        Ok(())
    }

    /// The child's half, called between fork and exec. Only makes system
    /// calls: it allocates nothing and takes no lock.
    ///
    /// # Safety
    ///
    /// Call only in a freshly forked child, as `Command::pre_exec` does.
    pub unsafe fn apply(ruleset: libc::c_int) -> io::Result<()> {
        let core = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: each call changes only this process. close_range marks
        // every descriptor above the standard streams close-on-exec, which
        // keeps the ruleset usable until restrict_self and ensures QEMU
        // inherits nothing the parent leaked.
        unsafe {
            if libc::setrlimit(libc::RLIMIT_CORE, &core) != 0
                || libc::syscall(
                    libc::SYS_close_range,
                    3u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC,
                ) != 0
                || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                || libc::syscall(libc::SYS_landlock_restrict_self, ruleset, 0u32) != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    pub fn raw(&self) -> libc::c_int {
        self.ruleset.as_raw_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::process::CommandExt,
        process::{Command, Stdio},
    };

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("hoot-confine-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Runs `sh -c script` under a confinement that gives it `own` to write
    /// and `image` to read, and returns its standard output.
    fn confined(own: &Path, image: &Path, script: &str) -> String {
        confined_in("/bin/sh", own, image, script)
    }

    fn confined_in(shell: &str, own: &Path, image: &Path, script: &str) -> String {
        let program = shell;
        let shell = fs::canonicalize(shell).unwrap();
        let mut paths = Paths::for_qemu(&shell, &[image], own, Path::new("/dev/null"));
        paths.read_exec.push("/bin".into());
        let confinement = Confinement::prepare(&paths).unwrap();
        let raw = confinement.raw();
        let mut command = Command::new(program);
        command
            .args(["-c", script])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .current_dir(own)
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: apply only makes system calls.
        unsafe {
            command.pre_exec(move || Confinement::apply(raw));
        }
        let output = command.output().unwrap();
        drop(confinement);
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn landlock_available() -> bool {
        if landlock_abi() < MIN_ABI {
            eprintln!("skipped: this kernel has no Landlock ABI {MIN_ABI}");
            return false;
        }
        true
    }

    #[test]
    fn a_guest_reaches_only_its_own_runtime_and_image() {
        if !landlock_available() {
            return;
        }
        let (a, b, image, secrets) = (Dir::new(), Dir::new(), Dir::new(), Dir::new());
        fs::write(b.0.join("workspace.img"), b"other guest").unwrap();
        fs::write(image.0.join("rootfs.ext4"), b"image").unwrap();
        fs::write(secrets.0.join("hoot.env"), b"HOOT_ENCRYPTION_KEY=x").unwrap();
        let script = format!(
            "echo own > own.txt && cat own.txt; cat {image}/rootfs.ext4 && echo; \
             cat {other}/workspace.img || echo other-denied; \
             touch {other}/planted || echo plant-denied; \
             cat {secret}/hoot.env || echo secret-denied; \
             touch {image}/changed || echo image-readonly; \
             cat /etc/hostname > /dev/null 2>&1 || echo etc-denied",
            image = image.0.display(),
            other = b.0.display(),
            secret = secrets.0.display(),
        );
        let out = confined(&a.0, &image.0.join("rootfs.ext4"), &script);
        let lines: Vec<_> = out.lines().collect();
        assert_eq!(
            lines,
            [
                "own",
                "image",
                "other-denied",
                "plant-denied",
                "secret-denied",
                "image-readonly",
                "etc-denied"
            ]
        );
        assert!(!b.0.join("planted").exists());
    }

    #[test]
    fn a_guest_inherits_no_descriptors() {
        if !landlock_available() {
            return;
        }
        let (own, image) = (Dir::new(), Dir::new());
        fs::write(image.0.join("rootfs.ext4"), b"").unwrap();
        let secret = image.0.join("leaked");
        fs::write(&secret, b"secret").unwrap();
        let file = File::open(&secret).unwrap();
        let raw_file = file.as_raw_fd();
        let shell = fs::canonicalize("/bin/sh").unwrap();
        let mut paths = Paths::for_qemu(&shell, &[&image.0], &own.0, Path::new("/dev/null"));
        paths.read_exec.push("/bin".into());
        let confinement = Confinement::prepare(&paths).unwrap();
        let raw = confinement.raw();
        // Two single-digit targets (dash reads no more) that are neither the
        // ruleset nor the file, or the child would overwrite them.
        let mut free = (3..=9).rev().filter(|fd| ![raw, raw_file].contains(fd));
        let (first, second) = (free.next().unwrap(), free.next().unwrap());
        let script = format!("cat <&{first} || echo closed; cat <&{second} || echo closed");
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", &script])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .current_dir(&own.0)
            .stdin(Stdio::null());
        // SAFETY: only system calls. The child gets two descriptors that a
        // careless parent could leak: a plain duplicate and one opened
        // without close-on-exec. The confinement must close both.
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(raw_file, first) < 0 {
                    return Err(io::Error::last_os_error());
                }
                let path = b"/etc/hostname\0";
                let opened = libc::open(path.as_ptr().cast(), libc::O_RDONLY);
                if opened >= 0 && libc::dup2(opened, second) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Confinement::apply(raw)
            });
        }
        let output = command.output().unwrap();
        drop((confinement, file));
        let out = String::from_utf8_lossy(&output.stdout).into_owned();
        assert_eq!(
            out.lines().collect::<Vec<_>>(),
            ["closed", "closed"],
            "{:?} {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn a_guest_cannot_connect_out() {
        if !landlock_available() {
            return;
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (own, image) = (Dir::new(), Dir::new());
        fs::write(image.0.join("rootfs.ext4"), b"").unwrap();
        if !Path::new("/bin/bash").exists() {
            return;
        }
        // Bash's /dev/tcp makes a real connect(2). Unconfined it connects,
        // so a refusal below comes from the confinement.
        let control = Command::new("/bin/bash")
            .args([
                "-c",
                &format!("echo hi > /dev/tcp/127.0.0.1/{port} && echo connected"),
            ])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&control.stdout).trim(), "connected");
        let out = confined_in(
            "/bin/bash",
            &own.0,
            &image.0.join("rootfs.ext4"),
            &format!(
                "(echo hi > /dev/tcp/127.0.0.1/{port}) 2> /dev/null && echo connected || echo refused"
            ),
        );
        assert_eq!(out.trim(), "refused");
    }

    #[test]
    fn prepare_fails_on_a_missing_required_path() {
        if !landlock_available() {
            return;
        }
        let paths = Paths {
            read: vec!["/nonexistent/rootfs.ext4".into()],
            ..Default::default()
        };
        assert!(Confinement::prepare(&paths).is_err());
    }
}
