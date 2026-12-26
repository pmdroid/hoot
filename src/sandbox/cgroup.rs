//! A cgroup v2 group per guest, under the service's delegated cgroup.
//!
//! cgroup v2 lets a group hand controllers to its children only while it has
//! no processes of its own. So [`Tree::delegate`] moves Hoot into a `hoot`
//! leaf of its own group and makes a `sandbox` sibling that holds one group
//! per guest. Each guest's group caps CPU, memory without swap and process
//! count, and QEMU enters it before it executes, so nothing it starts escapes.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Component, Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};

/// The controllers a guest's limits use.
const CONTROLLERS: &str = "+cpu +memory +pids";
/// Tasks QEMU may have: its vCPU threads, I/O workers and nothing else.
const PIDS_MAX: u32 = 256;
/// Memory QEMU itself needs beyond the guest's RAM.
pub const QEMU_OVERHEAD_MIB: u64 = 256;

/// The groups guests are placed in.
#[derive(Clone, Debug)]
pub struct Tree {
    sandbox: PathBuf,
    #[cfg(test)]
    fake: bool,
}

/// What one guest's group uses now, as far as the kernel reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Used {
    pub cpu_usec: Option<u64>,
    pub memory_bytes: Option<u64>,
}

/// The limits of one guest's group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupLimits {
    pub vcpus: u8,
    pub memory_mib: u64,
}

fn write(path: &Path, value: &str) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    file.write_all(value.as_bytes())
        .with_context(|| format!("cannot write {value:?} to {}", path.display()))
}

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn own_group(root: &Path, membership: &Path) -> Result<PathBuf> {
    let text = fs::read_to_string(membership)
        .with_context(|| format!("cannot read {}", membership.display()))?;
    let path = text
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .context("this process is not in a cgroup v2 group")?;
    let relative = Path::new(path.trim().trim_start_matches('/'));
    ensure!(
        relative
            .components()
            .all(|component| matches!(component, Component::Normal(_))),
        "unexpected cgroup path {path}"
    );
    Ok(root.join(relative))
}

impl Tree {
    /// Prepares `<own>/hoot` for this process and `<own>/sandbox` for guests,
    /// with the CPU, memory and pids controllers enabled. Fails with a reason
    /// when the service's cgroup was not delegated.
    pub fn delegate(root: &Path, membership: &Path) -> Result<Self> {
        let own = own_group(root, membership)?;
        let available = fs::read_to_string(own.join("cgroup.controllers"))
            .with_context(|| format!("{} is not a cgroup v2 group", own.display()))?;
        for controller in ["cpu", "memory", "pids"] {
            ensure!(
                available.split_whitespace().any(|c| c == controller),
                "the {controller} controller is not delegated to {}: add Delegate=cpu memory io pids to the service unit",
                own.display()
            );
        }
        let leaf = own.join("hoot");
        let sandbox = own.join("sandbox");
        for dir in [&leaf, &sandbox] {
            match fs::create_dir(dir) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot create {}", dir.display()));
                }
            }
        }
        // Moving the process moves all of its threads.
        write(&leaf.join("cgroup.procs"), &std::process::id().to_string())?;
        write(&own.join("cgroup.subtree_control"), CONTROLLERS)?;
        write(&sandbox.join("cgroup.subtree_control"), CONTROLLERS)?;
        Ok(Self {
            sandbox,
            #[cfg(test)]
            fake: false,
        })
    }

    /// A tree rooted at a plain directory, for tests.
    #[cfg(test)]
    pub fn fake(dir: &Path) -> Self {
        Self {
            sandbox: dir.to_owned(),
            fake: true,
        }
    }

    /// The ids of every guest group that still exists, such as groups left
    /// by a Hoot that stopped without tearing its guests down.
    pub fn held(&self) -> Result<Vec<String>> {
        let mut ids = vec![];
        for entry in fs::read_dir(&self.sandbox)
            .with_context(|| format!("cannot list {}", self.sandbox.display()))?
        {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            if let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix("vm-"))
            {
                ids.push(id.to_owned());
            }
        }
        Ok(ids)
    }

    /// What the guest's group uses now.
    pub fn usage(&self, id: &str) -> Used {
        if !valid_id(id) {
            return Used::default();
        }
        let dir = self.sandbox.join(format!("vm-{id}"));
        let read = |file: &str| fs::read_to_string(dir.join(file)).ok();
        Used {
            cpu_usec: read("cpu.stat").and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix("usage_usec "))?
                    .trim()
                    .parse()
                    .ok()
            }),
            memory_bytes: read("memory.current").and_then(|text| text.trim().parse().ok()),
        }
    }

    /// Kills everything in the guest's group, if it exists, and removes it.
    pub fn reap(&self, id: &str) -> Result<()> {
        ensure!(valid_id(id), "invalid guest id");
        let dir = self.sandbox.join(format!("vm-{id}"));
        if !dir.exists() {
            return Ok(());
        }
        Group {
            dir,
            procs: None,
            #[cfg(test)]
            fake: self.fake,
        }
        .remove()
    }

    /// Creates the guest's group with its limits. The group is removed when
    /// the returned value is dropped or [`Group::remove`] is called.
    pub fn create(&self, id: &str, limits: GroupLimits) -> Result<Group> {
        ensure!(valid_id(id), "invalid guest id");
        let dir = self.sandbox.join(format!("vm-{id}"));
        fs::create_dir(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
        let mut group = Group {
            dir,
            procs: None,
            #[cfg(test)]
            fake: self.fake,
        };
        #[cfg(test)]
        if self.fake {
            for file in [
                "cpu.max",
                "memory.max",
                "memory.swap.max",
                "pids.max",
                "cgroup.procs",
            ] {
                File::create(group.dir.join(file))?;
            }
        }
        let memory = (limits.memory_mib + QEMU_OVERHEAD_MIB) << 20;
        write(
            &group.dir.join("cpu.max"),
            &format!("{} 100000", u64::from(limits.vcpus) * 100_000),
        )?;
        write(&group.dir.join("memory.max"), &memory.to_string())?;
        if group.dir.join("memory.swap.max").exists() {
            write(&group.dir.join("memory.swap.max"), "0")?;
        }
        write(&group.dir.join("pids.max"), &PIDS_MAX.to_string())?;
        group.procs = Some(
            OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_CLOEXEC)
                .open(group.dir.join("cgroup.procs"))?,
        );
        Ok(group)
    }
}

/// One guest's group.
#[derive(Debug)]
pub struct Group {
    dir: PathBuf,
    procs: Option<File>,
    #[cfg(test)]
    fake: bool,
}

impl Group {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The descriptor the child writes to in order to join the group.
    pub fn procs_fd(&self) -> libc::c_int {
        self.procs.as_ref().map_or(-1, AsRawFd::as_raw_fd)
    }

    /// The child's half, between fork and exec: joins the group.
    ///
    /// # Safety
    ///
    /// Call only in a freshly forked child, as `Command::pre_exec` does.
    pub unsafe fn join(procs: libc::c_int) -> io::Result<()> {
        // Writing "0" moves the writing process.
        // SAFETY: a plain write of two bytes from a static buffer.
        let written = unsafe { libc::write(procs, b"0\n".as_ptr().cast(), 2) };
        if written < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Peak memory recorded for the group, in bytes, when the kernel keeps it.
    pub fn memory_peak(&self) -> Option<u64> {
        fs::read_to_string(self.dir.join("memory.peak"))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    /// Kills anything left in the group and removes it.
    pub fn remove(mut self) -> Result<()> {
        self.remove_now()
    }

    fn remove_now(&mut self) -> Result<()> {
        if self.dir.as_os_str().is_empty() {
            return Ok(());
        }
        self.procs = None;
        let dir = std::mem::take(&mut self.dir);
        #[cfg(test)]
        if self.fake {
            return Ok(fs::remove_dir_all(&dir)?);
        }
        let kill = dir.join("cgroup.kill");
        if kill.exists() {
            let _ = write(&kill, "1");
        }
        // The kernel empties the group shortly after its last task exits.
        for _ in 0..50 {
            match fs::remove_dir(&dir) {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        bail!("cannot remove {}: it still has tasks", dir.display())
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        let _ = self.remove_now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("hoot-cgroup-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_group_caps_cpu_memory_and_tasks() {
        let dir = Dir::new();
        let tree = Tree::fake(&dir.0);
        let group = tree
            .create(
                "abc-1",
                GroupLimits {
                    vcpus: 2,
                    memory_mib: 2048,
                },
            )
            .unwrap();
        let read = |file: &str| fs::read_to_string(group.dir().join(file)).unwrap();
        assert_eq!(read("cpu.max"), "200000 100000");
        assert_eq!(
            read("memory.max"),
            ((2048 + QEMU_OVERHEAD_MIB) << 20).to_string()
        );
        assert_eq!(read("memory.swap.max"), "0");
        assert_eq!(read("pids.max"), "256");
        assert!(group.procs_fd() > 2);
        let path = group.dir().to_owned();
        group.remove().unwrap();
        assert!(!path.exists());
        assert!(
            tree.create(
                "../up",
                GroupLimits {
                    vcpus: 1,
                    memory_mib: 1
                }
            )
            .is_err()
        );
    }

    #[test]
    fn delegation_names_the_missing_controller() {
        let dir = Dir::new();
        fs::create_dir_all(dir.0.join("system.slice/hoot.service")).unwrap();
        fs::write(
            dir.0.join("system.slice/hoot.service/cgroup.controllers"),
            "cpu pids",
        )
        .unwrap();
        let membership = dir.0.join("membership");
        fs::write(&membership, "0::/system.slice/hoot.service\n").unwrap();
        let error = Tree::delegate(&dir.0, &membership).unwrap_err().to_string();
        assert!(
            error.contains("memory controller is not delegated"),
            "{error}"
        );
        fs::write(&membership, "0::/../escape\n").unwrap();
        assert!(Tree::delegate(&dir.0, &membership).is_err());
    }

    #[test]
    fn delegation_moves_this_process_to_a_leaf() {
        let dir = Dir::new();
        let own = dir.0.join("system.slice/hoot.service");
        for sub in ["hoot", "sandbox"] {
            fs::create_dir_all(own.join(sub)).unwrap();
            for file in ["cgroup.procs", "cgroup.subtree_control"] {
                fs::write(own.join(sub).join(file), "").unwrap();
            }
        }
        fs::write(own.join("cgroup.controllers"), "cpuset cpu io memory pids").unwrap();
        fs::write(own.join("cgroup.subtree_control"), "").unwrap();
        let membership = dir.0.join("membership");
        fs::write(&membership, "0::/system.slice/hoot.service\n").unwrap();
        Tree::delegate(&dir.0, &membership).unwrap();
        assert_eq!(
            fs::read_to_string(own.join("hoot/cgroup.procs")).unwrap(),
            std::process::id().to_string()
        );
        assert_eq!(
            fs::read_to_string(own.join("cgroup.subtree_control")).unwrap(),
            CONTROLLERS
        );
        assert_eq!(
            fs::read_to_string(own.join("sandbox/cgroup.subtree_control")).unwrap(),
            CONTROLLERS
        );
    }
}
