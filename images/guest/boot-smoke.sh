#!/bin/sh
# Boot a built guest image once under KVM and run its smoke test.
#
#   images/guest/boot-smoke.sh OUT [MANIFEST_SHA256]
#
# OUT is a build.sh output directory. The script verifies the artifacts, makes
# an empty sparse workspace disk (the guest formats it), boots with
# hoot.mode=smoke, prints the guest's
# HOOT_SMOKE_RESULT line and exits 0 only when every check passed. It never
# falls back to emulation without KVM. Everything it creates lives in one
# temporary directory that is removed on exit.
#
# The QEMU flags follow the launch in src/sandbox/qemu.rs (PAS-4538), plus
# the initrd this image boots with.
set -eu

die() { echo "boot-smoke.sh: $*" >&2; exit 1; }

here=$(cd "$(dirname "$0")" && pwd)
[ $# -ge 1 ] || die "usage: boot-smoke.sh OUT [MANIFEST_SHA256]"
out=$(cd "$1" && pwd)
qemu=${QEMU:-qemu-system-x86_64}
timeout=${HOOT_SMOKE_TIMEOUT:-180}

[ -c /dev/kvm ] || die "/dev/kvm is missing; this test never runs without KVM"
[ -r /dev/kvm ] && [ -w /dev/kvm ] || die "no read and write access to /dev/kvm"
command -v "$qemu" >/dev/null || die "missing $qemu"

if [ $# -ge 2 ]; then
	python3 -I "$here/manifest.py" verify "$out/manifest.json" --sha256 "$2"
else
	python3 -I "$here/manifest.py" verify "$out/manifest.json"
fi
cmdline=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["kernel"]["cmdline"])' "$out/manifest.json")

run=$(mktemp -d)
trap 'rm -rf "$run"' EXIT INT TERM
truncate -s 1G "$run/workspace.img"

started=$(date +%s)
set +e
timeout --kill-after=10 "$timeout" env -i PATH=/usr/bin:/bin "$qemu" \
	-machine microvm,accel=kvm,pit=off,pic=off,isa-serial=off,rtc=on \
	-cpu host -smp 2 -m 2048 -bios qboot.rom \
	-nodefaults -no-user-config -display none -no-reboot \
	-nic none \
	-sandbox on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny \
	-kernel "$out/vmlinuz" -initrd "$out/initrd.img" \
	-append "$cmdline hoot.mode=smoke" \
	-drive "id=root,file=$out/rootfs.ext4,format=raw,if=none,readonly=on" \
	-device virtio-blk-device,drive=root \
	-drive "id=work,file=$run/workspace.img,format=raw,if=none" \
	-device virtio-blk-device,drive=work \
	-device virtio-serial-device,max_ports=2 \
	-chardev "file,id=console,path=$run/console.log" \
	-device virtconsole,chardev=console \
	-chardev "socket,id=guestd,path=$run/guestd.sock,server=on,wait=off" \
	-device virtserialport,chardev=guestd,name=org.hoot.guestd.0 \
	</dev/null
status=$?
set -e
elapsed=$(($(date +%s) - started))

result=$(grep -a '^HOOT_SMOKE_RESULT ' "$run/console.log" | tail -n 1 || true)
if [ -z "$result" ]; then
	tail -n 40 "$run/console.log" >&2 || true
	die "no smoke result after ${elapsed}s (QEMU exit status $status)"
fi
echo "$result"
echo "boot-smoke.sh: guest finished in ${elapsed}s"
echo "$result" | python3 -I -c 'import json,sys; sys.exit(0 if json.loads(sys.stdin.read().split(" ",1)[1])["ok"] else 1)'
