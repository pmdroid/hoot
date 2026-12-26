# Hoot guest image

The guest image is what every sandbox VM boots: a Debian 13 (trixie) kernel,
its initrd and a read-only ext4 root file system. It is built once, verified
by digest and never written to. By default, every VM gets a fresh workspace disk.

## What it contains

- **Runtimes:** Python 3 and Node.js from Debian, for offline scratch
  calculations, with `unittest` and `node --test` for small test suites.
- **Source tools:** Git, ripgrep, Bash and the standard shell utilities, `jq`,
  and Debian's `build-essential` (`gcc`, `g++`, `make`, `libc6-dev`,
  `dpkg-dev`) for compiled fixtures and native builds.
- **mise:** the release pinned in `mise/package-lock.json`, at
  `/usr/local/bin/mise`, with `/etc/mise/config.toml` keeping it offline and
  every automatic install off. Other language toolchains are not in the
  image: Hoot selects and resolves approved runtimes per job (see
  [docs/sandbox.md](../../docs/sandbox.md#language-runtimes-from-misetoml)).
- **Browser:** Debian's Chromium, its fonts and libraries, and Playwright
  (`playwright-core`, pinned in `playwright/package-lock.json`) under
  `/opt/hoot/playwright`. Playwright drives `/usr/bin/chromium` and never
  downloads a browser. Browser behavior is qualified in the visual milestone,
  not here.
- **Guest init** (`rootfs/usr/lib/hoot/init`): mounts fresh tmpfs for `/tmp`,
  `/run` and the workload home, mounts the workspace disk and, when the host
  attaches one, the read-only `hoot-runtimes` disk at `/opt/hoot/runtimes`,
  brings up loopback only, names the virtio-serial ports and makes them
  root-only, then hands PID 1 to `tini`.
- **Guest daemon:** `hoot-guestd` (PAS-4541) at `/usr/libexec/hoot/hoot-guestd`
  when the build is given one. Until then, a development fixture that
  announces the image on the `org.hoot.guestd.0` port and echoes lines.
- **Workload account:** `sandbox` (uid 1000). Workloads run under `setpriv`
  with no capabilities, `no_new_privs` and a clean environment.

The image has no coding-agent CLI and no provider credential. The build fails
if a package brings one in, and the smoke test checks again.

## Inputs and outputs

| File | Purpose |
| --- | --- |
| `pins.env` | Debian snapshot, image version, timestamps and file system IDs |
| `packages.txt` | Debian packages in the image |
| `playwright/` | Playwright's pinned npm lockfile |
| `mise/` | mise's pinned npm lockfile, with its sha512 |
| `rootfs/` | Files copied over the installed packages |
| `build.sh`, `customize.sh` | The build |
| `manifest.py` | Writes and verifies `manifest.json` |
| `boot-smoke.sh` | Boots a built image under KVM and runs the smoke test |
| `manifest.example.json` | The manifest format, with digests of placeholder files |

A build writes to its output directory:

- `vmlinuz`, `initrd.img`: the kernel and an initrd that loads `virtio_mmio`,
  `virtio_blk`, `virtio_console` and `ext4`.
- `rootfs.ext4`: the raw root file system, labelled `hoot-root`, with the
  fixed UUID from `pins.env`. The kernel finds it by that UUID.
- `packages.lock`: every installed Debian package and version.
- `manifest.json`: schema version, image version and Debian snapshot, each
  artifact's file name, size and SHA-256, the kernel version and command line,
  the daemon kind, version and digest, the main runtime versions and the
  lowest supported QEMU.
- `SHA256SUMS`: the same digests for `sha256sum -c`, plus the manifest's own.

## Building

On a disposable Debian 13 build host, as root, with `mmdebstrap`,
`e2fsprogs`, `npm` and `python3`:

```sh
sudo images/guest/build.sh /srv/hoot-images/2026.12.4
# with the guest daemon:
sudo GUESTD=target/x86_64-unknown-linux-musl/release/hoot-guestd GUESTD_VERSION=0.1.0 \
    images/guest/build.sh /srv/hoot-images/2026.12.4
```

For workspace file delivery and `view_image`, build `hoot-guestd` from this
revision and use the second command. Its `export` helper runs as the workload
account and decodes PNG and JPEG files inside the guest. The host receives
bounded pixels and creates a fresh PNG. Older daemons cannot export files.

The build downloads packages from snapshot.debian.org at the timestamp in
`pins.env`, and Playwright and mise from the npm registry, each checked
against its lockfile. It runs the mise binary once on the build host to
confirm its version. It prints the manifest's
digest at the end. Publish that digest with the image: operators pin it.

Timestamps inside the image are clamped to `SOURCE_DATE_EPOCH`, and the file
system UUID and hash seed are fixed, so rebuilding from the same commit gives
the same package versions and the same manifest fields. Byte-for-byte equal
`rootfs.ext4` files across build hosts have not been verified yet. To check a
published image, rebuild it and compare `packages.lock` and the runtime
versions.

## Verifying

```sh
python3 -I images/guest/manifest.py verify /srv/hoot-images/2026.12.4/manifest.json \
    --sha256 PUBLISHED_MANIFEST_DIGEST
images/guest/boot-smoke.sh /srv/hoot-images/2026.12.4 PUBLISHED_MANIFEST_DIGEST
```

`boot-smoke.sh` needs `/dev/kvm`. It never falls back to emulation. It boots
with `hoot.mode=smoke`, and the guest runs `rootfs/usr/lib/hoot/smoke` as the
workload account. That test checks:

- the workload is unprivileged and cannot open the control port;
- the workspace starts empty;
- the root is read-only ext4 on a virtio-mmio block device, with a console;
- only loopback exists, and a TCP echo works over it;
- Python and Node.js each read the same JSON and write a fixture;
- `rg --files`, a content search and a local `git diff`;
- a small offline test suite (`unittest`, `node --test`, `make` with `cc`);
- Playwright loads and Chromium is present;
- no coding-agent CLI or credential-like environment variable.

It prints one `HOOT_SMOKE_RESULT {...}` line with each check and the tool
versions. `boot-smoke.sh` uses the same QEMU flags as Hoot's launch in
`src/sandbox/qemu.rs`, plus `-initrd`: the Debian kernel loads its
virtio-mmio, block, console and ext4 drivers from the initrd.

## Installing on a Hoot host

1. Copy the output directory to the host, owned by root and readable by the
   Hoot service account, for example `/var/lib/hoot/images/2026.12.4`.
2. Point Hoot at it and pin the manifest digest:

   ```sh
   HOOT_SANDBOX_IMAGE=/var/lib/hoot/images/2026.12.4/manifest.json
   HOOT_SANDBOX_IMAGE_SHA256=PUBLISHED_MANIFEST_DIGEST
   HOOT_SANDBOX_RUNTIME=/run/hoot-sandbox     # private (0700), owned by the service account
   ```

   `HOOT_SANDBOX_QEMU` and `HOOT_SANDBOX_QEMU_IMG` override the QEMU programs
   found on `PATH`.
3. Run `hoot check`. Its `Sandbox:` section reports, for this host:
   - **image:** the pinned manifest and every artifact's size and digest;
   - **kvm:** read and write access to `/dev/kvm` and the KVM API version;
   - **qemu:** version against the manifest's minimum, the microvm machine
     and KVM acceleration;
   - **qemu_img:** the same release as QEMU, and that it reads the root image;
   - **storage:** a private runtime directory with room for one VM's workspace;
   - **confinement:** seccomp, and Landlock where the kernel has it;
   - **cgroups:** cgroup v2 with cpu, memory and pids delegated to the service.

   Each failing check says why. Sandbox tools are offered only when no check
   is unavailable. A missing or changed artifact, or a manifest that does not
   match the pinned digest, turns them off. The rest of Hoot, including the
   read-only repository tools, starts and works without any of this.

The workspace is the VM's second virtio disk: an empty sparse file, as Hoot's
launch creates it. The guest formats a disk with no signature as ext4,
labelled `hoot-workspace`, and mounts it at `/workspace` for the workload
account. It refuses a disk that already holds anything else.

For [shared scratch workspaces](../../docs/sandbox.md#sharing-scratch-files-in-a-slack-thread),
the host sends `hoot.workspace=create` or `hoot.workspace=resume`. Both
require a disk. Resume also requires the existing ext4 signature and label,
so a damaged disk cannot silently become a new workspace. The home and
temporary directories still use fresh tmpfs mounts on every boot.

## Upgrading, replacing and rolling back

Keep each image in its own versioned directory and never change one in place.

1. Change `pins.env` (a newer snapshot for security updates, a new
   `IMAGE_VERSION`), `packages.txt`, `playwright/` or `mise/` in a
   reviewed commit. To move mise to a new release, change its version in
   `mise/package.json` and run
   `npm install --package-lock-only --ignore-scripts` in `mise/`.
2. Build into a new directory, verify it and run `boot-smoke.sh` on a KVM
   host.
3. On each Hoot host, copy the new directory next to the old one, set
   `HOOT_SANDBOX_IMAGE` and `HOOT_SANDBOX_IMAGE_SHA256` to the new manifest,
   run `hoot check` and restart Hoot. New VMs use the new image. VMs already
   running keep the files they opened.
4. To roll back, point both settings at the previous directory again and
   restart. Remove an old directory only once no host refers to it.

An image with the development fixture shows as a warning in `hoot check`.
Use it only while the daemon is in development. Before a pilot, build with
the real `hoot-guestd`, verify it, and rehearse one replacement and one
rollback as above.

## Tests

```sh
python3 -I -m unittest discover -s images/guest/tests
cargo test --lib sandbox::readiness
cargo test --lib sandbox::runtimes
```
