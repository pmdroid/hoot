#!/bin/busybox sh
# Init for the KVM smoke-test guest (see docs/sandbox.md). Not the production
# guest: it only reports what the guest can see, signals readiness and then
# waits for the host. Every report line starts with HOOT-SMOKE.
/bin/busybox mount -t tmpfs -o mode=0755 tmpfs /tmp
/bin/busybox mkdir /tmp/bin
/bin/busybox --install -s /tmp/bin
export PATH=/tmp/bin
mount -t proc proc /proc
mount -t sysfs sysfs /sys
# The kernel may already have mounted devtmpfs.
grep -q " /dev " /proc/mounts || mount -t devtmpfs devtmpfs /dev

say() { echo "HOOT-SMOKE $*" > /dev/hvc0; }

say "kernel $(uname -r)"
ip link set lo up
say "links $(ls /sys/class/net | tr '\n' ' ')"
if ping -c 1 -W 2 127.0.0.1 > /dev/null 2>&1; then say "loopback ok"; else say "loopback failed"; fi
say "routes $(ip route | wc -l)"
if nc -w 2 192.0.2.1 443 < /dev/null > /dev/null 2>&1; then say "external reachable"; else say "external unreachable"; fi
devices=""
for d in /sys/bus/virtio/devices/*; do devices="$devices $(cat "$d/device")"; done
say "virtio$devices"
ports=""
for p in /sys/class/virtio-ports/*; do
	name=$(cat "$p/name" 2> /dev/null)
	[ -n "$name" ] && ports="$ports $name"
done
say "ports$ports"
say "mounts $(cut -d' ' -f3 /proc/mounts | sort -u | tr '\n' ' ')"
if touch /written 2> /dev/null; then say "root writable"; else say "root readonly"; fi
if dd if=/dev/zero of=/dev/vdb bs=4096 count=1 conv=fsync 2> /dev/null; then
	say "workspace writable $(($(cat /sys/block/vdb/size) * 512))"
else
	say "workspace failed"
fi
say ready

if grep -q "hoot.smoke=hang" /proc/cmdline; then
	# Ignores the host, so it has to stop the guest by force.
	while :; do sleep 3600; done
fi
port=""
for p in /sys/class/virtio-ports/*; do
	[ "$(cat "$p/name" 2> /dev/null)" = org.hoot.guestd.0 ] && port="/dev/$(basename "$p")"
done
# Reading the port returns end-of-file until the host connects, so keep
# trying. Init must never exit: the kernel would panic and QEMU would quit.
while :; do
	if read -r command < "$port" && [ "$command" = shutdown ]; then
		say "shutting down"
		sync
		poweroff -f
	fi
	sleep 1
done
