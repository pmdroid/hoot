//! A fake QEMU for tests of the sandbox manager and the suites built on it.
//!
//! The fake is this test binary, started through a small shell script as if
//! it were QEMU. It runs [`fake_qemu`], which binds the QMP and guest daemon
//! sockets in its working directory (the runtime directory), answers QMP and
//! serves the real `hoot-guestd` daemon, or fails or hangs on request. It runs
//! under the same cgroup step and Landlock confinement a real QEMU gets.
use super::{
    cgroup::Tree,
    manager::{Capacity, Config, Manager},
    qemu::{Accel, Image, Limits},
};
use hoot_sandbox_protocol::JobId;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use hoot_guestd::{Daemon, DaemonConfig};

pub(crate) struct Dir(pub(crate) PathBuf);
impl Dir {
    pub(crate) fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("hoot-sandbox-{tag}-{}", uuid::Uuid::new_v4()));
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
    // Commands run on this host, in a workspace inside the runtime
    // directory, so teardown deletes what they wrote.
    let workspace = std::env::current_dir().unwrap().join("workspace");
    fs::create_dir(&workspace).unwrap();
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
    pub(crate) config: Config,
}

/// A configuration whose "QEMU" is a script that starts [`fake_qemu`] in
/// the given mode.
pub(crate) fn fixture(mode: &str) -> Option<Fixture> {
    if super::confine::landlock_abi() < super::confine::MIN_ABI {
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
            "#!/bin/sh\nexec env HOOT_FAKE_QEMU={mode} {} --exact sandbox::testing::fake_qemu --nocapture --test-threads=1\n",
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

pub(crate) fn job() -> JobId {
    JobId::new("job-1").unwrap()
}

pub(crate) fn empty(dir: &Path) -> bool {
    fs::read_dir(dir).unwrap().next().is_none()
}
