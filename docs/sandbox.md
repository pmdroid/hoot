# Disposable sandboxes

Hoot is gaining an offline scratch sandbox: one unprivileged QEMU microVM
per sandbox job, booted with KVM from an immutable image, with an empty
disposable workspace and no network card. This page covers the foundation
that exists so far, the KVM smoke test, and the one supported deployment.
Nothing here runs from a Slack turn yet, and every sandbox setting is off.

## What the launch looks like

`src/sandbox/qemu.rs` builds the whole QEMU argument list. Nothing else is
ever passed, and no part of it comes from a guest, a model or a user.

| Part | Setting | Why |
| --- | --- | --- |
| Machine | `-machine microvm,accel=kvm,pit=off,pic=off,isa-serial=off,rtc=on`, `-cpu host` | Minimal virtio-mmio machine. KVM only. |
| Boot | `-kernel` with `console=hvc0 root=/dev/vda ro rootfstype=ext4 panic=-1` | Direct kernel boot. A guest panic ends QEMU (`-no-reboot`). |
| Root | `virtio-blk-device` on a raw image opened `readonly=on` | The trusted root cannot change. |
| Workspace | a second `virtio-blk-device` on a sparse raw file in the runtime directory | Empty for every guest and deleted at teardown. |
| Console | `virtconsole` written to `console.log` in the runtime directory | Guest output is a file the host reads. |
| Guest daemon | one `virtserialport` named `org.hoot.guestd.0`, backed by `guestd.sock` | The only channel between host and guest. |
| QMP | `-qmp unix:…/qmp.sock` | Host only. No guest device connects to it. |
| Network | `-nic none` and `-nodefaults` | The guest has loopback and nothing else. |
| QEMU itself | `-sandbox on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny`, empty environment, standard streams closed | QEMU's seccomp filter, and nothing inherited from Hoot. |

Each guest gets a private runtime directory, mode 0700, under a base
directory that must belong to the service account and be private. It holds
the workspace disk, the console log, both sockets and QEMU's error output.
Teardown removes the whole directory and checks that it is gone.

There is no TCG fallback. Before every launch Hoot opens `/dev/kvm`
read-write and checks the KVM API version. When KVM is missing or the
account cannot open it, the launch stops with that reason. Production code
cannot ask for software emulation.

Teardown has three steps, each bounded:

1. Wait for QEMU to exit on its own, such as after the guest powers off.
2. Send QMP `quit` and wait up to 5 seconds.
3. Kill QEMU.

The host's QMP client sends only `qmp_capabilities`, `query-status`,
`query-version` and `quit`. Its replies are limited to 64 KiB a line and read
with a 5-second deadline.

## Run the KVM smoke test

Run this on the target host, as the account Hoot runs under, with the
permissions from the deployment section below.

```sh
# Once: a static BusyBox and an ext4 tool. Debian and Ubuntu package both.
sudo apt-get install busybox-static e2fsprogs qemu-system-x86

# Build the throwaway guest. No root and no network needed.
scripts/sandbox/build-smoke-guest.sh /var/lib/hoot/sandbox-smoke /boot/vmlinuz

# Boot it under KVM and tear it down three ways.
HOOT_SANDBOX_GUEST=/var/lib/hoot/sandbox-smoke \
HOOT_SANDBOX_RUNTIME=/run/hoot-sandbox \
  make test-kvm
```

The kernel needs virtio-mmio with command-line devices, virtio-blk,
virtio-console and ext4 built in, as Debian and Ubuntu's generic kernels
have. `HOOT_SANDBOX_QEMU` picks another QEMU binary.

The test boots the guest, which reports what it can see over its console,
and checks that:

- its only network interface is `lo`, loopback works, it has no routes and
  cannot reach an outside address,
- its only virtio devices are the two disks and the serial bus, so it has no
  network card, 9p, virtio-fs or vsock device,
- its only named serial port is the guest daemon's, so it has no path to QMP,
- its root is read-only and its workspace is writable and the size the host
  chose.

Then it shuts the guest down three ways and checks each time that QEMU has
exited and the runtime directory, with its disk and sockets, is gone:

1. **Graceful:** the host asks the guest over the daemon port, and the guest
   powers off.
2. **Forced timeout:** a guest that ignores the host is stopped with QMP
   `quit`.
3. **Frozen QEMU:** a QEMU that cannot answer QMP is killed.

It prints a report with the host kernel, the account, the cgroup v2
controllers it can use, the QEMU version, the microvm firmware's digest, the
guest kernel and image digests, the time to guest readiness, QEMU's peak
memory and each shutdown's duration. Keep that report with the host's
qualification record.

Without `HOOT_SANDBOX_SMOKE=1`, which `make test-kvm` sets, the test does
nothing, so ordinary test runs and CI without KVM pass it.

`HOOT_SANDBOX_SMOKE_TCG=1` boots with software emulation to check the
plumbing on a machine without KVM. Its report starts with a line saying so.
It is never evidence of KVM behavior, isolation or timing.

### Results so far

| Host | Accelerator | Result |
| --- | --- | --- |
| CI-style cloud container, Linux 6.18, QEMU 8.2.2, unprivileged account | TCG plumbing check only | Boot to readiness in about 5 s, QEMU peak memory about 275 MiB for a 512 MiB guest. All guest checks and all three teardowns passed, with nothing left behind. |
| Linux x86-64 KVM host | KVM | **Not run yet.** Run the procedure above and record the report here before choosing production flags. |

## Supported deployment

Hoot supports one layout for sandboxes: the packaged `hoot` service account
under systemd, with KVM allowed, cgroup v2 controllers delegated and private
storage for runtimes. Add a drop-in such as
`/etc/systemd/system/hoot.service.d/sandbox.conf`:

```ini
[Service]
User=hoot
Group=hoot
# KVM, and nothing else under /dev beyond the standard pseudo-devices.
SupplementaryGroups=kvm
DevicePolicy=closed
DeviceAllow=/dev/kvm rw
# Let Hoot place each guest in its own child cgroup.
Delegate=cpu memory io pids
# Private storage for guest runtimes, removed when the service stops.
RuntimeDirectory=hoot-sandbox
RuntimeDirectoryMode=0700
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
```

Then check it as the service account, with the unit's own permissions:

```sh
sudo systemd-run --pty --uid=hoot --gid=hoot -p SupplementaryGroups=kvm \
  -p DevicePolicy=closed -p DeviceAllow='/dev/kvm rw' -p Delegate='cpu memory io pids' \
  -p RuntimeDirectory=hoot-sandbox -p RuntimeDirectoryMode=0700 \
  -p NoNewPrivileges=yes -p ProtectSystem=strict -p ProtectHome=yes -p PrivateTmp=yes \
  --setenv=HOOT_SANDBOX_GUEST=/var/lib/hoot/sandbox-smoke \
  --setenv=HOOT_SANDBOX_RUNTIME=/run/hoot-sandbox \
  /path/to/hoot-test-binary --exact --nocapture sandbox::smoke::microvm_boots_offline_and_tears_down
```

Build the test binary with `cargo test --locked --all-features --lib --no-run`
and set `HOOT_SANDBOX_SMOKE=1` with another `--setenv`. In the report, the
cgroup line should list `cpu memory io pids`, the account should be `hoot`'s
uid and the runtime base should be `/run/hoot-sandbox`.

### Credentials

QEMU starts with an empty environment, closed standard streams and only its
own runtime files, so it inherits none of Hoot's credentials, which reach
Hoot through its environment or `LoadCredential=`. It still runs as the same
account as Hoot. Separate execution identities or equivalent confinement,
per-guest cgroups and storage quotas are the next step (PAS-4542), and the
sandbox stays off until they exist.

## Guest image and host readiness

The production guest is built from `images/guest`: a pinned Debian 13 kernel,
initrd and read-only root with a manifest of every artifact digest. See
[images/guest/README.md](../images/guest/README.md) for building, verifying,
upgrading and rolling it back. Its kernel loads the virtio-mmio, block,
console and ext4 drivers from the initrd, so the launch above gains `-initrd`
when it boots this image.

`hoot check` prints a `Sandbox:` section for the host: the image pinned by
`HOOT_SANDBOX_IMAGE` and `HOOT_SANDBOX_IMAGE_SHA256`, `/dev/kvm` access, the
QEMU and qemu-img versions, the private runtime base in
`HOOT_SANDBOX_RUNTIME`, seccomp and Landlock, and delegated cgroup v2
controllers. Each failing check names its reason. Sandbox tools stay off
until none is unavailable, and the section never fails `hoot check`.

## Who owns a VM

A VM lives only while the run that started it holds the same read token and
the sandbox policy still allows it (`src/sandbox/lease.rs`).

- **One writer per thread.** `sandbox_vms` allows one VM per Slack thread
  that is not yet proven stopped. A second worker on the same thread waits
  until the supervisor has proven the old guest gone. A stop that cannot be
  proven keeps the thread held until the next restart reaps it.
- **Stops.** Slack Stop, a lost or handed-over lease, a paused channel or
  Hoot, the sandbox turned off or turned off and on again, the run's deadline
  and an unreadable database stop the VM. A running command is rechecked
  every two seconds.
- **Operations.** Every command, edit and poll is recorded in
  `sandbox_operations` before it reaches the guest. Its result is sealed only
  while the run still owns the VM; late output from an owner that lost the run
  is dropped. Repeating an operation ID returns the sealed result, or reports
  the operation interrupted, and never runs it again.
- **Restarts.** `lease::reconcile` reaps every VM, reservation, socket and
  disk its host still holds and marks their unfinished operations
  interrupted. The worker runs it at start once the VM supervisor is wired
  in. VMs are recorded under `HOOT_INSTANCE`, or the host name, so
  give each Hoot process on one machine its own `HOOT_INSTANCE`.
- **Delivery.** The delivery worker rechecks the sandbox from its own lease
  against the revisions recorded when the sandbox opened. If access was
  revoked in between, the reply, files and visuals are all withheld.

Persistent disks and moving a thread to another host are not handled yet.
