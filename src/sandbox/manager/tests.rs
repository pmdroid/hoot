//! The manager against the fake QEMU in [`crate::sandbox::testing`].
use super::*;
use crate::sandbox::testing::{empty, fixture, job, manager};
use std::fs;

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
    let cache = fixture.base.0.join(crate::sandbox::provision::CACHE_DIR);
    fs::create_dir(&cache).unwrap();
    assert!(manager.held().unwrap().is_empty());
    assert!(cache.exists());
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

#[tokio::test]
async fn a_guests_use_comes_from_its_cgroup_and_its_disk() {
    let Some(fixture) = fixture("ok") else { return };
    let manager = manager(&fixture);
    let guest = manager
        .boot(manager.reserve().unwrap(), "guest-a", job())
        .await
        .unwrap();
    let group = fixture.cgroups.0.join("vm-guest-a");
    fs::write(
        group.join("cpu.stat"),
        "usage_usec 2500000\nuser_usec 2000000\nsystem_usec 500000\n",
    )
    .unwrap();
    fs::write(group.join("memory.current"), "268435456\n").unwrap();
    let used = manager.measure("guest-a");
    assert_eq!(used.vcpus, 1);
    assert_eq!(used.cpu_usec, Some(2_500_000));
    assert_eq!(used.memory_bytes, Some(256 << 20));
    assert_eq!(used.memory_limit_bytes, 512 << 20);
    // The disk is sparse, so a new workspace takes almost nothing.
    let before = used.disk_bytes.unwrap();
    assert!(before < 1 << 20, "{before}");
    let disk = fixture.base.0.join("guest-a").join("workspace.img");
    let mut file = fs::OpenOptions::new().write(true).open(disk).unwrap();
    std::io::Write::write_all(&mut file, &vec![1; 2 << 20]).unwrap();
    file.sync_all().unwrap();
    assert!(manager.measure("guest-a").disk_bytes.unwrap() >= before + (2 << 20));
    assert_eq!(used.disk_limit_bytes, 4 << 20);
    guest.stop().await.unwrap();
    // A guest that is gone has no figures.
    let gone = manager.measure("guest-a");
    assert_eq!(
        (gone.cpu_usec, gone.memory_bytes, gone.disk_bytes),
        (None, None, None)
    );
}
