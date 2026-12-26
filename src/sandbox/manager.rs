//! Supervises the QEMU process behind each sandbox guest.
//!
//! The manager reserves host capacity before it spawns anything, places each
//! QEMU in its own cgroup with CPU, memory and task limits, confines it with
//! Landlock to its own image and runtime directory, waits a bounded time for
//! the guest daemon's handshake and tears the guest down within a bound. A
//! failed boot, an exhausted host or a hung guest releases the reservation
//! and deletes only the guest's own runtime directory and cgroup.
//!
//! A saved disk is linked into just this guest's runtime. Teardown drops
//! that link along with every other disposable file.
use std::{
    ffi::OsString,
    fmt,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use hoot_sandbox_protocol::{
    JobId,
    client::{ClientConfig, GuestClient},
};
use tokio::net::UnixStream;

use super::{
    cgroup::{self, Group, GroupLimits, Tree},
    confine::{Confinement, Paths},
    qemu::{self, Accel, ChildSetup, Image, Launch, Limits, Runtime, Stop, Vm},
};

/// Disposable files beside each workspace: console log, sockets, QEMU's log.
pub const RUNTIME_OVERHEAD_BYTES: u64 = 512 << 20;
/// How long a guest has from QEMU's start to the daemon's handshake.
pub const DEFAULT_BOOT_TIMEOUT: Duration = Duration::from_secs(30);

/// How much the whole host gives to sandboxes at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capacity {
    pub max_vms: usize,
    /// Guest memory plus QEMU's own, summed over running guests.
    pub memory_mib: u64,
    /// Workspace disks plus runtime overhead, summed over running guests.
    pub storage_bytes: u64,
}

impl Capacity {
    /// Room for `vms` guests of the given size.
    pub fn for_vms(vms: usize, limits: &Limits) -> Self {
        Self {
            max_vms: vms,
            memory_mib: vms as u64 * (u64::from(limits.memory_mib) + cgroup::QEMU_OVERHEAD_MIB),
            storage_bytes: vms as u64 * (limits.workspace_bytes + RUNTIME_OVERHEAD_BYTES),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub qemu: PathBuf,
    pub image: Image,
    /// The private base directory for runtime directories.
    pub runtime: PathBuf,
    pub limits: Limits,
    pub capacity: Capacity,
    pub boot_timeout: Duration,
    pub kvm: PathBuf,
    /// More paths QEMU may read and execute, for hosts that keep its
    /// libraries or firmware outside the system directories.
    pub extra_read_exec: Vec<PathBuf>,
}

fn number<T: std::str::FromStr>(
    get: &impl Fn(&str) -> Option<OsString>,
    name: &str,
    default: T,
) -> Result<T, String> {
    match get(name).filter(|value| !value.is_empty()) {
        None => Ok(default),
        Some(value) => value
            .to_str()
            .and_then(|text| text.parse().ok())
            .ok_or_else(|| format!("{name} must be a whole number")),
    }
}

impl Config {
    /// The guest size and host capacity from the environment, with the image
    /// verified against its pinned manifest. Defaults: 2 vCPUs, 2048 MiB and
    /// an 8 GiB workspace per guest, and room for 2 guests.
    ///
    /// - `HOOT_SANDBOX_VCPUS`, `HOOT_SANDBOX_MEMORY_MIB`,
    ///   `HOOT_SANDBOX_WORKSPACE_GIB`: one guest's size.
    /// - `HOOT_SANDBOX_MAX_VMS`: guests at once.
    /// - `HOOT_SANDBOX_MEMORY_BUDGET_MIB`, `HOOT_SANDBOX_STORAGE_BUDGET_GIB`:
    ///   the totals, by default enough for `HOOT_SANDBOX_MAX_VMS` guests.
    pub fn from_env(
        settings: &super::readiness::Settings,
        get: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self, String> {
        let image = super::readiness::verified_image(settings)?;
        let runtime = settings
            .runtime
            .clone()
            .ok_or("HOOT_SANDBOX_RUNTIME is not set")?;
        let qemu = resolve(&settings.qemu)?;
        let defaults = Limits::default();
        let limits = Limits {
            vcpus: number(&get, "HOOT_SANDBOX_VCPUS", defaults.vcpus)?,
            memory_mib: number(&get, "HOOT_SANDBOX_MEMORY_MIB", defaults.memory_mib)?,
            workspace_bytes: number::<u64>(
                &get,
                "HOOT_SANDBOX_WORKSPACE_GIB",
                defaults.workspace_bytes >> 30,
            )?
            .checked_shl(30)
            .ok_or("HOOT_SANDBOX_WORKSPACE_GIB is too large")?,
        };
        let max_vms = number(&get, "HOOT_SANDBOX_MAX_VMS", 2usize)?;
        let sized = Capacity::for_vms(max_vms, &limits);
        let capacity = Capacity {
            max_vms,
            memory_mib: number(&get, "HOOT_SANDBOX_MEMORY_BUDGET_MIB", sized.memory_mib)?,
            storage_bytes: number::<u64>(
                &get,
                "HOOT_SANDBOX_STORAGE_BUDGET_GIB",
                sized.storage_bytes.div_ceil(1 << 30),
            )?
            .checked_shl(30)
            .ok_or("HOOT_SANDBOX_STORAGE_BUDGET_GIB is too large")?,
        };
        Ok(Self {
            qemu,
            image,
            runtime,
            limits,
            capacity,
            boot_timeout: DEFAULT_BOOT_TIMEOUT,
            kvm: settings.kvm.clone(),
            extra_read_exec: vec![],
        })
    }
}

/// QEMU's absolute path, looked up on `PATH` when only a name is given.
fn resolve(qemu: &Path) -> Result<PathBuf, String> {
    if qemu.is_absolute() {
        return Ok(qemu.to_owned());
    }
    std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .map(|dir| dir.join(qemu))
        .find(|path| path.is_file())
        .ok_or_else(|| format!("{} is not on PATH", qemu.display()))
}

/// Why a guest could not be admitted. Says nothing about other jobs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    TooManyGuests { limit: usize },
    Memory { needed_mib: u64, free_mib: u64 },
    Storage { needed_bytes: u64, free_bytes: u64 },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyGuests { limit } => {
                write!(f, "all {limit} sandbox slots on this host are in use")
            }
            Self::Memory {
                needed_mib,
                free_mib,
            } => write!(
                f,
                "a sandbox needs {needed_mib} MiB of memory and only {free_mib} MiB of the sandbox budget is free"
            ),
            Self::Storage {
                needed_bytes,
                free_bytes,
            } => write!(
                f,
                "a sandbox needs {} MiB of disk and only {} MiB is free",
                needed_bytes >> 20,
                free_bytes >> 20
            ),
        }
    }
}

impl std::error::Error for Refusal {}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    pub vms: usize,
    pub memory_mib: u64,
    pub storage_bytes: u64,
}

pub struct Manager {
    config: Config,
    cgroups: Option<Tree>,
    accel: Accel,
    usage: Mutex<Usage>,
}

impl fmt::Debug for Manager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Manager")
            .field("usage", &self.usage())
            .finish_non_exhaustive()
    }
}

/// Bytes free for this account on the file system holding `path`.
fn free_bytes(path: &Path) -> Result<u64> {
    let text = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a valid C string and an output structure of the right size.
    if unsafe { libc::statvfs(text.as_ptr(), &mut stat) } != 0 {
        return Err(std::io::Error::last_os_error()).context("cannot read free disk space");
    }
    Ok(stat.f_bavail as u64 * stat.f_frsize as u64)
}

impl Manager {
    /// A manager for KVM guests, with each QEMU in its own cgroup under
    /// `cgroups`.
    pub fn new(config: Config, cgroups: Tree) -> Result<Arc<Self>> {
        Self::build(config, Some(cgroups), Accel::Kvm)
    }

    #[cfg(test)]
    pub(crate) fn for_tests(
        config: Config,
        cgroups: Option<Tree>,
        accel: Accel,
    ) -> Result<Arc<Self>> {
        Self::build(config, cgroups, accel)
    }

    fn build(config: Config, cgroups: Option<Tree>, accel: Accel) -> Result<Arc<Self>> {
        ensure!(
            config.capacity.max_vms > 0,
            "HOOT_SANDBOX_MAX_VMS must be at least 1"
        );
        qemu::prepare_base(&config.runtime)?;
        Ok(Arc::new(Self {
            config,
            cgroups,
            accel,
            usage: Mutex::new(Usage::default()),
        }))
    }

    pub fn usage(&self) -> Usage {
        *self.usage.lock().unwrap()
    }

    /// Reserves one guest's share of the host, before anything is spawned.
    /// The reservation is released when it is dropped.
    pub fn reserve(self: &Arc<Self>) -> Result<Reservation, Refusal> {
        let limits = self.config.limits;
        let capacity = self.config.capacity;
        let memory = u64::from(limits.memory_mib) + cgroup::QEMU_OVERHEAD_MIB;
        let storage = limits.workspace_bytes + RUNTIME_OVERHEAD_BYTES;
        // The disk can fill for reasons other than sandboxes, so check it too.
        let disk = free_bytes(&self.config.runtime).unwrap_or(0);
        let mut usage = self.usage.lock().unwrap();
        if usage.vms >= capacity.max_vms {
            return Err(Refusal::TooManyGuests {
                limit: capacity.max_vms,
            });
        }
        let free_memory = capacity.memory_mib.saturating_sub(usage.memory_mib);
        if memory > free_memory {
            return Err(Refusal::Memory {
                needed_mib: memory,
                free_mib: free_memory,
            });
        }
        let free_storage = capacity
            .storage_bytes
            .saturating_sub(usage.storage_bytes)
            .min(disk);
        if storage > free_storage {
            return Err(Refusal::Storage {
                needed_bytes: storage,
                free_bytes: free_storage,
            });
        }
        usage.vms += 1;
        usage.memory_mib += memory;
        usage.storage_bytes += storage;
        Ok(Reservation {
            manager: self.clone(),
            memory_mib: memory,
            storage_bytes: storage,
        })
    }

    /// Starts guest `id` for `job` with a reservation and waits for its
    /// daemon's handshake. `id` names the guest's runtime directory and
    /// cgroup, so [`Manager::held`] and [`Manager::reap`] can find them after
    /// a restart; it is lowercase letters, digits and dashes, at most 64. On
    /// any failure the guest is stopped, and its runtime directory, cgroup and
    /// reservation are released.
    pub async fn boot(
        self: &Arc<Self>,
        reservation: Reservation,
        id: &str,
        job: JobId,
    ) -> Result<Guest> {
        self.boot_with(reservation, id, job, None).await
    }

    /// Like [`Manager::boot`], with a verified runtime disk from
    /// [`super::toolset`] attached read-only. QEMU may read that one file
    /// and nothing else of the cache it lives in. The caller holds the
    /// cache entry until the guest stops.
    pub async fn boot_with(
        self: &Arc<Self>,
        reservation: Reservation,
        id: &str,
        job: JobId,
        runtimes: Option<&Path>,
    ) -> Result<Guest> {
        self.boot_disk(reservation, id, job, runtimes, None, false)
            .await
    }

    pub(super) async fn boot_disk(
        self: &Arc<Self>,
        reservation: Reservation,
        id: &str,
        job: JobId,
        runtimes: Option<&Path>,
        saved: Option<(&Path, bool)>,
        outbound: bool,
    ) -> Result<Guest> {
        let id = id.to_owned();
        let config = &self.config;
        let runtime = Runtime::with_disk(
            &config.runtime,
            &id,
            config.limits.workspace_bytes,
            saved.map(|(path, _)| path),
        )?;
        let group = match &self.cgroups {
            Some(tree) => Some(tree.create(
                &id,
                GroupLimits {
                    vcpus: config.limits.vcpus,
                    memory_mib: u64::from(config.limits.memory_mib),
                },
            )?),
            None => None,
        };
        let mut image: Vec<&Path> = vec![&config.image.kernel, &config.image.root];
        if let Some(initrd) = &config.image.initrd {
            image.push(initrd);
        }
        if let Some(runtimes) = runtimes {
            image.push(runtimes);
        }
        let mut paths = Paths::for_qemu(&config.qemu, &image, runtime.dir(), &config.kvm);
        paths
            .read_exec
            .extend(config.extra_read_exec.iter().cloned());
        let confinement = Confinement::prepare(&paths)?;
        let mut guest_params = vec![("mode".into(), "daemon".into())];
        if let Some((_, resume)) = saved {
            guest_params.push((
                "workspace".into(),
                if resume { "resume" } else { "create" }.into(),
            ));
        }
        let launch = Launch {
            qemu: config.qemu.clone(),
            image: config.image.clone(),
            limits: config.limits,
            guest_params,
            runtimes: runtimes.map(Path::to_path_buf),
            outbound,
        };
        let setup = ChildSetup {
            cgroup_procs: group.as_ref().map_or(-1, Group::procs_fd),
            landlock: confinement.raw(),
        };
        let mut vm = launch.spawn_with(self.accel, runtime, Some(setup))?;
        drop(confinement);
        match handshake(&mut vm, job, config.boot_timeout).await {
            Ok(client) => Ok(Guest {
                saved: saved.is_some(),
                outbound,
                id,
                boot_time: vm.started().elapsed(),
                vm: Mutex::new(Some(vm)),
                client,
                group: Mutex::new(group),
                _reservation: reservation,
            }),
            Err(error) => {
                let qemu_said = qemu::qemu_errors(vm.runtime());
                let _ = vm.stop(Duration::ZERO).await;
                if let Some(group) = group {
                    let _ = group.remove();
                }
                let qemu_said = qemu_said.trim();
                if qemu_said.is_empty() {
                    Err(error)
                } else {
                    Err(error.context(format!("QEMU said: {qemu_said}")))
                }
            }
        }
    }
}

impl Manager {
    /// The ids of every guest this host still holds a runtime directory or a
    /// cgroup for. After a restart, those are guests no process owns.
    pub fn held(&self) -> Result<Vec<String>> {
        let mut ids = std::collections::BTreeSet::new();
        for entry in std::fs::read_dir(&self.config.runtime)? {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && let Some(name) = entry.file_name().to_str()
                && name != super::provision::CACHE_DIR
            {
                ids.insert(name.to_owned());
            }
        }
        if let Some(tree) = &self.cgroups {
            ids.extend(tree.held()?);
        }
        Ok(ids.into_iter().collect())
    }

    /// What guest `id` uses now, from its cgroup and its workspace file.
    pub fn measure(&self, id: &str) -> super::stats::Measured {
        let limits = self.config.limits;
        let used = self
            .cgroups
            .as_ref()
            .map(|tree| tree.usage(id))
            .unwrap_or_default();
        let workspace = self.config.runtime.join(id).join(qemu::WORKSPACE);
        super::stats::Measured {
            vcpus: limits.vcpus,
            cpu_usec: used.cpu_usec,
            memory_bytes: used.memory_bytes,
            memory_limit_bytes: (u64::from(limits.memory_mib) + cgroup::QEMU_OVERHEAD_MIB) << 20,
            // The file is sparse: count the blocks it takes, not its length.
            disk_bytes: std::fs::symlink_metadata(workspace)
                .ok()
                .map(|file| file.blocks() * 512),
            disk_limit_bytes: limits.workspace_bytes,
        }
    }

    /// Kills whatever runs in guest `id`'s cgroup and deletes its cgroup and
    /// runtime directory. For guests left by an earlier Hoot: a [`Guest`]
    /// this process still holds stops with [`Guest::stop`]. `Ok` means
    /// nothing of the guest remains, also when nothing was there.
    pub fn reap(&self, id: &str) -> Result<()> {
        ensure!(
            (1..=64).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "invalid guest id"
        );
        if let Some(tree) = &self.cgroups {
            tree.reap(id)?;
        }
        let dir = self.config.runtime.join(id);
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("cannot remove the guest's runtime"),
        }
        ensure!(!dir.exists(), "{} still exists", dir.display());
        Ok(())
    }
}

/// Connects to the guest daemon's socket and completes the hello, all within
/// `limit` of now. Fails early when QEMU exits.
async fn handshake(vm: &mut Vm, job: JobId, limit: Duration) -> Result<GuestClient> {
    let deadline = Instant::now() + limit;
    let socket = vm.runtime().guestd();
    let stream = loop {
        ensure!(!vm.has_exited()?, "QEMU exited before the guest was ready");
        if let Ok(stream) = UnixStream::connect(&socket).await {
            break stream;
        }
        ensure!(
            Instant::now() < deadline,
            "the guest was not ready within {limit:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    let config = ClientConfig {
        handshake_timeout: remaining,
        ..ClientConfig::default()
    };
    let exited = async {
        loop {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if vm.has_exited().unwrap_or(true) {
                return;
            }
        }
    };
    tokio::select! {
        client = GuestClient::connect(stream, job, config) => client
            .map_err(|error| anyhow::anyhow!("the guest daemon did not complete its handshake within {limit:?}: {error}")),
        () = exited => Err(anyhow::anyhow!("QEMU exited before the guest was ready")),
    }
}

/// One guest's share of the host. Released on drop.
#[derive(Debug)]
pub struct Reservation {
    manager: Arc<Manager>,
    memory_mib: u64,
    storage_bytes: u64,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut usage = self.manager.usage.lock().unwrap();
        usage.vms -= 1;
        usage.memory_mib -= self.memory_mib;
        usage.storage_bytes -= self.storage_bytes;
    }
}

/// A running guest whose daemon answered. Dropping it kills QEMU and removes
/// its files; [`Guest::stop`] does the same within a bound and reports how.
/// The client stays usable from other tasks while one of them stops the
/// guest, so a watchdog can end a guest whose command is still running.
#[derive(Debug)]
pub struct Guest {
    outbound: bool,
    saved: bool,
    id: String,
    vm: Mutex<Option<Vm>>,
    client: GuestClient,
    group: Mutex<Option<Group>>,
    boot_time: Duration,
    _reservation: Reservation,
}

impl Guest {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub(super) fn outbound(&self) -> Option<std::path::PathBuf> {
        if !self.outbound {
            return None;
        }
        Some(self.vm.lock().ok()?.as_ref()?.runtime().outbound())
    }
    pub(super) fn preview(&self) -> Option<std::path::PathBuf> {
        self.vm
            .lock()
            .ok()?
            .as_ref()
            .map(|vm| vm.runtime().preview())
    }
    pub fn client(&self) -> &GuestClient {
        &self.client
    }
    /// How long QEMU took from its start to the daemon's handshake.
    pub fn boot_time(&self) -> Duration {
        self.boot_time
    }

    /// Ends the guest: QMP `quit`, then a kill. A disposable guest keeps no
    /// state, so it gets no graceful shutdown. Removes its runtime directory
    /// and cgroup. The reservation is released when the guest is dropped.
    /// A second call, also from another task, does nothing and returns
    /// `None`.
    pub async fn stop(&self) -> Result<Option<Stop>> {
        if self.saved {
            // QMP quit does not flush Linux's page cache. Use the immutable
            // image's sync binary, without a shell or workspace startup files.
            use hoot_sandbox_protocol::{CommandSpec, OperationId, Outcome};
            let flush = self.client.run(
                OperationId::new(format!("flush-{}", self.id))?,
                CommandSpec {
                    argv: vec!["/usr/bin/sync".into()],
                    cwd: None,
                    env: vec![],
                    timeout_ms: 3000,
                    output_limit: 1024,
                },
            );
            if !matches!(tokio::time::timeout(Duration::from_secs(4),flush).await,
                Ok(Ok(output)) if output.finished.outcome == (Outcome::Exited{code:0}))
            {
                tracing::warn!(
                    event = "sandbox.flush",
                    "workspace sync unconfirmed before shutdown"
                );
            }
        }
        self.client.close("teardown");
        let Some(vm) = self.vm.lock().unwrap().take() else {
            return Ok(None);
        };
        let stop = vm.stop(Duration::ZERO).await?;
        let group = self.group.lock().unwrap().take();
        if let Some(group) = group {
            group.remove()?;
        }
        Ok(Some(stop))
    }
}

#[cfg(test)]
mod tests;
