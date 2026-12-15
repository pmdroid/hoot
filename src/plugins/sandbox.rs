use std::io;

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
    let ret = |value| instruction((libc::BPF_RET | libc::BPF_K) as u16, 0, 0, value);
    // seccomp_data starts with the syscall number and audit architecture.
    let mut rules = vec![
        load(4),
        equal(ARCH, 1, 0),
        ret(libc::SECCOMP_RET_KILL_PROCESS),
        load(0),
    ];
    for nr in [
        libc::SYS_read,
        libc::SYS_write,
        libc::SYS_exit,
        libc::SYS_exit_group,
        libc::SYS_brk,
        libc::SYS_mmap,
        libc::SYS_munmap,
        libc::SYS_mremap,
        libc::SYS_mprotect,
        libc::SYS_madvise,
        libc::SYS_clock_gettime,
        libc::SYS_futex,
        libc::SYS_getrandom,
        libc::SYS_rt_sigaction,
        libc::SYS_rt_sigreturn,
    ] {
        rules.extend([equal(nr as u32, 0, 1), ret(libc::SECCOMP_RET_ALLOW)]);
    }
    rules.push(ret(libc::SECCOMP_RET_ERRNO | libc::EPERM as u32));
    rules
}

pub(super) fn restrict(parent: u32) -> io::Result<()> {
    let mut rules = filter();
    let program = libc::sock_fprog {
        len: rules.len() as u16,
        filter: rules.as_mut_ptr(),
    };
    let failed = || Err(io::Error::last_os_error());
    // Single-threaded, before reading stdin. The kernel copies the filter
    // synchronously. Both pipes are private and stderr goes to /dev/null.
    unsafe {
        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0
            || parent == 0
            || libc::getppid() as u32 != parent
            || libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0
            || libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32) != 0
            || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
        {
            return failed();
        }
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
            if libc::setrlimit(resource, &limit) != 0 {
                return failed();
            }
        }
        if libc::prctl(
            libc::PR_SET_SECCOMP,
            libc::SECCOMP_MODE_FILTER,
            &program,
            0,
            0,
        ) != 0
        {
            return failed();
        }
    }
    Ok(())
}
