//! The manager against a fake QEMU.
//!
//! The fake is this test binary, started through a small shell script as if
//! it were QEMU. It runs [`fake_qemu`], which binds the QMP and guest daemon
//! sockets in its working directory (the runtime directory), answers QMP and
//! serves the real `hoot-guestd` daemon, or fails or hangs on request. It runs
//! under the same cgroup step and Landlock confinement a real QEMU gets.
use super::*;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
};

use hoot_guestd::{Daemon, DaemonConfig};

pub(crate) struct Dir(pub(crate) PathBuf);
impl Dir {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("hoot-manager-{tag}-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Not a test: the fake QEMU's entry point. Does nothing in a normal run.
#[test]
fn fake_qemu() {
    let Ok(mode) = std::env::var("HOOT_FAKE_QEMU") else {
        return;
    };
    if mode == "fail" {
        eprintln!("qemu-system-x86_64: cannot open the kernel image");
        std::process::exit(1);
    }
    let qmp = UnixListener::bind("qmp.sock").unwrap();
    let guestd = UnixListener::bind("guestd.sock").unwrap();
    fs::write("console.log", "fake guest\n").unwrap();
    std::thread::spawn(move || {
        for stream in qmp.incoming() {
            let mut stream = stream.unwrap();
            stream
                .write_all(b"{\"QMP\":{\"version\":{},\"capabilities\":[]}}\n")
                .unwrap();
            let reader = BufReader::new(stream.try_clone().unwrap());
            for line in reader.lines() {
                let line = line.unwrap_or_default();
                let _ = stream.write_all(b"{\"return\":{}}\n");
                if line.contains("\"quit\"") {
                    std::process::exit(0);
                }
            }
        }
    });
    if mode == "hang" {
        // Accepts the host but never answers its hello.
        let mut held = vec![];
        for stream in guestd.incoming() {
            held.push(stream);
        }
        return;
    }
    let workspace = std::env::current_dir().unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async move {
            guestd.set_nonblocking(true).unwrap();
            let guestd = tokio::net::UnixListener::from_std(guestd).unwrap();
            let daemon = Daemon::new(DaemonConfig {
                workspace,
                ..DaemonConfig::default()
            });
            loop {
                let (stream, _) = guestd.accept().await.unwrap();
                daemon.serve(stream).await;
            }
        });
}

pub(crate) struct Fixture {
    pub(crate) base: Dir,
    _bin: Dir,
    _image: Dir,
    pub(crate) cgroups: Dir,
    config: Config,
}

/// A configuration whose "QEMU" is a script that starts [`fake_qemu`] in
/// the given mode.
pub(crate) fn fixture(mode: &str) -> Option<Fixture> {
    if super::super::confine::landlock_abi() < super::super::confine::MIN_ABI {
        eprintln!("skipped: the manager confines QEMU with Landlock, which this kernel lacks");
        return None;
    }
    let (base, bin, image, cgroups) = (
        Dir::new("runtime"),
        Dir::new("bin"),
        Dir::new("image"),
        Dir::new("cgroups"),
    );
    let exe = std::env::current_exe().unwrap();
    let script = bin.0.join("qemu-system-x86_64");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nexec env HOOT_FAKE_QEMU={mode} {} --exact sandbox::manager::tests::fake_qemu --nocapture --test-threads=1\n",
            exe.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    for file in ["vmlinuz", "rootfs.ext4", "initrd.img"] {
        fs::write(image.0.join(file), b"").unwrap();
    }
    let limits = Limits {
        vcpus: 1,
        memory_mib: 256,
        workspace_bytes: 4 << 20,
    };
    let config = Config {
        qemu: script,
        image: Image {
            kernel: image.0.join("vmlinuz"),
            root: image.0.join("rootfs.ext4"),
            initrd: Some(image.0.join("initrd.img")),
            init: "/usr/lib/hoot/init".into(),
            cmdline: Some("console=hvc0 root=/dev/vda ro panic=-1".into()),
        },
        runtime: base.0.clone(),
        limits,
        capacity: Capacity::for_vms(3, &limits),
        boot_timeout: Duration::from_secs(20),
        kvm: "/dev/null".into(),
        extra_read_exec: vec![
            bin.0.clone(),
            exe.clone(),
            "/bin".into(),
            exe.parent().unwrap().to_owned(),
        ],
    };
    Some(Fixture {
        base,
        _bin: bin,
        _image: image,
        cgroups,
        config,
    })
}

pub(crate) fn manager(fixture: &Fixture) -> Arc<Manager> {
    Manager::for_tests(
        fixture.config.clone(),
        Some(Tree::fake(&fixture.cgroups.0)),
        Accel::TcgPlumbingOnly,
    )
    .unwrap()
}

fn job() -> JobId {
    JobId::new("job-1").unwrap()
}

pub(crate) fn empty(dir: &Path) -> bool {
    fs::read_dir(dir).unwrap().next().is_none()
}

#[tokio::test]
async fn boots_answers_and_tears_down_two_isolated_guests() {
    let Some(fixture) = fixture("ok") else { return };
    let manager = manager(&fixture);
    let a = manager
        .boot(manager.reserve().unwrap(), "guest-a", job())
        .await
        .unwrap();
    let b = manager
        .boot(
            manager.reserve().unwrap(),
            "guest-b",
            JobId::new("job-2").unwrap(),
        )
        .await
        .unwrap();
    assert_eq!((a.id(), b.id()), ("guest-a", "guest-b"));
    assert_eq!(manager.held().unwrap(), ["guest-a", "guest-b"]);
    // Two guests may not share an id.
    assert!(
        manager
            .boot(manager.reserve().unwrap(), "guest-a", job())
            .await
            .is_err()
    );
    assert!(a.client().ping().await.is_ok());
    assert!(b.client().ping().await.is_ok());
    assert_eq!(manager.usage().vms, 2);
    // Each QEMU joined its own group before executing.
    for guest in [&a, &b] {
        let procs = fixture
            .cgroups
            .0
            .join(format!("vm-{}", guest.id()))
            .join("cgroup.procs");
        assert_eq!(fs::read_to_string(procs).unwrap(), "0\n");
    }
    assert!(a.boot_time() > Duration::ZERO);
    // Stopping from two tasks at once stops the guest exactly once.
    let (first, second) = tokio::join!(a.stop(), a.stop());
    let stops: Vec<_> = [first.unwrap(), second.unwrap()]
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(stops, [Stop::Quit]);
    assert_eq!(b.stop().await.unwrap(), Some(Stop::Quit));
    drop((a, b));
    assert_eq!(manager.usage(), Usage::default());
    assert!(empty(&fixture.base.0), "runtime files left behind");
    assert!(empty(&fixture.cgroups.0), "cgroups left behind");
}

#[tokio::test]
async fn exhausted_capacity_refuses_before_spawning() {
    let Some(mut fixture) = fixture("ok") else {
        return;
    };
    fixture.config.capacity.max_vms = 1;
    let manager = manager(&fixture);
    let first = manager.reserve().unwrap();
    assert_eq!(
        manager.reserve().unwrap_err(),
        Refusal::TooManyGuests { limit: 1 }
    );
    drop(first);
    assert!(manager.reserve().is_ok());

    let limits = fixture.config.limits;
    fixture.config.capacity = Capacity {
        max_vms: 4,
        memory_mib: u64::from(limits.memory_mib),
        storage_bytes: u64::MAX,
    };
    let manager =
        super::Manager::for_tests(fixture.config.clone(), None, Accel::TcgPlumbingOnly).unwrap();
    assert!(matches!(
        manager.reserve().unwrap_err(),
        Refusal::Memory { .. }
    ));

    fixture.config.capacity = Capacity {
        max_vms: 4,
        memory_mib: u64::MAX,
        storage_bytes: limits.workspace_bytes,
    };
    let manager =
        super::Manager::for_tests(fixture.config.clone(), None, Accel::TcgPlumbingOnly).unwrap();
    let refusal = manager.reserve().unwrap_err();
    assert!(matches!(refusal, Refusal::Storage { .. }));
    assert!(refusal.to_string().contains("MiB of disk"));
    assert_eq!(manager.usage(), Usage::default());
    assert!(empty(&fixture.base.0));
}

#[tokio::test]
async fn a_failed_qemu_releases_everything_and_reports_why() {
    let Some(fixture) = fixture("fail") else {
        return;
    };
    let manager = manager(&fixture);
    let error = manager
        .boot(manager.reserve().unwrap(), "guest-x", job())
        .await
        .unwrap_err();
    let text = format!("{error:#}");
    assert!(
        text.contains("QEMU exited before the guest was ready"),
        "{text}"
    );
    assert!(text.contains("cannot open the kernel image"), "{text}");
    assert_eq!(manager.usage(), Usage::default());
    assert!(empty(&fixture.base.0));
    assert!(empty(&fixture.cgroups.0));
}

#[tokio::test]
async fn a_hung_guest_is_stopped_at_the_boot_deadline() {
    let Some(mut fixture) = fixture("hang") else {
        return;
    };
    fixture.config.boot_timeout = Duration::from_secs(3);
    let manager = manager(&fixture);
    let begun = Instant::now();
    let error = manager
        .boot(manager.reserve().unwrap(), "guest-x", job())
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("did not complete its handshake"),
        "{error:#}"
    );
    // The deadline, plus QMP quit, and no more.
    assert!(begun.elapsed() < Duration::from_secs(10));
    assert_eq!(manager.usage(), Usage::default());
    assert!(empty(&fixture.base.0));
    assert!(empty(&fixture.cgroups.0));
}

#[tokio::test]
async fn leftovers_from_an_earlier_hoot_are_listed_and_reaped() {
    let Some(fixture) = fixture("ok") else { return };
    let manager = manager(&fixture);
    // What a Hoot that died mid-run leaves: a runtime directory with a disk
    // and sockets, and a cgroup.
    let runtime = Runtime::create(&fixture.base.0, "left-1", 1 << 20).unwrap();
    fs::write(runtime.dir().join("qmp.sock"), b"").unwrap();
    std::mem::forget(runtime);
    let group = Tree::fake(&fixture.cgroups.0)
        .create(
            "left-2",
            GroupLimits {
                vcpus: 1,
                memory_mib: 64,
            },
        )
        .unwrap();
    std::mem::forget(group);
    assert_eq!(manager.held().unwrap(), ["left-1", "left-2"]);
    for id in manager.held().unwrap() {
        manager.reap(&id).unwrap();
    }
    assert!(manager.held().unwrap().is_empty());
    assert!(empty(&fixture.base.0) && empty(&fixture.cgroups.0));
    assert!(manager.reap("../etc").is_err());
}

#[test]
fn configuration_comes_from_the_environment_with_safe_defaults() {
    let settings = super::super::readiness::Settings::from_env(|_| None);
    // Without a verified image there is no configuration at all.
    assert!(Config::from_env(&settings, |_| None).is_err());
    let limits = Limits::default();
    assert_eq!(
        (limits.vcpus, limits.memory_mib, limits.workspace_bytes),
        (2, 2048, 8 << 30)
    );
    let capacity = Capacity::for_vms(2, &limits);
    assert_eq!(capacity.memory_mib, 2 * (2048 + cgroup::QEMU_OVERHEAD_MIB));
    assert_eq!(
        capacity.storage_bytes,
        2 * ((8 << 30) + RUNTIME_OVERHEAD_BYTES)
    );
    let get = |name: &str| (name == "HOOT_SANDBOX_VCPUS").then(|| OsString::from("four"));
    assert!(number(&get, "HOOT_SANDBOX_VCPUS", 2u8).is_err());
}
