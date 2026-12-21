use std::io;

use super::Isolation;

#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xc000003e;
#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xc00000b7;

fn filter() -> Vec<libc::sock_filter> {
    let instruction = |code, jt, jf, k| libc::sock_filter { code, jt, jf, k };
    let load = |offset| {
        instruction(
            (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16,
            0,
            0,
            offset,
        )
    };
    let equal = |value, yes, no| {
        instruction(
            (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
            yes,
            no,
            value,
        )
    };
    let any_bit = |mask, yes, no| {
        instruction(
            (libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K) as u16,
            yes,
            no,
            mask,
        )
    };
    let ret = |value| instruction((libc::BPF_RET | libc::BPF_K) as u16, 0, 0, value);
    let allow = ret(libc::SECCOMP_RET_ALLOW);
    let deny = ret(libc::SECCOMP_RET_ERRNO | libc::EPERM as u32);
    // seccomp_data starts with the syscall number and audit architecture.
    // Six 64-bit arguments follow from byte 16. Both supported targets are
    // little-endian, so an argument's low half comes first.
    let low = |argument: u32| 16 + 8 * argument;
    let high = |argument: u32| low(argument) + 4;
    let mut rules = vec![
        load(4),
        equal(ARCH, 1, 0),
        ret(libc::SECCOMP_RET_KILL_PROCESS),
        load(0),
    ];
    // A call with argument checks: skip the checks unless the number matches.
    // Every path through `checks` ends in a return, so the accumulator still
    // holds the syscall number when the next comparison runs.
    let mut checked = |nr: libc::c_long, checks: &[libc::sock_filter]| {
        rules.push(equal(nr as u32, 0, checks.len() as u8));
        rules.extend_from_slice(checks);
    };
    for nr in [
        libc::SYS_exit,
        libc::SYS_exit_group,
        libc::SYS_brk,
        libc::SYS_munmap,
        libc::SYS_mremap,
        libc::SYS_madvise,
        libc::SYS_clock_gettime,
        libc::SYS_futex,
        libc::SYS_getrandom,
        libc::SYS_rt_sigaction,
        libc::SYS_rt_sigreturn,
    ] {
        checked(nr, &[allow]);
    }
    // The request arrives on descriptor 0. The reply leaves on 1, and 2 is
    // /dev/null. The kernel reads a descriptor as 32 bits.
    checked(libc::SYS_read, &[load(low(0)), equal(0, 0, 1), allow, deny]);
    checked(
        libc::SYS_write,
        &[load(low(0)), equal(1, 1, 0), equal(2, 0, 1), allow, deny],
    );
    // Memory may be readable and writable, never executable. Any protection
    // bit other than read and write is refused, so a mapping cannot be
    // created executable or made executable later.
    let plain = !(libc::PROT_READ | libc::PROT_WRITE) as u32;
    for nr in [libc::SYS_mmap, libc::SYS_mprotect] {
        checked(
            nr,
            &[
                load(high(2)),
                equal(0, 0, 3),
                load(low(2)),
                any_bit(plain, 1, 0),
                allow,
                deny,
            ],
        );
    }
    rules.push(deny);
    rules
}

/// Whether an optional layer is missing because this kernel does not offer
/// it, judged from the error of the call that just failed. Any other error
/// is returned, and the worker stops before it reads input.
fn unsupported(codes: &[i32]) -> io::Result<bool> {
    let error = io::Error::last_os_error();
    if error.raw_os_error().is_some_and(|c| codes.contains(&c)) {
        Ok(false)
    } else {
        Err(error)
    }
}

/// Ask the kernel to refuse executable memory for the rest of this process
/// (Linux 6.3). The lock cannot be lifted again and does not depend on the
/// syscall filter. Older kernels answer EINVAL.
fn lock_memory() -> io::Result<bool> {
    // SAFETY: both calls only read or set flags of the calling process.
    unsafe {
        // A program started with this flag would get executable mappings
        // for every readable one.
        let persona = libc::personality(0xffff_ffff);
        if persona == -1
            || (persona & libc::READ_IMPLIES_EXEC != 0
                && libc::personality((persona & !libc::READ_IMPLIES_EXEC) as libc::c_ulong) == -1)
        {
            return Err(io::Error::last_os_error());
        }
        if libc::prctl(
            libc::PR_SET_MDWE,
            libc::PR_MDWE_REFUSE_EXEC_GAIN as libc::c_ulong,
            0,
            0,
            0,
        ) == 0
        {
            return Ok(true);
        }
    }
    unsupported(&[libc::EINVAL])
}

/// Keep the two process flags the host relies on, and check them: the kernel
/// kills the worker when the thread that started it goes away, and nothing
/// outside can read the worker's memory. A change of credentials may clear
/// both, so this runs again after the namespaces and capabilities change.
fn guard(parent: u32) -> io::Result<()> {
    let mut signal: libc::c_int = 0;
    // SAFETY: these calls set and read flags of the calling process.
    // `signal` is a valid place for the one value the kernel writes.
    unsafe {
        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0
            || libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0
            || libc::prctl(libc::PR_GET_PDEATHSIG, &mut signal, 0, 0, 0) != 0
        {
            return Err(io::Error::last_os_error());
        }
        // Checked after the signal is armed, so a host that is already gone
        // cannot be missed.
        if signal != libc::SIGKILL
            || libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) != 0
            || parent == 0
            || libc::getppid() as u32 != parent
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    Ok(())
}

/// Threads in this process, as procfs counts them.
fn threads() -> io::Result<usize> {
    let status = std::fs::read_to_string("/proc/self/status")?;
    let count = status
        .lines()
        .find_map(|line| line.strip_prefix("Threads:"));
    count
        .and_then(|n| n.trim().parse().ok())
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

/// Leave one of the host's namespaces for a new, empty one. `entry` is the
/// namespace's procfs name, which a kernel built without it does not have.
/// Hosts and container profiles that keep namespaces from unprivileged
/// processes answer EPERM or EACCES, and a reached namespace limit ENOSPC.
fn unshare(entry: &std::ffi::CStr, flag: libc::c_int) -> io::Result<bool> {
    // SAFETY: `entry` is a valid path. The link itself is checked, not
    // followed. unshare only moves the calling process.
    unsafe {
        if libc::faccessat(
            libc::AT_FDCWD,
            entry.as_ptr(),
            libc::F_OK,
            libc::AT_SYMLINK_NOFOLLOW,
        ) != 0
        {
            return unsupported(&[libc::ENOENT]);
        }
        if libc::unshare(flag) == 0 {
            return Ok(true);
        }
    }
    unsupported(&[libc::ENOSYS, libc::EPERM, libc::EACCES, libc::ENOSPC])
}

/// Give the worker its own user, network, IPC and UTS namespaces where the
/// host allows. Nothing is mapped into the user namespace, so the worker is
/// nobody there, and the network namespace has only a loopback interface
/// that is down. An unprivileged service can only create the other three
/// from inside its own user namespace, so that one comes first.
fn namespaces(layers: &mut Isolation) -> io::Result<()> {
    // The kernel refuses a new user namespace to a process with more than
    // one thread, and Landlock and the filter bind only the calling thread.
    if threads()? != 1 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    layers.user_namespace = unshare(c"/proc/self/ns/user", libc::CLONE_NEWUSER)?;
    layers.network_namespace = unshare(c"/proc/self/ns/net", libc::CLONE_NEWNET)?;
    layers.ipc_namespace = unshare(c"/proc/self/ns/ipc", libc::CLONE_NEWIPC)?;
    layers.uts_namespace = unshare(c"/proc/self/ns/uts", libc::CLONE_NEWUTS)?;
    Ok(())
}

// Capability values from linux/capability.h. libc 0.2 exports the syscall
// numbers and prctl options but not these.
const CAPABILITY_VERSION_3: u32 = 0x2008_0522;

/// `struct __user_cap_header_struct`.
#[repr(C)]
struct CapabilityHeader {
    version: u32,
    pid: libc::c_int,
}

/// `struct __user_cap_data_struct`. Version 3 passes two, for 64 bits a set.
#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
struct CapabilitySets {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

/// Give up every capability. A new user namespace hands its first process
/// the full set inside that namespace, and a service that runs as root
/// starts with the host's. The worker needs none of them. This is not
/// optional: a worker that cannot drop them does not run.
fn drop_capabilities() -> io::Result<()> {
    let failed = || Err(io::Error::last_os_error());
    let none = [CapabilitySets {
        effective: 0,
        permitted: 0,
        inheritable: 0,
    }; 2];
    let mut held = [CapabilitySets {
        effective: !0,
        permitted: !0,
        inheritable: !0,
    }; 2];
    let mut header = CapabilityHeader {
        version: CAPABILITY_VERSION_3,
        pid: 0,
    };
    // SAFETY: the header and both arrays match the kernel's version 3
    // layout and outlive the calls. Everything acts on this process only.
    unsafe {
        // The bounding set, up to the first number this kernel does not
        // know. Only a process that already lacks CAP_SETPCAP is refused.
        // What it leaves behind matters only across an exec, which the
        // worker cannot do.
        let mut capability: libc::c_ulong = 0;
        while libc::prctl(libc::PR_CAPBSET_READ, capability, 0, 0, 0) >= 0 {
            if libc::prctl(libc::PR_CAPBSET_DROP, capability, 0, 0, 0) != 0 {
                if io::Error::last_os_error().raw_os_error() != Some(libc::EPERM) {
                    return failed();
                }
                break;
            }
            capability += 1;
        }
        if libc::prctl(
            libc::PR_CAP_AMBIENT,
            libc::PR_CAP_AMBIENT_CLEAR_ALL as libc::c_ulong,
            0,
            0,
            0,
        ) != 0
            || libc::syscall(libc::SYS_capset, &header, none.as_ptr()) != 0
            || libc::syscall(libc::SYS_capget, &mut header, held.as_mut_ptr()) != 0
        {
            return failed();
        }
    }
    if held != none {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

// Landlock values from linux/landlock.h. libc 0.2 exports the three syscall
// numbers but none of these.
const LANDLOCK_CREATE_RULESET_VERSION: libc::c_uint = 1;
/// The thirteen filesystem rights of ABI 1: execute, read and write files,
/// list directories, and remove or create every kind of directory entry.
const LANDLOCK_FS_V1: u64 = (1 << 13) - 1;
/// ABI 2: link or rename across directories.
const LANDLOCK_FS_REFER: u64 = 1 << 13;
/// ABI 3: truncate.
const LANDLOCK_FS_TRUNCATE: u64 = 1 << 14;
/// ABI 5: ioctl on device files.
const LANDLOCK_FS_IOCTL_DEV: u64 = 1 << 15;
/// ABI 4: TCP bind and connect.
const LANDLOCK_NET_TCP: u64 = 0b11;
/// ABI 6: abstract unix sockets and signals that leave the worker.
const LANDLOCK_SCOPE: u64 = 0b11;
/// The newest ABI whose rights are listed above. ABI 7 adds none.
const LANDLOCK_KNOWN: libc::c_long = 7;

/// `struct landlock_ruleset_attr` as of ABI 6.
#[repr(C)]
#[derive(Default)]
struct LandlockRuleset {
    handled_access_fs: u64,
    handled_access_net: u64,
    scoped: u64,
}

/// Deny everything Landlock can deny on this kernel: the ruleset handles
/// every right of the kernel's ABI and holds no rule that allows anything.
/// That covers all file and directory access, TCP bind and connect, and
/// abstract unix sockets or signals aimed outside the worker. Returns the
/// ABI enforced, or 0 on a kernel without Landlock. Needs no_new_privs.
fn landlock() -> io::Result<u8> {
    // SAFETY: the version query takes no attribute and creates nothing.
    let abi = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<LandlockRuleset>(),
            0usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    };
    if abi < 0 {
        // Not built into this kernel, or switched off at boot.
        return unsupported(&[libc::ENOSYS, libc::EOPNOTSUPP]).map(|_| 0);
    }
    let abi = abi.min(LANDLOCK_KNOWN);
    if abi < 1 {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let mut ruleset = LandlockRuleset {
        handled_access_fs: LANDLOCK_FS_V1,
        ..Default::default()
    };
    if abi >= 2 {
        ruleset.handled_access_fs |= LANDLOCK_FS_REFER;
    }
    if abi >= 3 {
        ruleset.handled_access_fs |= LANDLOCK_FS_TRUNCATE;
    }
    if abi >= 4 {
        ruleset.handled_access_net = LANDLOCK_NET_TCP;
    }
    if abi >= 5 {
        ruleset.handled_access_fs |= LANDLOCK_FS_IOCTL_DEV;
    }
    if abi >= 6 {
        ruleset.scoped = LANDLOCK_SCOPE;
    }
    // SAFETY: `ruleset` is a valid attribute for the size given. An older
    // kernel accepts the longer structure because the fields it does not
    // know are zero. The descriptor returned is closed below.
    unsafe {
        let fd = libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &ruleset,
            size_of::<LandlockRuleset>(),
            0u32,
        ) as libc::c_int;
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let enforced = libc::syscall(libc::SYS_landlock_restrict_self, fd, 0u32);
        let error = io::Error::last_os_error();
        let closed = libc::close(fd);
        if enforced != 0 {
            return Err(error);
        }
        if closed != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(abi as u8)
}

/// Every layer except the syscall filter, in the order the kernel needs.
fn confine(parent: u32) -> io::Result<Isolation> {
    guard(parent)?;
    // SAFETY: single-threaded, before reading stdin. Both calls change only
    // this process. Both pipes are private and stderr goes to /dev/null.
    unsafe {
        if libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32) != 0
            || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    let mut layers = Isolation::default();
    namespaces(&mut layers)?;
    drop_capabilities()?;
    guard(parent)?;
    // Landlock needs no_new_privs, and comes before the descriptor limit
    // because setting it up briefly holds one descriptor.
    layers.landlock = landlock()?;
    layers.exec_lock = lock_memory()?;
    for (resource, n) in [
        (libc::RLIMIT_CORE, 0),
        (libc::RLIMIT_AS, 256 << 20),
        (libc::RLIMIT_CPU, 2),
        (libc::RLIMIT_NOFILE, 3),
        (libc::RLIMIT_FSIZE, 0),
    ] {
        let limit = libc::rlimit {
            rlim_cur: n,
            rlim_max: n,
        };
        // SAFETY: `limit` is a valid rlimit for the duration of the call.
        if unsafe { libc::setrlimit(resource, &limit) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(layers)
}

/// Jail the worker and report which optional layers this kernel applied. The
/// syscall filter is mandatory and goes on last, because the calls that set
/// up the other layers are not on its allowlist.
pub(super) fn restrict(parent: u32) -> io::Result<Isolation> {
    let layers = confine(parent)?;
    let mut rules = filter();
    let program = libc::sock_fprog {
        len: rules.len() as u16,
        filter: rules.as_mut_ptr(),
    };
    // SAFETY: `program` points at `rules`, which outlives the call. The
    // kernel copies the filter synchronously.
    if unsafe {
        libc::prctl(
            libc::PR_SET_SECCOMP,
            libc::SECCOMP_MODE_FILTER,
            &program,
            0,
            0,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(layers)
}

/// Every layer except the syscall filter, which masks the others. Only a
/// test can start such a worker, to probe the layers behind the filter.
#[cfg(test)]
pub(super) fn restrict_without_filter(parent: u32) -> io::Result<Isolation> {
    confine(parent)
}
