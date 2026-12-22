//! Probes that run inside a jailed worker of the test binary, and the tests
//! that read their reports. `probe` runs behind the whole jail. `layers`
//! runs in a worker that left only the syscall filter off, so the layers
//! the filter would mask can be reached one by one.
use super::*;
use serde_json::json;

fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// The error of a call that reports failure as -1, or 0 when it succeeded.
fn outcome(result: libc::c_long) -> i32 {
    if result == -1 { errno() } else { 0 }
}

macro_rules! calls {
    ($($nr:ident)*) => { &[$((stringify!($nr), libc::$nr)),*] };
}

/// Calls the worker has no use for. Each is made with every argument set to
/// all ones, which the kernel itself turns down or treats as a no-op, so a
/// filter that let one through would still change nothing.
const UNUSED: &[(&str, libc::c_long)] = calls![
    // Files and directories.
    SYS_openat SYS_openat2 SYS_open_by_handle_at SYS_name_to_handle_at SYS_memfd_create
    SYS_memfd_secret SYS_statx SYS_newfstatat SYS_readlinkat SYS_faccessat SYS_mkdirat
    SYS_mknodat SYS_unlinkat SYS_renameat2 SYS_linkat SYS_symlinkat SYS_fchmodat SYS_fchownat
    SYS_truncate SYS_ftruncate SYS_chdir SYS_fchdir SYS_chroot SYS_getcwd SYS_getdents64
    SYS_statfs
    // Descriptors.
    SYS_close SYS_close_range SYS_dup SYS_dup3 SYS_fcntl SYS_ioctl SYS_lseek SYS_pread64
    SYS_pwrite64 SYS_readv SYS_writev SYS_preadv SYS_pwritev SYS_sendfile SYS_splice SYS_tee
    SYS_vmsplice SYS_copy_file_range SYS_fsync SYS_flock SYS_fallocate
    // Sockets.
    SYS_socket SYS_socketpair SYS_connect SYS_bind SYS_listen SYS_accept4 SYS_sendto
    SYS_recvfrom SYS_sendmsg SYS_recvmsg SYS_sendmmsg SYS_recvmmsg SYS_getsockopt
    SYS_setsockopt SYS_getsockname SYS_getpeername SYS_shutdown
    // Other ways to get a descriptor.
    SYS_pipe2 SYS_eventfd2 SYS_epoll_create1 SYS_epoll_ctl SYS_epoll_pwait SYS_timerfd_create
    SYS_signalfd4 SYS_inotify_init1 SYS_fanotify_init SYS_userfaultfd
    // Processes and programs.
    SYS_clone SYS_clone3 SYS_execve SYS_execveat SYS_wait4 SYS_waitid
    // Other processes.
    SYS_ptrace SYS_process_vm_readv SYS_process_vm_writev SYS_pidfd_open
    SYS_pidfd_send_signal SYS_pidfd_getfd SYS_kcmp SYS_process_madvise
    // Namespaces and mounts.
    SYS_unshare SYS_setns SYS_mount SYS_umount2 SYS_pivot_root SYS_open_tree SYS_move_mount
    SYS_fsopen SYS_fsmount SYS_fspick SYS_mount_setattr
    // Kernel interfaces with a large surface.
    SYS_bpf SYS_io_uring_setup SYS_io_uring_enter SYS_io_uring_register SYS_io_setup
    SYS_perf_event_open
    // Signals.
    SYS_tkill SYS_tgkill SYS_rt_sigqueueinfo SYS_rt_tgsigqueueinfo SYS_rt_sigprocmask
    SYS_rt_sigpending SYS_rt_sigtimedwait SYS_rt_sigsuspend SYS_sigaltstack
    // The jail's own controls.
    SYS_prctl SYS_seccomp SYS_personality SYS_landlock_create_ruleset SYS_landlock_add_rule
    SYS_landlock_restrict_self
    // Identity and capabilities.
    SYS_setuid SYS_setgid SYS_setreuid SYS_setregid SYS_setresuid SYS_setresgid SYS_setgroups
    SYS_setfsuid SYS_setfsgid SYS_capset SYS_capget SYS_setsid SYS_setpgid
    SYS_keyctl SYS_add_key SYS_request_key
    // System administration.
    SYS_reboot SYS_kexec_load SYS_init_module SYS_finit_module SYS_delete_module SYS_swapon
    SYS_swapoff SYS_sethostname SYS_setdomainname SYS_settimeofday SYS_clock_settime
    SYS_clock_adjtime SYS_adjtimex SYS_syslog SYS_acct SYS_quotactl
    // Scheduling and limits.
    SYS_setpriority SYS_sched_setaffinity SYS_sched_setattr SYS_sched_setscheduler
    SYS_sched_setparam SYS_prlimit64 SYS_ioprio_set
    // Facts about the host.
    SYS_getpid SYS_getppid SYS_gettid SYS_getuid SYS_geteuid SYS_getgid SYS_uname SYS_sysinfo
    SYS_getcpu SYS_times SYS_getrusage
    // Threads and timers.
    SYS_set_tid_address SYS_set_robust_list SYS_get_robust_list SYS_membarrier SYS_rseq
    SYS_timer_create SYS_timer_settime SYS_setitimer SYS_nanosleep SYS_clock_nanosleep
    // Memory beyond plain private pages.
    SYS_mlock SYS_mlock2 SYS_mlockall SYS_mincore SYS_msync SYS_mbind SYS_set_mempolicy
    SYS_migrate_pages SYS_move_pages SYS_remap_file_pages SYS_pkey_mprotect SYS_pkey_alloc
    SYS_pkey_free
    // System V and POSIX IPC.
    SYS_shmat SYS_shmdt SYS_shmctl SYS_msgsnd SYS_msgrcv SYS_msgctl SYS_semop SYS_semctl
    SYS_mq_open SYS_mq_unlink
];

/// Older entry points that only x86-64 still has.
#[cfg(target_arch = "x86_64")]
const UNUSED_LEGACY: &[(&str, libc::c_long)] = calls![
    SYS_open SYS_creat SYS_pipe SYS_dup2 SYS_mkdir SYS_rmdir SYS_unlink SYS_rename SYS_link
    SYS_symlink SYS_chmod SYS_chown SYS_readlink SYS_stat SYS_lstat SYS_access SYS_mknod
    SYS_utime SYS_getdents SYS_epoll_create SYS_epoll_wait SYS_signalfd SYS_poll SYS_select
    SYS_arch_prctl SYS_modify_ldt SYS_iopl SYS_ioperm SYS_ustat SYS_sysfs
];
#[cfg(not(target_arch = "x86_64"))]
const UNUSED_LEGACY: &[(&str, libc::c_long)] = &[];

/// Calls that would act on all-ones arguments, with arguments that name
/// nothing: a process that does not exist and IPC keys that are not in use.
const UNUSED_WITH: &[(&str, libc::c_long, [libc::c_long; 3])] = &[
    ("SYS_kill", libc::SYS_kill, [i32::MAX as libc::c_long, 0, 0]),
    ("SYS_msgget", libc::SYS_msgget, [1, 0, 0]),
    ("SYS_semget", libc::SYS_semget, [1, 0, 0]),
    ("SYS_shmget", libc::SYS_shmget, [1, 0, 0]),
];

/// The x32 numbers of calls the filter allows. They carry the same audit
/// architecture as the native ones, so only the exact-number match keeps
/// them out.
#[cfg(target_arch = "x86_64")]
const X32: &[(&str, libc::c_long)] = &[
    ("x32 read", 0x4000_0000 | libc::SYS_read),
    ("x32 write", 0x4000_0000 | libc::SYS_write),
    ("x32 mmap", 0x4000_0000 | libc::SYS_mmap),
    ("x32 mprotect", 0x4000_0000 | libc::SYS_mprotect),
    ("x32 execve", 0x4000_0000 | 520),
];
#[cfg(not(target_arch = "x86_64"))]
const X32: &[(&str, libc::c_long)] = &[];

fn map(protection: libc::c_int, fd: libc::c_int) -> *mut libc::c_void {
    let flags = if fd < 0 {
        libc::MAP_PRIVATE | libc::MAP_ANONYMOUS
    } else {
        libc::MAP_PRIVATE
    };
    // SAFETY: a new private page at an address the kernel picks. Nothing
    // else refers to it.
    unsafe { libc::mmap(std::ptr::null_mut(), 4096, protection, flags, fd, 0) }
}

/// Try every way to get executable memory. Returns the error each attempt
/// ended with, or 0 for one that succeeded: mapping a page executable in
/// three combinations, then making a writable page executable in two.
fn executable_memory() -> Vec<i32> {
    let mut outcomes = Vec::new();
    for protection in [
        libc::PROT_EXEC,
        libc::PROT_READ | libc::PROT_EXEC,
        libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
    ] {
        let page = map(protection, -1);
        if page == libc::MAP_FAILED {
            outcomes.push(errno());
        } else {
            outcomes.push(0);
            // SAFETY: `page` is the one page mapped just above.
            unsafe { libc::munmap(page, 4096) };
        }
    }
    let page = map(libc::PROT_READ | libc::PROT_WRITE, -1);
    assert_ne!(page, libc::MAP_FAILED);
    for protection in [libc::PROT_EXEC, libc::PROT_READ | libc::PROT_EXEC] {
        // SAFETY: `page` is one mapped page owned by this function.
        outcomes.push(outcome(
            unsafe { libc::mprotect(page, 4096, protection) } as _
        ));
    }
    // SAFETY: as above. The page is unmapped and not used again.
    unsafe { libc::munmap(page, 4096) };
    outcomes
}

/// Runs behind the whole jail, independently of the JavaScript globals.
/// Returns the name of every check that did not hold.
pub(super) fn probe() -> Vec<&'static str> {
    let mut broken = Vec::new();
    let mut check = |name: &'static str, holds: bool| {
        if !holds {
            broken.push(name);
        }
    };
    let refused = |result: libc::c_long| result == -1 && errno() == libc::EPERM;
    let ones: libc::c_long = -1;
    // SAFETY: raw calls with arguments that name no memory, descriptor or
    // process of this worker. Each is expected to be refused before the
    // kernel looks at them, and none can do harm if it is not.
    unsafe {
        for &(name, nr) in UNUSED.iter().chain(UNUSED_LEGACY).chain(X32) {
            check(
                name,
                refused(libc::syscall(nr, ones, ones, ones, ones, ones, ones)),
            );
        }
        for &(name, nr, [a, b, c]) in UNUSED_WITH {
            check(name, refused(libc::syscall(nr, a, b, c)));
        }
        // The same through the C library, with arguments that would work.
        check(
            "open",
            refused(libc::open(c"/etc/passwd".as_ptr(), libc::O_RDONLY) as _),
        );
        check(
            "socket",
            refused(libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) as _)
                && refused(libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) as _)
                && refused(libc::socket(libc::AF_NETLINK, libc::SOCK_RAW, 0) as _),
        );
        check("fork", refused(libc::fork() as _));
        // The pipes are the only descriptors, and the only ones read or
        // written.
        check(
            "read",
            refused(libc::read(3, std::ptr::null_mut(), 0) as _)
                && refused(libc::read(1, std::ptr::null_mut(), 0) as _),
        );
        check(
            "write",
            refused(libc::write(3, std::ptr::null(), 0) as _)
                && refused(libc::write(0, std::ptr::null(), 0) as _),
        );
        // What the worker does need still works.
        let mut byte = 0u8;
        check(
            "getrandom",
            libc::getrandom((&raw mut byte).cast(), 1, 0) == 1,
        );
        let mut now = std::mem::zeroed();
        check(
            "clock_gettime",
            libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) == 0,
        );
    }
    // Mapping a closed descriptor fails before any protection check.
    check(
        "descriptors",
        (3..64).all(|fd| map(libc::PROT_READ, fd) == libc::MAP_FAILED && errno() == libc::EBADF),
    );
    check("executable memory", executable_memory() == [libc::EPERM; 5]);
    let page = map(libc::PROT_READ | libc::PROT_WRITE, -1);
    // SAFETY: `page` is checked before it is written, made read-only and
    // unmapped. Nothing else refers to it.
    check(
        "plain memory",
        page != libc::MAP_FAILED
            && unsafe {
                page.cast::<u8>().write(1);
                libc::mprotect(page, 4096, libc::PROT_READ) == 0 && libc::munmap(page, 4096) == 0
            },
    );
    check(
        "environment",
        std::env::vars_os().all(|(k, _)| k == "TEST_PARENT"),
    );
    broken
}

/// Open a path and close it again.
fn open(path: &std::ffi::CStr, flags: libc::c_int) -> i32 {
    // SAFETY: `path` is a valid C string. The descriptor is closed at once.
    unsafe {
        let fd = libc::open(path.as_ptr(), flags | libc::O_CLOEXEC);
        if fd < 0 {
            return errno();
        }
        libc::close(fd);
    }
    0
}

/// Connect a socket of the given type to the loopback address, after
/// binding it there if asked. Returns the errors of socket, bind, connect.
fn loopback(kind: libc::c_int, bind: bool) -> [i32; 3] {
    // SAFETY: the address is a valid sockaddr_in for the length given, and
    // the socket is closed before returning.
    unsafe {
        let socket = libc::socket(libc::AF_INET, kind | libc::SOCK_CLOEXEC, 0);
        if socket < 0 {
            return [errno(), 0, 0];
        }
        let mut address: libc::sockaddr_in = std::mem::zeroed();
        address.sin_family = libc::AF_INET as libc::sa_family_t;
        address.sin_addr.s_addr = u32::from(std::net::Ipv4Addr::LOCALHOST).to_be();
        let size = size_of::<libc::sockaddr_in>() as libc::socklen_t;
        let bound = if bind {
            outcome(libc::bind(socket, (&raw const address).cast(), size) as _)
        } else {
            0
        };
        // The discard port. Nothing is sent.
        address.sin_port = 9u16.to_be();
        let connected = outcome(libc::connect(socket, (&raw const address).cast(), size) as _);
        libc::close(socket);
        [0, bound, connected]
    }
}

/// Every network interface the worker can see, and whether it is up.
fn interfaces() -> Value {
    let mut seen = std::collections::BTreeMap::new();
    // SAFETY: getifaddrs returns a list that stays valid until freeifaddrs.
    // Each name is a C string inside it.
    unsafe {
        let mut list = std::ptr::null_mut();
        if libc::getifaddrs(&mut list) != 0 {
            return json!({ "error": errno() });
        }
        let mut entry = list;
        while !entry.is_null() {
            let name = std::ffi::CStr::from_ptr((*entry).ifa_name).to_string_lossy();
            let up = (*entry).ifa_flags & libc::IFF_UP as libc::c_uint != 0;
            *seen.entry(name.into_owned()).or_insert(false) |= up;
            entry = (*entry).ifa_next;
        }
        libc::freeifaddrs(list);
    }
    json!(seen)
}

/// Runs in a worker that applied every layer except the syscall filter.
/// Reports what the worker applied and what each layer answers when it is
/// asked directly. Nothing here changes the host even where a layer is
/// missing: every attempt is a read, a no-op or stays inside the worker.
pub(super) fn layers(applied: &Isolation) -> Value {
    let mut signal: libc::c_int = 0;
    // `[effective, permitted, inheritable]` twice, as capget version 3 has it.
    let mut capabilities = [!0u32; 6];
    let mut header = [0x2008_0522u32, 0];
    // SAFETY: prctl and capget read flags of this process into buffers of
    // the size the kernel expects. chroot to the current root and a signal
    // number of 0 change nothing.
    let facts = unsafe {
        libc::prctl(libc::PR_GET_PDEATHSIG, &mut signal, 0, 0, 0);
        libc::syscall(
            libc::SYS_capget,
            header.as_mut_ptr(),
            capabilities.as_mut_ptr(),
        );
        let ambient = (0..64 as libc::c_ulong)
            .filter(|&c| {
                libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_IS_SET, c, 0, 0) == 1
            })
            .count();
        json!({
            "parent_death_signal": signal,
            "dumpable": libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0),
            "no_new_privileges": libc::prctl(libc::PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0),
            "capabilities": capabilities,
            "ambient": ambient,
            "chroot": outcome(libc::chroot(c"/".as_ptr()) as _),
            "new_namespace": outcome(libc::unshare(libc::CLONE_NEWUTS) as _),
            "signal_host": outcome(libc::kill(libc::getppid(), 0) as _),
            "uid": libc::getuid(),
            "gid": libc::getgid(),
            "descriptors": (3..64)
                .filter(|&fd| libc::fcntl(fd, libc::F_GETFD) != -1)
                .collect::<Vec<_>>(),
        })
    };
    let namespace = |name: &str| {
        std::fs::read_link(format!("/proc/self/ns/{name}"))
            .map(|link| link.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let namespaces = json!({
        "user": namespace("user"),
        "net": namespace("net"),
        "ipc": namespace("ipc"),
        "uts": namespace("uts"),
    });
    // The descriptor limit leaves no room for a fourth. stderr is /dev/null,
    // so its slot is the one the attempts below can use.
    // SAFETY: closes a descriptor nothing else in the worker uses.
    unsafe { libc::close(2) };
    json!({
        "applied": applied,
        "facts": facts,
        "namespaces": namespaces,
        "directory": open(c"/", libc::O_RDONLY | libc::O_DIRECTORY),
        "file": open(c"/proc/self/exe", libc::O_RDONLY),
        "write": open(c"/dev/null", libc::O_WRONLY),
        "tcp": loopback(libc::SOCK_STREAM, true),
        "udp": loopback(libc::SOCK_DGRAM, false),
        "interfaces": interfaces(),
        "executable_memory": executable_memory(),
    })
}

#[test]
fn a_fresh_worker_reports_its_layers_and_the_host_logs_them() {
    let (log, _guard) = crate::telemetry::capture::Capture::start();
    let layers = isolation().unwrap();
    report_isolation();
    let events = log.named("plugin.isolation");
    assert_eq!(events.len(), 1);
    let missing = layers.missing();
    if missing.is_empty() {
        assert_eq!(events[0]["outcome"], "full");
    } else {
        assert_eq!(events[0]["outcome"], "reduced");
        assert_eq!(events[0]["reason"], missing.join(","));
    }
    log.assert_safe(&[]);
    assert!(layers.to_string().starts_with("seccomp"));
}

/// The filter refuses nearly everything first, so it hides whether the
/// layers behind it work. This asks a worker without the filter. A layer the
/// worker reports must block. A layer this host does not offer must be
/// reported as missing: the worker is then still in the host's namespace,
/// and without Landlock the same file probes succeed, which shows that the
/// probes can tell the difference. The test passes on a host without any
/// optional layer and prints which ones it exercised.
#[test]
fn every_reported_layer_blocks_without_the_filter_in_front() {
    let timer = Deadline {
        end: Instant::now() + WALL,
        cancelled: &AtomicBool::new(false),
    };
    let reply = timer.exchange(RUN, "layers", b"null").unwrap();
    let [VERSION, 0, body @ ..] = reply.as_slice() else {
        panic!("the worker did not report")
    };
    let report: Value = serde_json::from_slice(body).unwrap();
    let applied: Isolation = serde_json::from_value(report["applied"].clone()).unwrap();
    // The same layers as a worker with the filter on.
    assert_eq!(applied, isolation().unwrap());
    let host = |file: &str| std::fs::read_to_string(file).unwrap().trim().to_owned();

    // Not optional: these hold on every kernel.
    let facts = &report["facts"];
    assert_eq!(facts["parent_death_signal"], libc::SIGKILL);
    assert_eq!(facts["dumpable"], 0);
    assert_eq!(facts["no_new_privileges"], 1);
    assert_eq!(facts["capabilities"], json!([0, 0, 0, 0, 0, 0]));
    assert_eq!(facts["ambient"], 0);
    assert_eq!(facts["chroot"], libc::EPERM);
    assert_eq!(facts["new_namespace"], libc::EPERM);
    assert_eq!(facts["descriptors"], json!([]));

    let mut exercised = vec!["capability drop".to_owned()];
    let mut skipped = Vec::new();
    for (name, active) in [
        ("user", applied.user_namespace),
        ("net", applied.network_namespace),
        ("ipc", applied.ipc_namespace),
        ("uts", applied.uts_namespace),
    ] {
        let own = std::fs::read_link(format!("/proc/self/ns/{name}")).unwrap();
        let workers = report["namespaces"][name].as_str().unwrap();
        assert!(workers.starts_with(name), "{report}");
        assert_eq!(workers != own.to_string_lossy(), active, "{name}: {report}");
        if active {
            exercised.push(format!("{name} namespace"));
        } else {
            skipped.push(format!("{name} namespace"));
        }
    }
    if applied.user_namespace {
        // Nothing is mapped, so the worker is the overflow user and group.
        assert_eq!(
            facts["uid"].to_string(),
            host("/proc/sys/kernel/overflowuid")
        );
        assert_eq!(
            facts["gid"].to_string(),
            host("/proc/sys/kernel/overflowgid")
        );
    }
    if applied.network_namespace {
        // Only a loopback interface that is down: no route, even to itself.
        assert_eq!(report["interfaces"], json!({ "lo": false }), "{report}");
        assert_eq!(report["udp"], json!([0, 0, libc::ENETUNREACH]), "{report}");
    }

    let denied = json!(libc::EACCES);
    if applied.landlock > 0 {
        assert_eq!(report["directory"], denied, "{report}");
        assert_eq!(report["file"], denied, "{report}");
        assert_eq!(report["write"], denied, "{report}");
        exercised.push(format!("Landlock ABI {} files", applied.landlock));
    } else {
        assert_eq!(report["directory"], 0, "{report}");
        assert_eq!(report["file"], 0, "{report}");
        assert_eq!(report["write"], 0, "{report}");
        skipped.push("Landlock".to_owned());
    }
    if applied.landlock >= 4 {
        assert_eq!(report["tcp"], json!([0, libc::EACCES, libc::EACCES]));
        exercised.push("Landlock TCP".to_owned());
    } else {
        skipped.push("Landlock TCP".to_owned());
    }
    if applied.landlock >= 6 {
        assert_eq!(facts["signal_host"], libc::EPERM, "{report}");
        exercised.push("Landlock signal scope".to_owned());
    } else {
        skipped.push("Landlock signal scope".to_owned());
    }
    let attempts: Vec<i32> = serde_json::from_value(report["executable_memory"].clone()).unwrap();
    if applied.exec_lock {
        // The first two attempts ask for memory that is executable but not
        // writable, which the lock allows for a new mapping.
        assert_eq!(attempts[2..], [libc::EACCES; 3], "{report}");
        exercised.push("executable memory lock".to_owned());
    } else {
        skipped.push("executable memory lock".to_owned());
    }
    println!(
        "layers probed without the filter on this host: {}; not offered here: {}",
        exercised.join(", "),
        if skipped.is_empty() {
            "none".to_owned()
        } else {
            skipped.join(", ")
        }
    );
}

/// Process ids whose parent is `parent`, from procfs.
fn children(parent: u32) -> Vec<u32> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        if state(pid).is_some_and(|(_, ppid)| ppid == parent) {
            found.push(pid);
        }
    }
    found
}

/// A process's state letter and parent, or `None` once it is gone.
fn state(pid: u32) -> Option<(char, u32)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name is in parentheses and may itself contain them.
    let mut fields = stat.rsplit_once(')')?.1.split_ascii_whitespace();
    Some((fields.next()?.chars().next()?, fields.next()?.parse().ok()?))
}

/// The host is killed while its worker waits without using any processor
/// time and without reading its pipes, so only the parent-death signal can
/// end the worker. It was armed before the namespace and capability changes
/// and has to survive them.
#[test]
fn a_worker_does_not_outlive_its_host() {
    struct Kill(u32);
    impl Drop for Kill {
        fn drop(&mut self) {
            // SAFETY: a plain signal to a worker this test started. The
            // parked worker would otherwise stay if the assertion fails.
            unsafe { libc::kill(self.0 as libc::pid_t, libc::SIGKILL) };
        }
    }
    let mut host = Command::new("/proc/self/exe");
    host.env_clear()
        .env("TEST_HOST", "1")
        .args(["--exact", "plugins::process::child"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut host = Reap(host.spawn().unwrap());
    let started = Instant::now();
    // Syscall filters on a process. The test run may itself be under one.
    let filters = |pid: u32| {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let count = status
            .lines()
            .find_map(|l| l.strip_prefix("Seccomp_filters:"))?;
        count.trim().parse::<u32>().ok()
    };
    let own = filters(std::process::id()).unwrap();
    // Wait until the worker has its filter on, which is the last step.
    let worker = loop {
        let jailed = children(host.0.id())
            .into_iter()
            .find(|&pid| filters(pid).is_some_and(|count| count > own));
        if let Some(pid) = jailed {
            break Kill(pid);
        }
        assert!(started.elapsed() < WALL, "the host started no worker");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(state(worker.0).map(|s| s.1), Some(host.0.id()));
    host.0.kill().unwrap();
    host.0.wait().unwrap();
    let killed = Instant::now();
    // Gone, or a zombie that waits for its new parent to collect it.
    while state(worker.0).is_some_and(|(letter, _)| letter != 'Z') {
        assert!(
            killed.elapsed() < Duration::from_secs(5),
            "the worker outlived its host"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // Nothing is left to stop, and the process id may be reused.
    std::mem::forget(worker);
}
