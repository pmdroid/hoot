#!/bin/sh
# Build the Hoot guest image: a kernel, its initrd and a read-only ext4 root
# file system, plus packages.lock, manifest.json and SHA256SUMS.
#
#   sudo images/guest/build.sh OUT
#   sudo GUESTD=target/release/hoot-guestd GUESTD_VERSION=0.1.0 \
#       images/guest/build.sh OUT
#
# Run it as root on a disposable Debian 13 (trixie) build host with
# mmdebstrap, e2fsprogs, npm and python3. The build downloads packages from
# snapshot.debian.org, and Playwright and mise from the npm registry, each
# checked against its lockfile. The guest itself never downloads anything. Without GUESTD, the image carries the development
# fixture in place of hoot-guestd, and Hoot reports it as not ready for a
# pilot. See README.md for verifying, upgrading and rolling back.
set -eu

die() { echo "build.sh: $*" >&2; exit 1; }

here=$(cd "$(dirname "$0")" && pwd)
[ $# -eq 1 ] || die "usage: build.sh OUT (an empty or missing directory)"
out=$1
[ "$(id -u)" -eq 0 ] || die "run as root: mmdebstrap needs it to build the root file system"
for tool in mmdebstrap mke2fs e2fsck npm python3 sha256sum; do
	command -v "$tool" >/dev/null || die "missing $tool"
done

# shellcheck source=pins.env
. "$here/pins.env"
export SOURCE_DATE_EPOCH
export LC_ALL=C.UTF-8 TZ=UTC

if [ -n "${GUESTD:-}" ]; then
	[ -f "$GUESTD" ] && [ -n "${GUESTD_VERSION:-}" ] ||
		die "GUESTD must be a built hoot-guestd binary and GUESTD_VERSION its version"
	guestd=$(cd "$(dirname "$GUESTD")" && pwd)/$(basename "$GUESTD")
	daemon_args="--daemon guestd --daemon-version $GUESTD_VERSION --daemon-sha256 $(sha256sum "$guestd" | cut -d' ' -f1)"
else
	guestd=
	daemon_args="--daemon fixture"
	echo "build.sh: no GUESTD given; the image carries the development fixture" >&2
fi

mkdir -p "$out"
out=$(cd "$out" && pwd)
[ -z "$(ls -A "$out")" ] || die "$out is not empty"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT INT TERM
root=$work/root

# The rootfs/ overlay as root owns it in the image. sync-in extracts the
# overlay's top directories over /, /etc and /usr, with their owner and
# mode, so a checkout owned by the building user must not reach the image.
cp -R "$here/rootfs" "$work/rootfs"
chown -R 0:0 "$work/rootfs"
find "$work/rootfs" -type d -exec chmod 0755 {} +
find "$work/rootfs" -type f -perm -u+x -exec chmod 0755 {} +
find "$work/rootfs" -type f ! -perm -u+x -exec chmod 0644 {} +

# Playwright from its lockfile, with no browser download. It drives the
# image's own Chromium.
mkdir "$work/playwright"
cp "$here/playwright/package.json" "$here/playwright/package-lock.json" "$work/playwright/"
(cd "$work/playwright" && PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1 \
	npm ci --ignore-scripts --omit=dev --no-audit --no-fund --loglevel=error)

# mise from its lockfile, which pins the release and its sha512. The image
# carries the binary and a system configuration that keeps it offline; Hoot
# resolves every runtime a job uses on the host (src/sandbox/runtimes.rs).
mkdir "$work/mise"
cp "$here/mise/package.json" "$here/mise/package-lock.json" "$work/mise/"
(cd "$work/mise" && npm ci --ignore-scripts --omit=dev --no-audit --no-fund --loglevel=error)
mise_bin=$work/mise/node_modules/@jdxcode/mise-linux-x64/bin/mise
mise_version=$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["packages"]["node_modules/@jdxcode/mise-linux-x64"]["version"])' "$here/mise/package-lock.json")
[ -f "$mise_bin" ] || die "the mise package has no bin/mise"
mise_reported=$(env -i HOME="$work/mise-home" PATH=/usr/bin:/bin MISE_OFFLINE=1 "$mise_bin" --version)
case "$mise_reported" in
"$mise_version "*) ;;
*) die "mise reports '$mise_reported', the lockfile pins $mise_version" ;;
esac

packages=$(sed -e 's/#.*//' -e '/^[[:space:]]*$/d' "$here/packages.txt" | tr -d ' \t' | paste -sd, -)
snapshot=https://snapshot.debian.org/archive
image_id="$IMAGE_NAME-$IMAGE_VERSION"

mmdebstrap \
	--mode=root \
	--variant=minbase \
	--format=directory \
	--include="$packages" \
	--aptopt='Acquire::Check-Valid-Until "false"' \
	--aptopt='Acquire::Retries "3"' \
	--aptopt='APT::Install-Recommends "false"' \
	--dpkgopt='path-exclude=/usr/share/doc/*' \
	--dpkgopt='path-include=/usr/share/doc/*/copyright' \
	--dpkgopt='path-exclude=/usr/share/man/*' \
	--dpkgopt='path-exclude=/usr/share/info/*' \
	--customize-hook="sync-in '$work/rootfs' /" \
	--customize-hook="mkdir -p \"\$1/opt/hoot/playwright\"" \
	--customize-hook="mkdir -p \"\$1/opt/hoot/runtimes\"" \
	--customize-hook="sync-in '$work/playwright' /opt/hoot/playwright" \
	--customize-hook="install -D -m 0755 '$mise_bin' \"\$1/usr/local/bin/mise\"" \
	--customize-hook="echo '$image_id' > \"\$1/usr/lib/hoot/image-id\"" \
	--customize-hook="'$here/customize.sh' \"\$1\" '$SANDBOX_UID' '$guestd'" \
	--customize-hook="mkdir -p '$work/boot' && cp \"\$1\"/boot/vmlinuz-* \"\$1\"/boot/initrd.img-* '$work/boot/'" \
	--customize-hook="chroot \"\$1\" dpkg-query -W -f '\${Package}\t\${Version}\n' | LC_ALL=C sort > '$out/packages.lock'" \
	--customize-hook="rm -f \"\$1\"/boot/vmlinuz-* \"\$1\"/boot/initrd.img-* \"\$1\"/boot/System.map-* \"\$1\"/boot/config-*" \
	"$DEBIAN_SUITE" "$root" \
	"deb $snapshot/debian/$DEBIAN_SNAPSHOT $DEBIAN_SUITE main" \
	"deb $snapshot/debian/$DEBIAN_SNAPSHOT $DEBIAN_SUITE-updates main" \
	"deb $snapshot/debian-security/$DEBIAN_SNAPSHOT $DEBIAN_SUITE-security main"

# Exactly one kernel, with its initrd.
set -- "$work"/boot/vmlinuz-*
[ $# -eq 1 ] && [ -f "$1" ] || die "expected one kernel in /boot, found: $*"
kernel_version=${1##*/vmlinuz-}
cp "$1" "$out/vmlinuz"
cp "$work/boot/initrd.img-$kernel_version" "$out/initrd.img"

# No file newer than the snapshot, so timestamps do not depend on build time.
find "$root" -xdev -newermt "@$SOURCE_DATE_EPOCH" -exec touch --no-dereference --date="@$SOURCE_DATE_EPOCH" {} +

# A read-only root needs no journal and no reserved blocks. Size it to its
# content plus room for ext4 metadata and the slack in pins.env.
used_kib=$(du -sk -x "$root" | cut -f1)
size_mib=$(((used_kib * 115 / 100) / 1024 + ROOTFS_SLACK_MIB))
E2FSPROGS_FAKE_TIME=$SOURCE_DATE_EPOCH mke2fs -q -F -t ext4 -b 4096 -m 0 -L hoot-root \
	-O ^has_journal,^resize_inode \
	-U "$ROOTFS_UUID" \
	-E "hash_seed=$ROOTFS_HASH_SEED,root_owner=0:0,lazy_itable_init=0,nodiscard" \
	-d "$root" "$out/rootfs.ext4" "${size_mib}M"
e2fsck -fn "$out/rootfs.ext4" >/dev/null

# shellcheck disable=SC2086 # daemon_args holds separate options on purpose
python3 -I "$here/manifest.py" create "$out" \
	--pins "$here/pins.env" \
	--playwright-lock "$here/playwright/package-lock.json" \
	--mise-lock "$here/mise/package-lock.json" \
	--kernel-version "$kernel_version" \
	$daemon_args
python3 -I "$here/manifest.py" verify "$out/manifest.json"
