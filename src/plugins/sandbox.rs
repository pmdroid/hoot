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

/// Every layer except the syscall filter, in the order the kernel needs.
fn confine(parent: u32) -> io::Result<Isolation> {
    let failed = || Err(io::Error::last_os_error());
    // SAFETY: single-threaded, before reading stdin. Every call changes only
    // this process. Both pipes are private and stderr goes to /dev/null.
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
    }
    let layers = Isolation {
        exec_lock: lock_memory()?,
    };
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
            return failed();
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
