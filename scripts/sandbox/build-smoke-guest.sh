#!/bin/sh
# Builds the throwaway guest for the KVM smoke test: a read-only ext4 root
# holding a static BusyBox and scripts/sandbox/smoke-init.sh, next to a copy
# of a kernel. Needs no root and no network.
#
#   scripts/sandbox/build-smoke-guest.sh OUT_DIR [KERNEL]
#
# KERNEL defaults to the host's /boot/vmlinuz. It needs virtio-mmio (with
# command-line devices), virtio-blk, virtio-console and ext4 built in, as
# Debian and Ubuntu's generic kernels have. BUSYBOX names a static BusyBox,
# for example from the busybox-static package.
set -eu
out=${1:?usage: build-smoke-guest.sh OUT_DIR [KERNEL]}
kernel=${2:-/boot/vmlinuz}
busybox=${BUSYBOX:-$(command -v busybox)}
here=$(cd "$(dirname "$0")" && pwd)

file "$busybox" | grep -q 'statically linked' || {
	echo "$busybox is not statically linked; install busybox-static or set BUSYBOX" >&2
	exit 1
}
mkdir -p "$out"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/bin" "$stage/dev" "$stage/proc" "$stage/sys" "$stage/tmp"
cp "$busybox" "$stage/bin/busybox"
cp "$here/smoke-init.sh" "$stage/init"
chmod 0755 "$stage/bin/busybox" "$stage/init"
rm -f "$out/root.img"
truncate -s 32M "$out/root.img"
mke2fs -q -t ext4 -L hoot-smoke -d "$stage" "$out/root.img"
cp "$kernel" "$out/vmlinuz"
chmod 0644 "$out/root.img" "$out/vmlinuz"
cd "$out" && sha256sum vmlinuz root.img
