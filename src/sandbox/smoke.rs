//! The KVM smoke test: boot a throwaway microVM, check what it can see,
//! then shut it down gracefully, by QMP and by force, and check that nothing
//! is left behind.
//!
//! It does nothing unless `HOOT_SANDBOX_SMOKE=1`, so ordinary test runs and
//! CI without KVM pass it. `make test-kvm` runs it; docs/sandbox.md has the
//! full procedure and the variables:
//!
//! - `HOOT_SANDBOX_GUEST`: the directory scripts/sandbox/build-smoke-guest.sh
//!   wrote, holding `vmlinuz` and `root.img`.
//! - `HOOT_SANDBOX_QEMU`: QEMU, by default `/usr/bin/qemu-system-x86_64`.
//! - `HOOT_SANDBOX_RUNTIME`: a private base directory for runtimes, by
//!   default one under the system temporary directory.
//! - `HOOT_SANDBOX_SMOKE_TCG=1`: boot with software emulation to check the
//!   plumbing on a machine without KVM. The report says so, and it is never
//!   evidence of KVM behavior or timing.
use std::{
    collections::BTreeMap,
    env, fs,
    io::Write,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use super::{
    confine::{Confinement, Paths},
    qemu::{self, Accel, ChildSetup, Image, Launch, Limits, Runtime, Stop, Vm},
    qmp::Qmp,
};

const WORKSPACE_BYTES: u64 = 64 << 20;

struct Setup {
    accel: Accel,
    launch: Launch,
    base: PathBuf,
    ready_within: Duration,
}

fn setup() -> Option<Setup> {
    if env::var("HOOT_SANDBOX_SMOKE").as_deref() != Ok("1") {
        eprintln!("sandbox smoke test skipped: set HOOT_SANDBOX_SMOKE=1 (see docs/sandbox.md)");
        return None;
    }
    let guest = PathBuf::from(env::var("HOOT_SANDBOX_GUEST").expect("set HOOT_SANDBOX_GUEST"));
    let tcg = env::var("HOOT_SANDBOX_SMOKE_TCG").as_deref() == Ok("1");
    let accel = if tcg {
        Accel::TcgPlumbingOnly
    } else {
        Accel::Kvm
    };
    let base = env::var_os("HOOT_SANDBOX_RUNTIME").map_or_else(
        || env::temp_dir().join(format!("hoot-sandbox-smoke-{}", unsafe { libc::geteuid() })),
        PathBuf::from,
    );
    qemu::prepare_base(&base).unwrap();
    Some(Setup {
        accel,
        launch: Launch {
            qemu: env::var_os("HOOT_SANDBOX_QEMU")
                .map_or_else(|| "/usr/bin/qemu-system-x86_64".into(), PathBuf::from),
            image: Image {
                kernel: guest.join("vmlinuz"),
                root: guest.join("root.img"),
                initrd: None,
                init: "/init".into(),
                cmdline: None,
            },
            limits: Limits {
                vcpus: 2,
                memory_mib: 512,
                workspace_bytes: WORKSPACE_BYTES,
            },
            guest_params: vec![],
            runtimes: None,
            outbound: false,
        },
        base,
        // Software emulation boots several times slower.
        ready_within: Duration::from_secs(if tcg { 60 } else { 30 }),
    })
}

/// Polls the console log until the guest reports readiness, and returns its
/// report lines keyed by their first word.
async fn wait_ready(vm: &mut Vm, within: Duration) -> BTreeMap<String, String> {
    let console = vm.runtime().console();
    let deadline = Instant::now() + within;
    loop {
        let text = fs::read_to_string(&console).unwrap_or_default();
        let report: BTreeMap<_, _> = text
            .lines()
            .filter_map(|line| line.strip_prefix("HOOT-SMOKE "))
            .map(|line| {
                let (key, value) = line.split_once(' ').unwrap_or((line, ""));
                (key.to_owned(), value.trim().to_owned())
            })
            .collect();
        if report.contains_key("ready") {
            return report;
        }
        assert!(
            !vm.has_exited().unwrap(),
            "QEMU exited before the guest was ready; QEMU said: {}\nconsole:\n{text}",
            qemu::qemu_errors(vm.runtime())
        );
        assert!(
            Instant::now() < deadline,
            "guest not ready within {within:?}; QEMU said: {}\nconsole:\n{text}",
            qemu::qemu_errors(vm.runtime())
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn host_line(command: &str, args: &[&str]) -> String {
    std::process::Command::new(command)
        .args(args)
        .output()
        .map(|out| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .unwrap_or("")
                .to_owned()
        })
        .unwrap_or_else(|error| format!("unavailable ({error})"))
}

fn sha256(path: &Path) -> String {
    use sha2::{Digest, Sha256};
    let bytes = fs::read(path).unwrap();
    format!("{:x}", Sha256::digest(bytes))
}

/// The cgroup v2 controllers available in this process's own cgroup, which
/// a delegated service unit lists.
fn cgroup_controllers() -> String {
    let Ok(own) = fs::read_to_string("/proc/self/cgroup") else {
        return "unavailable".into();
    };
    let Some(path) = own.lines().find_map(|line| line.strip_prefix("0::")) else {
        return "no cgroup v2 hierarchy".into();
    };
    fs::read_to_string(format!("/sys/fs/cgroup{}/cgroup.controllers", path.trim()))
        .map(|text| format!("{} ({})", text.trim(), path.trim()))
        .unwrap_or_else(|error| format!("unreadable ({error})"))
}

fn remaining(base: &Path) -> Vec<String> {
    fs::read_dir(base)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

#[tokio::test]
async fn microvm_boots_offline_and_tears_down() {
    let Some(setup) = setup() else { return };
    let mut report = vec![];
    match setup.accel {
        Accel::Kvm => qemu::require_kvm(Path::new(qemu::KVM_DEVICE)).unwrap(),
        Accel::TcgPlumbingOnly => {
            report.push("ACCELERATOR: TCG plumbing check only. Not KVM evidence.".to_owned());
        }
    }
    report.push(format!("host kernel: {}", host_line("uname", &["-srm"])));
    report.push(format!(
        "account: uid {} gid {}",
        unsafe { libc::geteuid() },
        unsafe { libc::getegid() }
    ));
    report.push(format!("cgroup v2 controllers: {}", cgroup_controllers()));
    report.push(format!("runtime base: {}", setup.base.display()));
    report.push(format!(
        "qemu binary: {} {}",
        setup.launch.qemu.display(),
        host_line(setup.launch.qemu.to_str().unwrap(), &["--version"])
    ));
    for firmware in ["/usr/share/qemu/qboot.rom", "/usr/share/seabios/qboot.rom"] {
        if Path::new(firmware).exists() {
            report.push(format!(
                "firmware: {firmware} sha256 {}",
                sha256(Path::new(firmware))
            ));
        }
    }
    report.push(format!(
        "guest: kernel sha256 {} root sha256 {}",
        sha256(&setup.launch.image.kernel),
        sha256(&setup.launch.image.root)
    ));

    // 1. Boot, inspect, shut down from inside the guest.
    let runtime = Runtime::create(&setup.base, "smoke-graceful", WORKSPACE_BYTES).unwrap();
    let console = runtime.console();
    let guestd = runtime.guestd();
    let qmp_path = runtime.qmp();
    let mut vm = setup.launch.spawn(setup.accel, runtime).unwrap();
    let guest = wait_ready(&mut vm, setup.ready_within).await;
    let ready = vm.started().elapsed();
    let peak = vm.peak_memory_kib();
    // A guest whose init exits makes QEMU quit and remove its sockets.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        !vm.has_exited().unwrap(),
        "QEMU exited before the host connected; QEMU said: {}\nconsole:\n{}",
        qemu::qemu_errors(vm.runtime()),
        fs::read_to_string(&console).unwrap_or_default()
    );
    report.push(format!("guest kernel: {}", guest["kernel"]));
    report.push(format!("time to guest readiness: {ready:?}"));
    report.push(format!(
        "QEMU peak resident memory: {} KiB",
        peak.unwrap_or(0)
    ));
    report.push(format!("guest view: {guest:?}"));

    assert_eq!(guest["links"], "lo", "the guest has a network card");
    assert_eq!(guest["loopback"], "ok");
    assert_eq!(guest["routes"], "0");
    assert_eq!(guest["external"], "unreachable");
    // Only two block devices and the serial bus: no net (1), 9p (9),
    // virtio-fs (0x1a) or vsock (0x13) device exists.
    assert_eq!(guest["virtio"], "0x0002 0x0002 0x0003");
    // The only named port is the daemon's. QMP has no guest-side device.
    let mut ports = guest["ports"].split_whitespace().collect::<Vec<_>>();
    ports.sort_unstable();
    assert_eq!(
        ports,
        [qemu::GUESTD_PORT, hoot_sandbox_protocol::preview::PORT]
    );
    assert!(!guest["mounts"].contains("9p") && !guest["mounts"].contains("virtiofs"));
    assert_eq!(guest["root"], "readonly");
    assert_eq!(guest["workspace"], format!("writable {WORKSPACE_BYTES}"));

    let mut qmp = Qmp::connect(&qmp_path).await.unwrap();
    report.push(format!("qmp version: {}", qmp.version().await.unwrap()));
    assert_eq!(qmp.status().await.unwrap(), "running");
    drop(qmp);

    let mut port = UnixStream::connect(&guestd).unwrap();
    port.write_all(b"shutdown\n").unwrap();
    let begun = Instant::now();
    assert_eq!(
        vm.stop(Duration::from_secs(30)).await.unwrap(),
        Stop::Exited
    );
    report.push(format!("graceful shutdown: {:?}", begun.elapsed()));
    assert!(
        remaining(&setup.base).is_empty(),
        "runtime files left behind"
    );

    // 2. A guest that ignores the host is stopped with QMP quit.
    let mut launch = setup.launch.clone();
    launch.guest_params = vec![("smoke".into(), "hang".into())];
    let runtime = Runtime::create(&setup.base, "smoke-hang", WORKSPACE_BYTES).unwrap();
    let mut vm = launch.spawn(setup.accel, runtime).unwrap();
    wait_ready(&mut vm, setup.ready_within).await;
    let begun = Instant::now();
    assert_eq!(vm.stop(Duration::from_secs(2)).await.unwrap(), Stop::Quit);
    report.push(format!("forced timeout (QMP quit): {:?}", begun.elapsed()));
    assert!(
        remaining(&setup.base).is_empty(),
        "runtime files left behind"
    );

    // 3. A QEMU that cannot answer QMP is killed.
    let runtime = Runtime::create(&setup.base, "smoke-frozen", WORKSPACE_BYTES).unwrap();
    let mut vm = launch.spawn(setup.accel, runtime).unwrap();
    wait_ready(&mut vm, setup.ready_within).await;
    let pid = vm.pid() as libc::pid_t;
    // The process exists until stop() reaps it.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
    let begun = Instant::now();
    assert_eq!(vm.stop(Duration::from_secs(1)).await.unwrap(), Stop::Killed);
    report.push(format!("frozen QEMU killed: {:?}", begun.elapsed()));
    assert!(
        remaining(&setup.base).is_empty(),
        "runtime files left behind"
    );
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "QEMU still running"
    );

    // 4. The same guest boots with the Landlock confinement the manager
    //    gives every QEMU.
    let runtime = Runtime::create(&setup.base, "smoke-confined", WORKSPACE_BYTES).unwrap();
    let image = [
        setup.launch.image.kernel.as_path(),
        setup.launch.image.root.as_path(),
    ];
    let paths = Paths::for_qemu(
        &fs::canonicalize(&setup.launch.qemu).unwrap(),
        &image,
        runtime.dir(),
        // Software emulation has no KVM device to allow.
        Path::new(match setup.accel {
            Accel::Kvm => qemu::KVM_DEVICE,
            Accel::TcgPlumbingOnly => "/dev/null",
        }),
    );
    let confinement = Confinement::prepare(&paths).unwrap();
    report.push(format!("Landlock ABI: {}", confinement.abi()));
    let child = ChildSetup {
        cgroup_procs: -1,
        landlock: confinement.raw(),
    };
    let mut vm = setup
        .launch
        .spawn_with(setup.accel, runtime, Some(child))
        .unwrap();
    drop(confinement);
    let begun = Instant::now();
    let confined = wait_ready(&mut vm, setup.ready_within).await;
    report.push(format!("confined QEMU ready: {:?}", begun.elapsed()));
    assert_eq!(confined["links"], "lo");
    assert_eq!(vm.stop(Duration::from_secs(1)).await.unwrap(), Stop::Quit);
    assert!(
        remaining(&setup.base).is_empty(),
        "runtime files left behind"
    );

    eprintln!("\nsandbox smoke report\n  {}\n", report.join("\n  "));
}
