# Sandbox workspaces

Hoot boots one unprivileged QEMU microVM per sandbox job with KVM, an
immutable image and no network card. Sandbox execution and workspace
sharing are off by default.

## Turning the sandbox on for a channel

Each channel has its own **Sandbox** switch on its Tools & access tab in the
dashboard. It is off for every channel, existing ones included, until a Hoot
admin turns it on there; members see its state but cannot change it, and a
member's attempt is refused and audited. Repository access, image generation
and app permissions never turn it on. A save names the revision the admin
saw, so a stale page cannot undo a newer change, and every change raises the
revision, which stops sandbox work that has not been delivered yet.

The panel also says whether this host can start a sandbox. On a host without
`/dev/kvm`, or where the service account cannot open it, no sandbox starts
whatever is saved, and ordinary replies and reads keep working.

## Optional outbound HTTPS

Sandbox jobs start offline by default. Host provisioning can still fetch
approved runtimes and locked npm packages before boot. See
[Runtime cache and locked npm packages](#runtime-cache-and-locked-npm-packages).

1. Apply migration 0027, build and pin guest image `2026.12.4`, then
   [verify HTTPS on KVM](#verify-https-on-kvm) before enabling a pilot channel.
2. In **Channels → Tools & access → Sandbox**, review the destinations.
   Workspace and channel network rules must both allow a destination.
   Unrestricted rules allow every public HTTPS site on port 443.
   **Code, dependencies and browser pages can send workspace data and make
   writes to allowed sites.** Restrict the list to trusted domains first.
3. As a Hoot admin, enable the sandbox, check **Allow outbound HTTPS from
   the sandbox** and save. This applies to scratch, repository and background
   Implementer jobs in this channel. To return to offline operation, uncheck
   it and save. The revision change stops current jobs. Hoot checks current
   permissions on resume and closes outbound tunnels before preview handoff.

`sandbox_start` and `sandbox_resume` report `network` as `offline` or
`https_proxy`. In proxy mode the guest exports `HTTPS_PROXY` and
`https_proxy` as `http://127.0.0.1:18080`. The loopback addresses
`localhost,127.0.0.1,::1` bypass the proxy through `NO_PROXY` and `no_proxy`.

- Python's `urllib.request` and npm use the proxy environment. Prefer
  `npm ci --offline` when Hoot staged the packages. For an online install
  with a separate writable cache, use `npm ci --offline=false --cache /tmp/guest-npm`.
  Guest downloads stay separate from Hoot's verified cache.
- The guest's `/usr/bin/chromium` uses the proxy for HTTPS. Launch this
  executable directly from Playwright so Chromium keeps its built-in
  loopback bypass. Local development servers work in both modes.

The guest has loopback only. Clients reach remote sites using HTTP CONNECT
to port 443. Hoot checks the destination before DNS, rejects private,
mixed or host-local answers and checks the TLS server name against the
requested host. TLS stays between client and server. The policy covers
destinations, including new connections after redirects. It cannot filter
encrypted paths or methods.

Each job has 64 simultaneous tunnels and 4 GiB of combined traffic. When it
is used up, the proxy refuses new connections as `Sandbox download limit
reached` and tool results tell the model the network is closed.
Connection and TLS setup each have 15 seconds. Hoot closes idle tunnels
after 60 seconds and rechecks active permissions every two seconds.

## Starting and stopping a workspace

The model gets `sandbox_start`, `sandbox_resume` when files are available, `sandbox_diff` and `sandbox_stop`. They are offered only in a run a person started (not in
scheduled, watch or resumed runs), only while the channel's switch is on,
and only on a worker whose host passed `hoot check` for sandboxes at
startup. On such a host Hoot backs these tools with the QEMU supervisor
(`src/sandbox/live.rs`); elsewhere it omits these tools.

- `sandbox_start` with no arguments opens a scratch workspace
  at `/workspace`. Hoot restores eligible files automatically. Its result names the shell
  (`/bin/sh`) and the available runtime versions. A second
  start in the same request returns the same workspace. For a repository
  use `{"repository":"owner/name"}`. Supply `provider` if several providers
  are connected, and optionally `revision` for a full commit SHA. Hoot pins
  the current head by default. A refused repository never becomes a scratch
  session. The host chooses the VM and disk.
- `sandbox_diff` previews verified changed paths. Use `sandbox_stop` to
  finalize a repository result. After shutdown, `sandbox_diff` retrieves the
  latest review reference for this requester and thread.
- Every start and every later operation checks the lease, the channel and
  the sandbox revision again, so turning the switch off, pausing the channel
  or losing the lease stops the next call.
- Each VM is bound to the queue lease of the run that started it
  (`sandbox_vms`, one per thread). Before every call to its guest, and every
  two seconds while it is idle, Hoot checks that lease and the policy again,
  so a lost lease, a paused or revoked channel, a turned-off switch, a
  cancelled run or the VM's two-hour lifetime stops the guest even when
  nothing calls it.
- `sandbox_stop` stops the VM and discards disposable files. It can be called more
  than once. After a stop, the same request can start a new sandbox, also on another repository.
  When a request ends Hoot stops its VM unless a live preview owns it. A stop the
  supervisor could not confirm is tried again then.
- Every 10 seconds the worker also stops any VM it started that nothing looks
  after any more: a stop that failed or could not be recorded, a start that was
  cancelled during boot, or a VM still there 30 seconds after its limit because
  its owner is stuck. This frees the host's room and the thread without a
  restart. Until the guest is proven gone the thread stays held and the stop is
  tried again. The log shows each attempt as `sandbox.recycle`.

## Continuing scratch work in a Slack thread

With a host storage budget, Hoot saves scratch files for up to 24 hours
from disk creation. For a follow-up from the same Slack requester in the same thread,
Hoot offers `sandbox_resume()`. This tool takes no arguments and will never
create an empty replacement for missing files. No workspace command is
needed. The result reports whether Hoot reattached the disk. A separate
check inside the guest reports `workspace.contents` as `present`, `empty`
or `unverified`. It ignores the ext4 `lost+found` directory. The stop
result reports availability and expiry. Capacity pressure can evict idle
workspaces earlier. Use `[reset workspace]` to remove your scratch files and
the thread's explicitly shared disk. Other requesters' personal disks remain
separate. Disabling storage keeps ordinary scratch work disposable.

### Explicit sharing

Use this only for files that everyone authorized in the thread may see and edit.
Hoot checks each participant's current access. Mention Hoot and put one of
these directives first in the message. The model cannot select a disk.

| Slack message | Effect when the sandbox starts |
| --- | --- |
| `@Hoot [share workspace] Build a chart from this CSV` | Create a shared disk. An existing disk must be resumed or reset first. |
| `@Hoot [resume workspace] Change the chart labels` | Reopen the saved files in a fresh VM. A missing or incompatible disk causes a refusal. |
| `@Hoot [reset workspace]` | Revoke access and queue deletion immediately, without asking the model to run a command. |
| `@Hoot Calculate the mean` | Use the requester’s own scratch files when storage is enabled. |

Only `/workspace` persists. Processes, home, temporary files and default
browser profiles disappear on shutdown. Treat all saved files as untrusted.
A Slack answer includes a sharing notice. The background Implementer keeps
its own disposable workspace. Repository work always uses a fresh disk.

### Host setup and recovery

Apply migrations 0020 and 0026 and the runtime grants in [installation.md](installation.md).
Build and pin the 2026.12.8 guest image with the updated init script before enabling sharing.
It refuses a missing saved disk and never formats a resume. Use a dedicated,
private, durable `HOOT_SANDBOX_RUNTIME` directory with hard link support and a
stable, unique `HOOT_INSTANCE`. Set `HOOT_SANDBOX_VOLUME_BUDGET_GIB` to a
positive whole number to enable sharing. For example, 32 reserves room for
four default 8 GiB volumes. Budget additional space for QCOW2 metadata,
disposable VMs and their runtime files. An unset or zero budget disables
creation and resume. Leave the host running to clean up existing volumes.

The host uses the checked `qemu-img` to create standalone QCOW2 files.
Only the attached disk is linked into a VM's private directory. The image,
disk size, thread history version, installation generation, scope and
sandbox policy revisions must match on resume. After an image upgrade,
restore the pinned image or explicitly reset the workspace. A host loss
does not automatically move files or release an unproven writer.

The watchdog stops an idle shared VM after three minutes without a tool
operation. A command still running in it, and a live preview, count as
activity. The job lease and VM deadline still apply. Files last at most
24 hours from creation. Under pressure Hoot evicts the least recently used
unattached disks first. A thread history reset, permission change or expiry
prevents reuse. The startup reconciler stops abandoned guests before the
storage sweep. The sweep retries every 30 seconds and logs allocated,
reserved and pending deletion bytes under `sandbox.storage`. Failed stops
keep the writer lock until the worker has stopped the VM on a later try. If
the host itself was lost, recover it and restart the worker. Never manually detach or delete disks from a running worker.

The PostgreSQL suite needs `qemu-img` and `qemu-io` from `qemu-utils`.
Run `cargo test --locked -p hoot --lib volumes_test -- --include-ignored`
with a disposable PostgreSQL server in `DATABASE_URL`. On an isolated KVM
test host, set `HOOT_SANDBOX_QUALIFY=1` and use a dedicated, empty runtime
directory. The session test then boots the pinned image twice and verifies
the file contents after restarting. Before enabling
sharing on a new host, run the Slack examples above, check that a second
participant can resume the chart, and confirm reset prevents another resume.

## What the launch looks like

`src/sandbox/qemu.rs` builds the whole QEMU argument list. Nothing else is
ever passed, and no part of it comes from a guest, a model or a user.

| Part | Setting | Why |
| --- | --- | --- |
| Machine | `-machine microvm,accel=kvm,pit=off,pic=off,isa-serial=off,rtc=on`, `-cpu host` | Minimal virtio-mmio machine. KVM only. |
| Firmware | `-bios qboot.rom` | QEMU's microVM firmware. With SeaBIOS, which some distributions load by default, a 2 GiB guest's initrd overwrites the ACPI tables and the kernel hangs. |
| Boot | `-kernel` with `console=hvc0 root=/dev/vda ro rootfstype=ext4 panic=-1` | Direct kernel boot. A guest panic ends QEMU (`-no-reboot`). |
| Root | `virtio-blk-device` on a raw image opened `readonly=on` | The trusted root cannot change. |
| Workspace | a second `virtio-blk-device` on a sparse raw file or private QCOW2 link | Disposable by default. A shared workspace retains only its QCOW2 file. |
| Console | `virtconsole` written to `console.log` in the runtime directory | Guest output is a file the host reads. |
| Guest daemon | one `virtserialport` named `org.hoot.guestd.0`, backed by `guestd.sock` | Runs guest commands and file operations. |
| Preview | `org.hoot.preview.0`, backed by `preview.sock` | Connects to the selected local app for private previews. |
| Outbound HTTPS | `org.hoot.outbound.0`, backed by `outbound.sock` when enabled | Connects the guest proxy to Hoot without a host TCP listener. |
| QMP | `-qmp unix:…/qmp.sock` | Host only. No guest device connects to it. |
| Network | `-nic none` and `-nodefaults` | The guest has loopback and nothing else. |
| QEMU itself | `-sandbox on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny`, empty environment, standard streams closed | QEMU's seccomp filter, and nothing inherited from Hoot. |

Each guest gets a private runtime directory, mode 0700, under a base
directory that must belong to the service account and be private. It holds
the workspace disk, the console log, the sockets and QEMU's error output.
Teardown removes the whole directory and checks that it is gone.

There is no TCG fallback. Before every launch Hoot opens `/dev/kvm`
read-write and checks the KVM API version. When KVM is missing or the
account cannot open it, the launch stops with that reason. Production code
cannot ask for software emulation.

For shared disks, Hoot first requests a bounded guest sync. A failed sync or host crash can lose recent writes. Teardown then has three bounded steps.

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
- it has no serial port for outbound traffic or QMP,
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
| Linux x86-64 KVM host, Ubuntu kernel 7.0.0-38, QEMU 10.2.1 (Debian 1:10.2.1+ds-1ubuntu3.4), qboot sha256 `ec530cd7…9260960`, guest kernel 7.0.0-48 | KVM | Passed on 2026-12-25 with the `systemd-run` permissions below, as the operator's own account (uid 1000), not a dedicated `hoot` account. Boot to readiness in 820 ms, QEMU peak memory 208 MiB for a 512 MiB guest. All guest checks passed. Graceful shutdown 1.0 s, QMP quit 2.0 s, frozen QEMU killed after 6.0 s, nothing left behind. Delegated controllers: `cpuset cpu io memory hugetlb pids rdma misc dmem`. |

Rerun the check as the dedicated `hoot` account on each production host
before enabling sandboxes there.

### Loopback servers on a real host

Use `shell` in the background to start a local service, then use a second
command to check readiness and fetch a route. Inspect logs with
`shell_output` and release the port with `shell_stop`. The test suite runs
this sequence in process on a free port, including a bind conflict and a
timeout. No service manager, port forwarding or host proxy is required.

On a KVM host, `make test-sandbox-qualify` runs the same sequence on guest
loopback port 3000 and checks the host listener table while the server is
running. To also exercise lease loss with a disposable PostgreSQL database,
set `DATABASE_URL` and the usual guest settings and run
`HOOT_SANDBOX_QUALIFY=1 cargo test --locked -p hoot --lib a_lost_lease_stops_the_background_server -- --ignored`.

### Live previews in Slack

For example, ask Hoot to “Build a counter with a live total over WebSockets,
test it, and give me a private live preview.” In the same thread, ask “Add a
reset button and send a fresh preview.” Hoot can reuse the files when saved
workspace storage is enabled. A follow-up that reopens the owner's workspace
ends the old preview first. Each new preview gets a fresh URL.

If you use Tailscale, [previews over Tailscale](#previews-over-tailscale)
need no domain or certificate of their own and replace steps 2 and 3.

1. Apply migrations 0025 and 0026. Rebuild and pin the guest with the current
   `hoot-guestd` binary. The host and guest use a second root-only virtio
   port named `org.hoot.preview.0`. No VM listens on a host TCP port.
2. Use a dedicated wildcard DNS record and wildcard TLS certificate on a
   separate registrable domain. For a dashboard at `https://hoot.example.com`,
   an example is `*.preview.example.net`. Set `HOOT_PREVIEW_DOMAIN=preview.example.net`
   and `HOOT_PREVIEW_TLS=proxy` on the Hoot instance bound to loopback.
   The latter asserts that the proxy terminates wildcard TLS. Hoot checks the
   domains and forwarded protocol. Certificate provisioning and renewal are
   the proxy's responsibility.
3. Route the dashboard and preview hosts to the **same Hoot process**.
   Reject unknown hosts and plaintext requests at the proxy. Preserve the
   original Host, overwrite X-Forwarded-Proto with https, forward HTTP/1.1
   WebSocket upgrades and disable caching. Disable access logging of query
   strings, cookies, authorization, redirects and sign-in parameters at
   every hop, including the Slack callback. Keep the existing Slack OIDC
   callback on the dashboard. Never route preview hosts to an older instance.
4. In Tools & access, enable both Sandbox and private live previews for the
   channel. Revoking either or pausing the channel terminates the preview.

The agent starts a background service on 127.0.0.1, checks it with shell,
then calls `sandbox_preview_open(process_id, port)` last. Use a nonprivileged
port. Hoot checks the running process group, UID and listener inode.
The handoff ends editing and holds the VM for that service. Use a separate
turn for file delivery or sealing a repository patch. Only a completed Slack
reply containing the host-generated URL opens access. A stopped preview
returns HTTP 410. Visiting it never boots or restores a machine.

A viewer signs in through Slack with a one-time browser challenge. Access
requires current team and channel membership for both requester and viewer.
The preview's host-only cookie expires with the grant. Hoot checks policy
on every request and upgrade and polls active sessions every two seconds.
Positive Slack membership checks last 20 seconds. Allow up to 32 seconds
including the polling interval and two five-second verification timeouts.
Verification errors deny access. A restart discards all grants.

The host enforces a 24-hour maximum from the VM's start, capped by a saved
disk's lifetime. Four hours without a visit stop the preview. Until then it
holds its thread's only VM and one of the host's places for guests. When the
same requester starts another sandbox in the thread, that ends their preview.
Anyone else's start there is refused as busy. The guest daemon stops the server
after the same 24 hours. An image older than `2026.12.8` still ends every
preview after one hour, and one older than `2026.12.5` after five minutes. Requests have 15 seconds,
2 MiB input and 8 MiB output. A preview allows eight simultaneous streams.
WebSockets have five seconds to upgrade, 30 seconds idle, 512 KiB per
message and a 32 MiB transfer budget. Use same-origin routes. The proxy
omits app cookies, credentials, redirects, cross-origin headers and
WebSocket extensions. It does not support streaming HTTP responses.

**Viewer safety.** Treat the app as untrusted code. It runs in the viewer's
browser and may show deceptive UI, trigger navigation or attempt requests
to the viewer's local network. The guest's offline isolation does not
extend to that browser. Use an isolated browser profile and avoid entering
secrets. Serve only the intended app directory. Every authorized channel
member who has the link can use its endpoints and see anything they expose.

#### Previews over Tailscale

Hoot can serve each preview on its own HTTPS port of the machine's Tailscale
name, such as `https://hoot.tail1234.ts.net:8443`. Only devices that can reach
the machine in your tailnet open these links, and viewers still sign in with
Slack. Hoot never changes your Tailscale setup. On a fresh installation,
`hoot init` prints the commands below and writes the settings.

1. In the Tailscale admin console, turn on MagicDNS and HTTPS certificates.
   Install Tailscale on the machine that runs Hoot and on each viewer's
   device, phones included. Your tailnet policy must let viewers reach the
   preview ports.
2. On the Hoot machine, publish each port once. The setting survives restarts:

   ```bash
   for port in 8443 8444 8445 8446; do
     sudo tailscale serve --bg --https=$port http://127.0.0.1:3000
   done
   ```

3. Set `HOOT_PREVIEW_TLS=tailscale`, leave `HOOT_PREVIEW_DOMAIN` unset, keep
   `HOOT_BIND` on loopback and restart Hoot. If the dashboard doesn't use this
   machine's Tailscale name, also set `HOOT_PREVIEW_HOST=hoot.tail1234.ts.net`.

`HOOT_PREVIEW_PORTS` changes the ports: 1 to 16 numbers from 1024 up,
separated by commas. The number of ports is the number of previews that can be
open at once. When all are in use, Hoot says so and posts no link. Hoot
refuses requests that arrive through Tailscale Funnel, so a preview is never
public. Don't turn Funnel on for these ports.

Ports are separate origins, but one hostname shares its cookies and ports are
used again. So this setup is weaker than a dedicated domain:

- The link in Slack names its preview. Once that preview ends, the link
  returns HTTP 410, even when another preview uses the port. Sign-in also
  clears storage and cache that an earlier app left on the port.
- A tab left open from an ended preview shares the origin of the next preview
  on that port. Hoot reuses the port that has been free the longest. Close old
  preview tabs, and add ports if you open many previews.
- When the dashboard uses the same Tailscale name, a hostile app can add or
  crowd out cookies there and so sign you out, and its address looks almost
  like the dashboard's. It can't read the dashboard's session cookie or
  use its API. Hoot logs a warning at startup. To avoid this, give the
  dashboard another domain and set `HOOT_PREVIEW_HOST`.

### Inspecting and sending workspace files

Rebuild and pin guest image `2026.12.8` before using these tools. For private
previews the guest helper opens a bounded regular file under the workspace, rejects symlinks,
and decodes PNG or JPEG under the guest command deadline. It applies
orientation and scales down to fit 1600 pixels per side. Hoot accepts only
a bounded pixel buffer and encodes a fresh PNG up to 1 MiB.

- `view_image({"path":"preview.png"})` sends a private preview to the
  pinned model. Use one image per turn. Hoot reserves
  8192 input tokens per image and requires a current account route that
  supports image input and tools, with bounded token prices and no separate
  image charge. A rejected preview falls back to text. Use DOM or test
  evidence and disclose when visual inspection was unavailable. Text in
  screenshots cannot grant permission to act.
- `send_file({"path":"final.png"})` selects a final workspace file for the
  original Slack thread when it helps answer the question. Hoot can choose
  the file on a follow-up too. Inspection alone keeps the image private.
  Hoot checks access again after teardown and posts only to the original
  thread. Call it once per file. Hoot accepts any file type and sends the
  original bytes, including metadata. All attachments in a reply share a
  limit of 10 files and 50 MiB. See
  [Slack setup](slack.md) for file scopes.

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
  --setenv=RUST_MIN_STACK=8388608 \
  /path/to/hoot-test-binary --exact --nocapture sandbox::smoke::microvm_boots_offline_and_tears_down
```

Build the test binary with `cargo test --locked --all-features -p hoot --lib --no-run`
and set `HOOT_SANDBOX_SMOKE=1` with another `--setenv`. `cargo test` sets
`RUST_MIN_STACK` from `.cargo/config.toml`, but a test binary run directly
does not get it, so every `systemd-run` command in this document sets it;
without it some tests overflow their stack. Where the shell has no terminal,
use `--pipe --wait` in place of `--pty`. In the report, the
cgroup line should list `cpu memory io pids`, the account should be `hoot`'s
uid and the runtime base should be `/run/hoot-sandbox`.

### Credentials and isolation

QEMU starts with an empty environment, closed standard streams and only its
own runtime files, so it inherits none of Hoot's credentials, which reach
Hoot through its environment or `LoadCredential=`. Every QEMU runs as the
service account, so Landlock keeps it apart from Hoot and from other guests,
as the next section describes.

## Supervision and limits

`src/sandbox/manager.rs` runs each guest. Before it spawns anything it
reserves the guest's share of the host, and it refuses with a reason when the
host is full:

| Variable | Default | What it sets |
| --- | --- | --- |
| `HOOT_SANDBOX_VCPUS` | 2 | vCPUs per guest. |
| `HOOT_SANDBOX_MEMORY_MIB` | 2048 | Guest memory. QEMU gets 256 MiB on top. |
| `HOOT_SANDBOX_WORKSPACE_GIB` | 8 | The empty workspace disk each guest gets. |
| `HOOT_SANDBOX_MAX_VMS` | 2 | Guests at once on this host. |
| `HOOT_SANDBOX_MEMORY_BUDGET_MIB` | enough for `MAX_VMS` guests | The total memory all guests and their QEMUs may hold. |
| `HOOT_SANDBOX_STORAGE_BUDGET_GIB` | enough for `MAX_VMS` guests | The total disk all workspaces and runtime files may hold, 512 MiB of runtime files per guest included. |

A reservation also needs that much free space on the runtime file system.
The guest image is shared and read-only, so it takes no per-guest space.
Size these from what the host can spare after Hoot, PostgreSQL and the
operating system.

Each guest's QEMU then:

- **joins its own cgroup** before it executes. Hoot moves itself into a
  `hoot` leaf of its delegated service cgroup and makes a `sandbox` sibling
  with one `vm-<id>` group per guest. A group caps CPU at the guest's vCPUs,
  memory at guest memory plus QEMU's 256 MiB with no swap, and tasks at 256.
  A missing `cpu`, `memory` or `pids` controller stops the launch.
- **is confined with Landlock** (ABI 4 or newer). It may read and execute the
  system directories, read its own guest image, use `/dev/kvm` and a few
  pseudo-devices, and write only inside its own runtime directory. It cannot
  read Hoot's configuration or credentials, another guest's disk or sockets,
  or anything under `/etc` beyond the dynamic loader's cache. It can make no
  TCP connection and reach no abstract unix socket, and it cannot signal a
  process outside itself. A kernel without Landlock ABI 4 cannot run
  sandboxes, and `hoot check` says so.
- **inherits no descriptors** beyond its standard streams, gets
  `no_new_privs`, dumps no core and keeps QEMU's own seccomp filter.
- **has 30 seconds** from its start to the guest daemon's handshake. A guest
  that does not answer is stopped. A QEMU that exits early is reported with
  its own error output.
- **is stopped with QMP `quit`**, then killed after 5 seconds. A disposable
  guest keeps nothing, so it gets no graceful shutdown.

Stopping a guest, or any failed boot, deletes only that guest's runtime
directory and cgroup and releases its reservation.

## Watching the running VMs

Workspace admins see every VM that is up under Settings, Sandboxes: who it
runs for, the channel, whether a chat reply, a background job or a preview
link uses it, its age, and the time left before it is stopped whatever it is
doing. A preview also shows how long it stays up without a visit. The page
never shows commands, output or preview links.

Each Hoot process measures its own VMs every 10 seconds and writes the
figures to `sandbox_vms`, so any process can serve the page for every host:

- **CPU** is the share of all the VM's CPUs used since the last sample.
- **Memory** is what the VM's cgroup holds, QEMU included. Memory the guest
  touched once stays counted until the VM stops.
- **Disk** is the space the workspace takes on the host, not its full size.

A VM whose figures are older than 60 seconds shows as not reporting. Its
host stopped or lost the database, and the row clears when Hoot starts
there again.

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

## Language runtimes from mise.toml

The guest image keeps Python, Node.js, Git, ripgrep, the shell utilities,
fonts, Chromium and `playwright-core`, and adds Debian's `build-essential`
(`gcc`, `g++`, `make`, `libc6-dev`, `dpkg-dev`) and a pinned `mise`
(`images/guest/mise/package-lock.json`, checked by its sha512 when the image
is built). The image's `/etc/mise/config.toml` keeps mise offline, with
`paranoid` on and every automatic install off. No other language toolchain
is in the image. A job that needs one gets it from a selection the host
makes before the VM boots (`src/sandbox/runtimes.rs`):

1. With no repository, no file and nothing configured, the job has the
   image's own runtimes and nothing is downloaded.
2. `HOOT_SANDBOX_TOOLS_DEFAULT`, the operator's installation default,
   replaces the image's runtime for each tool it names.
3. A repository's root `mise.toml`, read only from the pinned baseline that
   Hoot seeded on the host and checked against the digest recorded for it.
   A file in the guest is never read, so a guest edit cannot change the
   job's selection or authorize a download.
4. For scratch only, versions that `sandbox_start` asks for, when they are
   in the operator's `HOOT_SANDBOX_TOOLS_START` allowlist. With a
   repository, its file decides.

Only plain `[tools]` entries are read, as data, and nothing in the file is
evaluated on the host:

```toml
[tools]
node = "24"
bun = "1.3.14"
rust = "stable"
```

`[env]`, `[tasks]`, `[hooks]`, `[plugins]`, `[settings]`, `[alias]`,
`[vars]`, every other table and every key outside a table are excluded and
listed by kind. A tool entry is rejected with a fixed reason when it uses a
backend such as `npm:`, `ubi:`, `cargo:` or `github:` (`custom_backend`),
tool options or an array (`tool_options`), a template (`template`), a `$`
expansion (`environment_expansion`), a `path:` or `ref:` version or any
version outside its grammar (`unsupported_version`), or names a tool without
an approved source (`not_approved`). A file over 64 KiB, with more than 64
entries, or one whose strings and brackets cannot be split safely is refused
whole. Rejected and unavailable tools are reported, never silently dropped.

| Tool | Requests | Approved source | Artifact and digest |
| --- | --- | --- | --- |
| `node` | `24`, `24.1`, `24.11.0`, `lts`, `latest` | `nodejs.org/dist/index.json` | `node-vX.Y.Z-linux-x64.tar.xz`, SHA-256 from that release's `SHASUMS256.txt` |
| `bun` | `1`, `1.3`, `1.3.14`, `latest` | npm registry, `@oven/bun-linux-x64` | the registry tarball, SHA-512 from its `integrity` |
| `rust` | `stable` (`latest`), `1.85`, `1.85.1` | `static.rust-lang.org/dist/channel-rust-*.toml` | `rust-X.Y.Z-x86_64-unknown-linux-gnu.tar.xz`, SHA-256 from the channel |

Each request is resolved once per run to one exact version for `linux-x64`,
the artifact's URL and its digest. An index that points the artifact
anywhere but the source's own place for that version is refused
(`source_unreadable`). Resolution only fetches metadata; the runtime cache
(PAS-4551) downloads, verifies and provides the artifacts read-only.

### Turning downloads on

Nothing is fetched until the operator approves a source:

```sh
# Sources Hoot may fetch runtime metadata from. Empty by default.
HOOT_SANDBOX_TOOL_SOURCES=node,bun,rust
# Optional: what every job gets in place of the image's runtime.
HOOT_SANDBOX_TOOLS_DEFAULT="node@24"
# Optional: versions sandbox_start may ask for in scratch. tool@* allows any.
HOOT_SANDBOX_TOOLS_START="node@22 node@24 bun@1.3.14 rust@*"
```

A default or allowlist entry needs an approved source, and a malformed
setting is refused whole rather than read in part.

Each fetch is a sandbox action of its own, `Sandbox.Fetch`. The policy
checks the run's lease, the channel's sandbox permission and its revision,
and pauses, and audits the decision before every request, with no URL,
tool, version or file content in the row. While a request runs the policy is
checked again every two seconds, and a revocation or cancellation stops it.
Requests go only to `nodejs.org`, `registry.npmjs.org` and
`static.rust-lang.org`, over HTTPS through Hoot's egress client: a DNS
answer with any private or mixed address is refused whole, no redirect is
followed (`source_redirect`), only `GET` with one fixed `Accept` header is
sent, nothing is uploaded and nothing the guest wrote goes into a request.
Each answer has a byte limit (8 MiB for an index, 64 KiB for a checksum list)
and a 20-second deadline for metadata. Archive requests have a 120-second deadline.

**What a fetch discloses.** Each source sees the Hoot host's address, the
time, and which tool and version line was asked for, and for Node.js which
exact release's checksums were read. No repository name, file content,
Slack identity or credential is sent.

For scratch work, `sandbox_start` accepts a request such as
`{"tools":{"node":"24","bun":"1.3.14"}}`. A repository start uses
`{"repository":"owner/name"}`. Both interactive and background jobs
resolve their runtimes before the VM boots.

## Runtime cache and locked npm packages

The host checks workspace and channel network rules for downloads and cache
hits. It stores verified artifacts in `$HOOT_SANDBOX_RUNTIME/.tool-cache`.
Keep this directory on persistent storage to reuse it across restarts.

**npm dependencies** require a separate operator setting, off by default.
Set `HOOT_SANDBOX_NPM_LOCKS=repository` to approve the root
`package-lock.json` in each authorized repository at the commit Hoot
seeds. Each new revision supplies its own SHA-256 through the host's
file manifest. This allows a repository author to trigger requests for
newly pinned public packages. The npm registry sees each requested
package name and version. Guest edits cannot change the approved inputs.

**The host cache** (`src/sandbox/cache.rs`) keeps immutable, content-addressed
files in a private directory (mode 0700, files 0400). An entry is keyed by its
policy scope, kind, name, exact version, platform and digest, so an approval
in one channel never serves another, though two scopes that approved the same
bytes share one file. Every use asks the caller's current authorization
first and hashes the stored file again, so a revoked approval or a file
changed at rest is caught on the next use; a changed file is removed. A miss
downloads only when the start allows it, through the caller's downloader,
which owns the network rules (`src/egress.rs` and the channel policy). The
download is bounded, hashed as it streams and kept only when its digest
matches; a cancelled one leaves nothing. One digest downloads once however
many jobs ask for it at the same time.

| Variable | Default | What it sets |
| --- | --- | --- |
| `HOOT_SANDBOX_CACHE_GIB` | 8 | Everything the cache stores. |
| `HOOT_SANDBOX_CACHE_ENTRY_MIB` | 2048 | One entry. |
| `HOOT_SANDBOX_CACHE_DOWNLOADS` | 2 | Downloads at once. |
| `HOOT_SANDBOX_CACHE_RETENTION_DAYS` | 14 | How long an unused entry is kept. |

The least recently used entries make room for new ones; entries a running
guest holds stay.

**The runtime disk** (`src/sandbox/toolset.rs`). The host unpacks each served
archive into mise's data layout (`installs/<tool>/<version>/`), accepting
only directories, regular files and relative links that stay inside the
install, and writes a trusted mise configuration that lists exactly those
tools. It then builds one ext4 image with `mke2fs -d` (labelled
`hoot-runtimes`, no journal) and stores it in the cache, keyed by everything
that went into it, so the next job with the same selection reuses it as is.
The host needs `mke2fs` from e2fsprogs 1.43 or newer, and `xz` for Node's and
Rust's `.tar.xz` archives; `HOOT_SANDBOX_MKE2FS` and `HOOT_SANDBOX_XZ` pick
other ones. A Rust distribution's components are merged into one tree as its
`install.sh` would, without the documentation. On a warm start the host
checks the stored disk's digest and authorizes every runtime and package in
it again, without reading the archives. The guest gets the image as one more `virtio-blk` disk
opened `readonly=on`, which Landlock lets QEMU read and nothing else of the
cache. The guest's init mounts it read-only at `/opt/hoot/runtimes`, only if
the kernel also sees the disk as read-only. No host directory is shared and no
credential reaches the guest. Commands get the selected runtimes first on
`PATH`, mise pointed at that data with automatic installation off and its
cache and state in `/tmp`, and npm pointed at the offline cache. Build output
stays on the disposable workspace.

**Locked npm packages** (`src/sandbox/npm.rs`) are approved separately from
runtimes. The host starts from an approved `package-lock.json` (version 2 or
3) whose SHA-256 it pinned and refuses it whole if the bytes differ. Each
package must have one `sha512` integrity, an exact version and a tarball URL
that is exactly the approved registry's own URL for that name and version.
Packages with no integrity, Git or local sources, altered URLs, credentials
or queries in the URL, or another registry are left out and reported by
path with a fixed reason; workspace links inside the project and bundled
packages need nothing. The accepted tarballs come from the cache, checked
against their integrity, and are laid out as npm's own content cache
(`_cacache/content-v2`) on the runtime disk. The agent can run `npm ci --offline`
inside the guest when it needs dependencies. The host only downloads and
verifies archives. Installation and lifecycle scripts run inside the VM.

`sandbox_start` reports each runtime's exact version under `utilities`.
The `provisioned` field lists missing tools with their reasons (`downloads_disabled`,
`version_unavailable`, `download_denied`, `not_authorized`,
`digest_mismatch` and so on), and counts cached and missing npm packages. A start with
nothing selected gets no runtime disk, so plain scratch work and Playwright
behave as before with downloads disabled.

## Qualifying a host

Before any channel gets the sandbox, qualify the host it runs on, as the
service account and with the service's own permissions.

1. **Host checks.** `hoot check` shows `Sandbox: ready`, with every check
   ready: the pinned image, `/dev/kvm`, QEMU and qemu-img, the private
   runtime base, seccomp with Landlock ABI 4 or newer, and the `cpu`,
   `memory` and `pids` controllers delegated to the service.
2. **Smoke test.** `make test-kvm` passes, including its last boot under the
   QEMU confinement.
3. **Scratch workflow.** `make test-sandbox-qualify` passes. It boots the real
   image under KVM and runs the scratch scenario in `src/sandbox/qualify.rs`:
   - an empty workspace,
   - inline CSV data totalled by Python and checked by Node.js,
   - a failing test, an edit, and the identical command passing under a new
     operation ID,
   - the first operation ID replaying its own failing result,
   - the result file read back,
   - outside traffic failing,
   - a running command cancelled,
   - teardown with no runtime directory or cgroup left.

   Then it runs `HOOT_SANDBOX_QUALIFY_VMS` guests side by side (default 4),
   checks that none sees another's files and that one more is refused, and
   tears them all down. Its report gives boot latency, cancellation time and
   orphan counts. Set `HOOT_SANDBOX_QUALIFY_VMS` to the `HOOT_SANDBOX_MAX_VMS`
   you plan to use.
4. **Sizing.** Hoot runs 16 workers per process, and each sandbox job holds
   one guest. Set `HOOT_SANDBOX_MAX_VMS` from what the host can spare: each
   guest takes its memory plus 256 MiB for QEMU, its workspace disk and
   512 MiB of runtime files. Jobs beyond that count are refused, not queued,
   until a guest stops.
5. **Opt-in.** A Hoot admin turns the sandbox on per channel under Channels,
   Tools & access. Every change is audited with its sandbox revision; turning
   it off stops open guests and suppresses pending results.
6. **Audit.** Sandbox decisions are audited as `Sandbox.Open`,
   `Sandbox.Exec`, `Sandbox.Edit`, `Sandbox.Poll`, `Sandbox.Fetch` and
   `Sandbox.Deliver`, with the mode and revision, and never the command,
   source, output, runtime URL or credentials.
7. **Rollback.** Turn the sandbox off for every channel, or unset
   `HOOT_SANDBOX_IMAGE` and restart Hoot. Either way no guest is admitted and
   `hoot check` says why. Stopping the service kills every guest, because each
   QEMU is in the service's cgroup tree, and removes the private runtime
   directory. Ordinary reads and text answers keep working without KVM.

Keep each step's output with the host's qualification record. Steps 1 to 3
must pass on every host before a channel there is turned on.

### Verify HTTPS on KVM

Use a disposable PostgreSQL server in `DATABASE_URL`, a fresh private
`HOOT_SANDBOX_RUNTIME`, the pinned `HOOT_SANDBOX_IMAGE` and
`HOOT_SANDBOX_IMAGE_SHA256`, and the same delegated cgroup permissions as
the scratch qualification. This opt-in test contacts `nodejs.org` and
`registry.npmjs.org` for fixed versions and a synthetic repository.

```sh
HOOT_SANDBOX_QUALIFY=1 HOOT_SANDBOX_QUALIFY_HTTPS=1 RUST_MIN_STACK=16777216 \
  cargo test --locked -p hoot --lib network_isolation_and_offline_provisioning \
  -- --ignored --nocapture --test-threads=1
```

Keep the printed KVM verification line with the host's qualification record.
The test checks offline isolation, localhost in Chromium, HTTPS from Python
and Chromium, a cold npm install, a denied domain, revocation during an
active connection, and an offline repository install from the host cache.
It checks that teardown releases the guests and their resource reservations.

### Qualification results

On 2026-12-26 the HTTPS qualification passed on KVM in 146 seconds.
The test image used the verified `2026.12.3` base with the `2026.12.4`
daemon, image ID and Chromium proxy configuration. Its manifest SHA-256 was
`70f0264231d54aa5b0691897e9d5ddb4b4aa0b103c89428918dc265d97f0ff8f`.
Python, Chromium and a cold npm install reached the public npm registry.
Chromium also reached guest localhost. Blocking the channel closed an open
tunnel. The offline repository then installed `cookie@1.1.1` from the
verified cache. Teardown released all VM reservations.

On 2026-12-25, on the KVM host in the smoke test's "Results so far" (Ubuntu
kernel 7.0.0-38, QEMU 10.2.1, the qboot firmware), with the real guest image
`hoot-guest 2026.12.0` (manifest sha256 `a1fd5372…e0e1b7a`) and the
qualification's `systemd-run` permissions, run by the operator:

| Run | Result |
| --- | --- |
| Scratch workflow, four guests (`HOOT_SANDBOX_QUALIFY_VMS=4`) | 2 passed. Boot 0.78 to 0.96 s, cancellation 1.7 ms, orphans 0. |
| Scratch workflow, one guest | 2 passed. Boots 0.86 s and 0.76 s, cancellation 2.7 ms, orphans 0. |
| Background Implementer (`implementer_runs_steers_and_stops_in_a_guest`) | 1 passed, after adding `RUST_MIN_STACK` (the first try overflowed its stack). Boot 1.04 s, Stop press to VM gone 68 ms, orphans 0. |

The Implementer run's line:

```text
implementer qualification (KVM): boot 1.038651623s (runner start to VM ready) and 923.209109ms (queued to VM ready), first command 56.333962ms, stop press to VM gone 67.516769ms, teardown 60.458154ms (last model turn to VM stopped), orphans: runtime directories and cgroups 0, unstopped VM rows 0
```

The report did not record which account ran them; rerun them as the
dedicated `hoot` account on each production host. These runs give boot and
cancellation times only. The p50 and p95 command times, turns per minute and
response budget under "Response time before turning channels on" are still
to be measured.

Image `hoot-guest 2026.12.1`, built from main after PRs 408 and 409 (manifest
sha256 `c75fc6c952480beb254bf80446a0157a340bd8f169e45b8eb0ec80b144bc77f2`),
passed `images/guest/boot-smoke.sh` on 2026-12-25, run by the operator: all
11 checks ok, exit 0, the guest done in 3 s. The same day the operator ran
the scratch workflow with four guests (`HOOT_SANDBOX_QUALIFY_VMS=4`) on it,
with a test binary built from main at `fb029a58`: 2 passed. Boots 1.05 to
1.18 s, teardown of all four 200 ms, the single-guest pass booted in 1.07 s
and cancelled in 1.7 ms, orphans 0, and no runtime directory was left
behind.

```text
scratch contention: 4 guests, boots [1.05477301s, 1.1803818s, 1.140221386s, 1.083710262s], teardown of all 199.561344ms, orphans 0
scratch qualification: boot 1.070319994s, cancel 1.709483ms, orphans 0
```

The one-guest run (`HOOT_SANDBOX_MAX_VMS=1`, `HOOT_SANDBOX_QUALIFY_VMS=1`)
and the background Implementer run, with the same binary, also passed on
2026.12.1: 2 passed and 1 passed. One guest booted in 911 ms and tore down
in 51 ms, the scratch pass booted in 837 ms and cancelled in 2.9 ms, and the
Implementer booted in 1.10 s with Stop press to VM gone in 67 ms, all with
orphans 0.

```text
scratch contention: 1 guests, boots [911.304982ms], teardown of all 51.104911ms, orphans 0
scratch qualification: boot 837.464262ms, cancel 2.875129ms, orphans 0
implementer qualification (KVM): boot 1.10369873s (runner start to VM ready) and 1.282385808s (queued to VM ready), first command 57.727813ms, stop press to VM gone 67.077862ms, teardown 74.141952ms (last model turn to VM stopped), orphans: runtime directories and cgroups 0, unstopped VM rows 0
```

The suite also runs in every `cargo test`, against the fake QEMU from the
manager's tests. There the commands run on the test host inside the same
Landlock confinement a QEMU gets, and a shell command stands in for the edit,
because the fake has no guest image.

A database test, `a_scratch_turn_runs_from_queue_to_delivery_in_a_guest` in
`src/sandbox/lease/db_tests.rs`, runs a whole Slack turn the same way: the
run is admitted and claimed, its leased guest computes the answer from inline
data, an operation repeated under the same ID returns its sealed result
without running again, the guest is gone before the answer is sealed, and the
reply goes out once from its own delivery lease. A second turn has the
sandbox turned off while its guest is up; the next operation is refused and
the guest is torn down at once. `make test-db` runs it with the other
PostgreSQL tests, against the fake QEMU only.


## Calculations and data checks

The sandbox replaces the retired Quick Checks tool. When
`sandbox_start` is offered, the tool guidance tells the model to save the
data in a file with `write` and read it from a short Python or JavaScript
script with `shell`, and to say a calculation was not executed when there is
no sandbox. A scratch request in a thread that previously used a repository still
starts empty and fetches nothing.

The old Quick Checks cases run in every `cargo test` as scratch commands
(`scratch_checks_*` in `src/sandbox/tools/tests.rs`): arithmetic in Python and
Node.js, JSON filtering and a CSV summary compared as structured values,
invalid input, an endless loop stopped at its timeout, large output that is
bounded and says what it left out, a cancelled check, and the sandbox still
serving afterwards. The old one-second script limit is now the command's own
`timeout`, which the model sets.

### Response time before turning channels on

Record these on a qualified host before relying on the sandbox for
calculations in a busy channel:

- **Budget.** Agree a Slack response budget for a calculation turn, for
  example p95 under 15 seconds from the mention to the reply, and keep the
  measurements that support it with the host's qualification record.
- **Boot and execution apart.** `make test-sandbox-qualify` reports boot
  latency; a turn's trace shows the time of each `shell` call. Measure p50
  and p95 of both, for one turn at a time and for `HOOT_SANDBOX_MAX_VMS`
  turns at once, and the turns per minute the host sustains.
- **Comparison.** Quick Checks is already gone, so compare against latency
  recorded for Quick Checks before PAS-4563, where it exists.
- **Rollback.** As in step 7 above: turn the sandbox off for the channel or
  the host. The model then answers without running code and says so.

## Repository seeding

Interactive turns and background Implementer jobs share the same seed
operation in `src/sandbox/seed.rs`. It resolves the channel's
repository selection and connection, rechecks them before and after every
provider call (grant, connection version, channel scope, repository policy
revision and network rules, including archive redirects), pins the commit,
and downloads the archive through the same guarded broker as the read-only
cache, which stays as it is.

The host reads the archive in memory and refuses it, with a fixed reason,
when it is over 24 MiB compressed, 192 MiB of content, 25,000 entries or
384-byte paths, or when it has duplicate paths, traversal, links that leave
the tree or are walked through, hard links, devices, a `.git` directory,
submodules, Git LFS pointers or `.gitattributes` export rules, because a
faithful baseline cannot be built from such an archive. A truncated or
changed download is refused, and a pax comment that names another commit is
refused. Binaries, executable bits, links, tracked ignored files and files
over 128 KiB are kept.

The host keeps the trusted manifest (path, Git mode, size, link target and
SHA-256 of every entry) and binds the job, disk, repository, connection and
commit together. A follow-up instruction cannot change that target. The
guest receives only a normalized tar of paths, modes and contents, so no
token, provider URL or Hoot secret can reach it. A guest-written disk is
never mounted on the host.

To fill the workspace, the host gzips that tar and sends it to
`hoot-guestd seed` in 20 KiB chunks, each an ordinary command that appends
at the next offset of a staging file in the guest's `/tmp`. The last step
checks the staged size and SHA-256 against what the host sent, unpacks into
the empty workspace and commits everything, ignored files included, as one
Git baseline tagged `hoot-base` with hooks and global configuration off. The
helper accepts only regular files and relative links that stay in the tree,
never writes below a link or a file, and empties the workspace again if any
step fails. A workspace that was not empty is refused and left alone. The
host checks each answer (the staged size, then the number of files and
links) and refuses the seed otherwise; the VM is then stopped and its disk
is never used again. The guest's Git is a convenience for the model:
verification always compares against the host's manifest.

## Git in a repository sandbox

When the run may open pull requests and the channel allows `https://github.com`,
the sandbox's `origin` remote points at a temporary bare copy that Hoot keeps on
the host. Hoot fetches into it with the saved GitHub token, which never enters
the sandbox, and the server needs `git` installed for this.

A push is checked before it is forwarded to GitHub. Hoot refuses pushes to the
default branch, force-pushes, deletions, anything other than a branch, and
changes to CI and automation files. A push with one refused branch forwards
nothing. Other file contents are not inspected, and code running in the sandbox,
including a dependency's install script, can push within these rules. A pushed
branch can start CI, so review which secrets your workflows expose to branches.

## Verifying repository changes

Before shutdown, Hoot collects a bounded digest listing through the guest
daemon and reads the changed files. It uses an independent download of the
pinned archive for unchanged content. Repository access is checked again
when verifying and reviewing changes.

The host treats the guest's final workspace listing as untrusted and
compares it with the trusted manifest from the seed itself, so the model
never needs to ask for a diff. It finds added, modified, removed and renamed
paths (a rename is a removed and an added path with the same non-empty
content), executable-bit changes, files turned into links and back, link
target changes and binary content. Untracked paths below a top-level
`target/`, `node_modules/`, `dist/`, `build/` or `.pytest_cache/`
directory, or below a `__pycache__/` directory anywhere, are generated
output and left out. A path the manifest tracks is never left out, so an
edit to a tracked ignored file such as `build/keep.log` counts. Content the
host cannot represent, such as an invalid path, a `.git` path, a link that
leaves the tree, a path below a link or file, a device or socket, or a file
over 16 MiB, is listed as unsupported and makes the result unverifiable.

The patch is a JSON format the host defines, not a diff from the guest. It
names the base commit and manifest digest from the seed binding and has one
operation per path with the full new content (base64 for binary files), the
new mode, and the old mode and SHA-256 as preconditions. A patch may change at most 1,000 paths with at most 100 MiB of
new content in all, and 16 MiB in one file. A larger patch is refused whole with `patch_too_large`.

Verification downloads the pinned commit a second time through the same
provider checks and reads it as the seed does. That tree must match the
trusted manifest exactly, and the patch's base must be the binding's; a
base the guest claims counts for nothing. The host applies the patch to
that clean tree in memory, refuses it if any precondition fails, and
requires the result to equal the intended final tree. It records the
result's manifest digest and the SHA-256 of the patch.

Once shutdown is confirmed, Hoot stores the verified patch and manifest
encrypted for up to 30 minutes. Only the latest result per requester and
thread is reviewable. A result verifies the changed bytes. The user still
needs the agent's report of which checks ran and what passed.

The main agent opens a pull request with `sandbox_propose_pr` when
the GitHub Code token may write ([details](installation.md#optional-github-pull-requests-from-sandboxes)).
No approval is asked. The host verifies the base and authorizations before
publishing. The guest has no write token.

## Background Implementer jobs

A background Implementer job is a coding run that works on its own while the
thread goes on. `src/implementer/jobs.rs` holds its durable rules, kept in
PostgreSQL (`implementer_jobs` and `implementer_directions`). The chat tools,
the Slack controls and the run loop that use them are described in the next
section. They run on hosts that pass the sandbox readiness checks.

- **Admission.** A thread has at most one queued or running job. A second
  start in a busy thread gets that job's status instead of a new job. A
  start is tied to the Slack turn that asked for it, so a replayed event,
  even after the job finished, returns the job it started and never a second
  one. Each installation runs a set number of jobs at once, queued or
  running (four by default); a start beyond that is refused with
  `queue_full`. Admission is one transaction under a per-installation lock,
  and a unique index keeps two active jobs out of one thread even if that
  lock were bypassed.
- **What a job keeps.** Its own id, the requester, channel and thread root,
  the progress message once it is posted, the pinned model id, an absolute
  deadline and its usage totals. A retry keeps the deadline and the
  previous usage. A replayed start cannot change them.
- **Status** reads the stored state (queued, working, blocked, then
  succeeded, failed, stopped, expired or interrupted) and touches no VM.
- **Steering** is text only, at most 4,000 bytes and never empty. Directions
  are kept in order and deduplicated by Slack event id. The worker takes all
  pending directions, each exactly once, before its next model turn. When a
  job ends, directions that arrived in time keep a successful job with time
  and a live lease going. Otherwise they are marked too late and returned, so
  the requester can be told. A direction cannot change the model, the
  target, permissions or approval: there is no field for them.
- **Stop** ends a queued or running job at once. It clears the lease, so a
  worker in any process loses it on its next renewal, and signals a worker
  in the same process right away. Pending directions become too late.
- **Binding.** Status, steer and stop name one exact job and must come from
  its requester in its own thread. Anything else is refused with a fixed
  reason (`unknown_job`, `wrong_thread`, `not_requester`). A control on a
  job that already finished is refused with `job_finished` and cannot reach
  a later job in the same thread or any chat turn. Controls do not go
  through admission, so they work while the queue is full.
- **Restart.** On startup, jobs whose lease ran out while they worked are
  marked interrupted (or expired, past their deadline). They never run
  again, so no write or post repeats. Queued jobs stay queued; a queued job
  past its deadline expires instead of starting.

## Background Implementer

Each process has an Implementer runner. While it is off, the loop claims
nothing and the chat tools are not offered. It is off unless
`HOOT_BACKGROUND_IMPLEMENTER` is set. Then `hoot serve` turns it on at
startup in the same step that turns on the chat sandbox tools
(`sandbox::live::install`): only on a host that passed every readiness check
(`hoot check`), whose leftover VMs were reaped, and that has a QEMU
supervisor. On a host without KVM, or that is not ready for another reason,
both stay off and nothing else changes. Jobs whose lease ran out are closed
at startup either way.

The run loop is tested against a scripted model with this host's real QEMU
supervisor code driving a fake QEMU that serves the real guest daemon. The
same scenario that `make test-db` runs against the fake QEMU runs against
real KVM and the real image with `make test-implementer-kvm`; it has not yet
been run on a KVM host (see "What is left" below).

- **Chat tools.** `implementation_start`, `implementation_status`,
  `implementation_steer` and `implementation_stop` are offered in an
  ordinary chat turn exactly where the sandbox tools are: in a turn a person
  started, on a host with a VM supervisor, in a channel whose sandbox
  permission is on, and only once the runner is on.
- **Starting.** A start takes a task and optionally the same repository
  arguments as `sandbox_start`. The repository connection and commit are
  pinned before queueing and cannot change through steering. The Implementer model is pinned at admission (the
  chosen model, or the chat model) and stored with the job, never with a
  key, together with the channel's scope and sandbox revisions the turn was
  offered the tools under. The tool answers as soon as the job is queued, so
  the chat turn ends with a short acknowledgement. A second start from the
  same message, or in a thread whose job is still running, returns that
  job's status.
- **Progress message and Stop.** When a job is queued, Hoot posts one
  progress message in the thread with a Stop button bound to that job. A
  click is honoured only on that exact message, in that thread, from the
  person who started the job. It stops the job directly, never through the
  chat queue, so it works while the queue is full and while a chat turn runs
  in the same thread. Anyone else, or a click on a job that already ended,
  is told so privately and nothing changes. The same message shows the current activity and up to three recent
  steps as a checklist. Hoot groups rapid updates and marks failed steps.
  It uses fixed labels to keep commands, output and file contents private.
  The Stop button disappears when the job ends.
- **The run.** A worker claims one queued job at a time under the job's own
  lease, renewed every ten seconds, and its absolute deadline. It starts the
  job's own VM and runs a Rig agent with workspace tools only.
  `sandbox_exec` (a shell command, in the foreground or the background),
  `sandbox_poll` (more output of a command still running) and
  `sandbox_edit` (add, change or delete files). The agent can also use
  `view_image` on eligible routes and `send_file` to select final files. Hoot
  owns delivery after teardown. The agent has no chat memory, MCP,
  connectors, nested agents, Slack or GitHub writes, and any other tool name
  is refused when the model asks for it. Every sandbox operation asks the
  policy again, against the job's lease and the revisions stored with it.
- **Before every model turn** the worker checks the stop signal, rechecks
  the pinned model against the live catalog (a model that left the catalog,
  lost tool calls or got more expensive stops the job), checks the deadline
  and checks the channel’s monthly balance before taking new directions.
  Each paid dispatch reserves funds against that same live balance, including
  retries and private previews. A running job stops if the next request
  cannot fit. Tool calls and spend remain visible in the job’s totals. The
  worker enforces the absolute deadline, lease and Stop independently.
- **The job's VM.** The VM is bound to the job's own lease in
  `implementer_jobs` the way a chat turn's VM is bound to its read lease in
  `queue_runs`, with the same rules described under "Who owns a VM" below.
  The VM lives only while the job is working (or blocked) with the token it
  had at start, before its lease runs out and before its deadline, and while
  the channel still allows the sandbox under the scope and sandbox revisions
  stored with the job. The VM's own watchdog checks this every two seconds
  and before every call into the guest, so a Stop (in this process or
  another), a lost lease, a reconciled job, the deadline, a paused channel or
  Hoot, or the sandbox turned off stops the VM even while a command runs.
  The worker also tears it down when the run ends. The VM gets a fresh disk,
  is never reused after teardown, and there is no fallback to running on the
  host. Repository mode stays denied.
- **One VM per thread.** A thread has one sandbox writer at a time, a job's
  or a chat turn's. While a job's VM holds the thread, a chat turn's
  `sandbox_start` there is refused with `implementer_holds_sandbox`, and the
  model is told the job's status, steer and stop tools still work. Any other
  start in a thread whose VM is not yet proven stopped is refused with
  `thread_sandbox_busy`. A job whose thread is held by a chat turn's VM
  waits for it rather than failing, because the chat turn that started the
  job often still holds its own sandbox: its status note says "Waiting for
  this thread's sandbox", and status, steering and Stop keep working while it
  waits. It waits at most 15 minutes and never past its deadline: then it tries once more, which ends a
  live preview its requester left there, and otherwise ends as
  `thread_sandbox_busy` or expires. While a job waits, the runner in that process runs no other
  job.
- **Ending.** When the model answers, the job closes, unless directions
  arrived meanwhile: then it goes on with them. Directions that arrive when
  the job can no longer apply them are reported as too late. A stop, from
  the button, the chat tool or another process, cancels the running command
  and ends the run before the next model turn. However the run ends, the VM
  is stopped and its disk deleted before anything is posted.
- **The result.** Hoot posts a short plain-text summary in the thread: how
  the job ended, numbered command outcomes reported by the guest, the
  files the edits touched, the model's own closing words (marked as not
  verified) and any directions that came too late. Before posting, after the
  VM is gone, it checks again that the channel and Hoot are not paused, the
  scope is unchanged and the sandbox is still on at the same revision. If
  not, nothing is posted. A stopped job posts no summary.
- **Restart.** Each process closes jobs whose lease ran out at startup, as
  described above, and then runs queued jobs once its runner is on. Before
  that, the host reaps every VM an earlier process left, a job's included, so
  a reconciled job keeps no VM.

### What is left

- **An end-to-end run on a real KVM host.** It passed on 2026-12-25; the
  report is under "Qualification results". Rerun it as the `hoot` account
  on each production host.
  The scenario is `pilot::implementer::kvm::implementer_runs_steers_and_stops_in_a_guest`
  (`src/pilot/implementer/kvm.rs`). It goes through the real chat turn,
  admission, runner, lease-bound VM, Stop button and delivery, with a
  scripted model and synthetic Slack:
  1. A chat turn starts a job; it is queued, acknowledged and gets a progress
     message with Stop.
  2. The runner boots the job's VM. The model writes `revenue.py` and its
     unit test, the test fails, a `sandbox_edit` fixes the code, and the
     identical command passes.
  3. A direction sent while the model works is applied once, before the next
     model turn.
  4. The summary is posted once, with both runs of the test and their real
     exit statuses (1, then 0).
  5. A second job, in another thread, runs `sleep 600`. The requester presses
     Stop mid-command; the command is cancelled, the VM torn down and nothing
     posted.
  6. No runtime directory, cgroup or unstopped VM row is left, and both
     threads are free.

  Without `HOOT_SANDBOX_QUALIFY=1` it runs against the fake QEMU in
  `make test-db`, with a `sed` command in place of the edit. With it, it uses
  the real image and the service's delegated cgroups, as `make
  test-sandbox-qualify` does, and fails at once with every readiness check
  when the host is not ready.

  On the KVM host, with the same permissions as the qualification (see
  "Supported deployment"):

  ```sh
  # A disposable PostgreSQL on loopback. The test creates and drops its own
  # database there; never point it at a production server.
  docker run -d --name hoot-kvm-pg -e POSTGRES_HOST_AUTH_METHOD=trust \
    -p 127.0.0.1:55432:5432 postgres:16

  # Rebuild the test binary and copy it where the service account can run it.
  BIN=$(cargo test --locked --all-features -p hoot --lib --no-run --message-format=json \
    | jq -r 'select(.profile.test == true and .target.name == "hoot") | .executable')
  sudo install -m 0755 "$BIN" /usr/local/libexec/hoot-smoke

  sudo systemd-run --pty --uid=hoot --gid=hoot -p SupplementaryGroups=kvm \
    -p DevicePolicy=closed -p DeviceAllow='/dev/kvm rw' -p Delegate='cpu memory io pids' \
    -p StateDirectory=hoot-sandbox -p StateDirectoryMode=0700 \
    -p NoNewPrivileges=yes -p ProtectSystem=strict -p ProtectHome=yes -p PrivateTmp=yes \
    --setenv=HOOT_SANDBOX_QUALIFY=1 \
    --setenv=RUST_MIN_STACK=8388608 \
    --setenv=HOOT_SANDBOX_IMAGE=/var/lib/hoot/images/2026.12.1/manifest.json \
    --setenv=HOOT_SANDBOX_IMAGE_SHA256=PUBLISHED_MANIFEST_DIGEST \
    --setenv=HOOT_SANDBOX_RUNTIME=/var/lib/hoot-sandbox \
    --setenv=HOOT_SANDBOX_MAX_VMS=4 \
    --setenv=DATABASE_URL=postgres://postgres@127.0.0.1:55432/postgres \
    /usr/local/libexec/hoot-smoke --ignored --nocapture --test-threads=1 \
    --exact pilot::implementer::kvm::implementer_runs_steers_and_stops_in_a_guest

  docker rm -f hoot-kvm-pg
  ```

  `cargo test` sets `RUST_MIN_STACK` from `.cargo/config.toml`; a binary run
  directly does not get it, and the test overflows its stack.

  The unit reaches PostgreSQL over the host's loopback, so do not add
  `PrivateNetwork=yes` or an `IPAddressDeny=` to it. `HOOT_SANDBOX_RUNTIME`
  must be the unit's own directory, not a running Hoot's: the test reaps
  whatever it finds there at start. Without `jq`, the `--no-run` build prints
  the binary's path on its `Executable unittests src/lib.rs` line.

  A pass ends with `test result: ok. 1 passed` and, above it, one line:

  ```text
  implementer qualification (KVM): boot … (runner start to VM ready) and … (queued to VM ready), first command …, stop press to VM gone …, teardown … (last model turn to VM stopped), orphans: runtime directories and cgroups 0, unstopped VM rows 0
  ```

  Record that line here with the host, its kernel and QEMU versions and the
  account it ran as, as for the smoke test's "Results so far". The fake QEMU
  run prints the same line with `(fake QEMU)`; its timings say nothing about
  KVM.

### Who owns a VM

A VM lives only while the run that started it holds the same token and the
sandbox policy still allows it (`src/sandbox/lease.rs`). For a chat turn
that is its read lease in `queue_runs`; for a background Implementer job,
its lease in `implementer_jobs`.

- **One writer per thread.** `sandbox_vms` allows one VM per Slack thread
  that is not yet proven stopped, whether a chat turn or an Implementer job
  owns it. A second start on the same thread is refused until the supervisor
  has proven the old guest gone. A stop that cannot be
  proven keeps the thread held until a later try or a restart proves it.
- **Stops.** Slack Stop, a lost or handed-over lease, a paused channel or
  Hoot, the sandbox turned off or turned off and on again, the run's deadline
  and an unreadable database stop the VM. A running command is rechecked
  every two seconds.
- **Operations.** Every command, edit and poll is recorded in
  `sandbox_operations` before it reaches the guest. Its result is sealed only
  while the run still owns the VM; late output from an owner that lost the run
  is dropped. Repeating an operation ID returns the sealed result, or reports
  the operation interrupted, and never runs it again.
- **Restarts.** Each guest's runtime directory and cgroup are named after
  its VM row. When `hoot serve` starts on a host that `hoot check` reports
  ready, it builds the VM manager and, before any VM opens, reaps every guest
  the host still holds: it kills what runs in the guest's cgroup, removes the
  cgroup and runtime directory, frees the thread and marks unfinished
  operations interrupted. A host that is not ready runs without sandboxes.
  VMs are recorded under `HOOT_INSTANCE`, or the host name, so give each
  Hoot process on one machine its own `HOOT_INSTANCE`.
- **Delivery.** The delivery worker rechecks the sandbox from its own lease
  against the revisions recorded when the sandbox opened. If access was
  revoked in between, the reply, files and visuals are all withheld.

Shared files stay on their original host. There is no cross-host migration.

## Disposable scratch workspaces

`sandbox_start` with no arguments opens a scratch sandbox: a VM on a new,
empty disk made for that run alone, mounted at `/workspace`. It needs no
repository provider, token or repository access, and it reads nothing but
PostgreSQL before the VM is opened as "Who owns a VM" describes. A repeated
open in the same run reaches the same workspace. When the run completes, the
VM is stopped and its disk deleted. A later run, in the same thread or not, gets
another new disk, so no files, environment or browser state carry over.

Repository details such as `revision` without a repository are refused.
A run records its mode when it opens. Scratch files cannot become a
repository result by running Git commands. The mode is stored and sent as
`{"mode":"scratch"}`, with no repository or revision field.
`src/sandbox/workspace.rs` holds this rule.
