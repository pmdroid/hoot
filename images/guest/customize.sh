#!/bin/sh
# Called by build.sh as an mmdebstrap customize hook, after every package and
# the rootfs/ overlay are in place.
#
#   customize.sh ROOT SANDBOX_UID [GUESTD]
set -eu

root=$1
uid=$2
guestd=${3:-}

die() { echo "customize.sh: $*" >&2; exit 1; }

# The unprivileged account that runs every workload. Its home and the
# workspace are mount points; init mounts fresh ones at boot.
chroot "$root" groupadd --gid "$uid" sandbox
chroot "$root" useradd --uid "$uid" --gid "$uid" --home-dir /home/sandbox \
	--no-create-home --shell /bin/bash sandbox
install -d -m 0700 -o "$uid" -g "$uid" "$root/home/sandbox"
install -d -m 0755 -o "$uid" -g "$uid" "$root/workspace"
install -d -m 0700 "$root/root"

# The guest daemon, or the development fixture when none was built.
install -d -m 0755 "$root/usr/libexec/hoot"
if [ -n "$guestd" ]; then
	install -m 0755 "$guestd" "$root/usr/libexec/hoot/hoot-guestd"
	rm -f "$root/usr/libexec/hoot/guestd-fixture"
fi
chmod 0755 "$root/usr/lib/hoot/init" "$root/usr/lib/hoot/run" "$root/usr/lib/hoot/smoke"
chown -R 0:0 "$root/usr/lib/hoot" "$root/usr/libexec/hoot" "$root/etc/initramfs-tools" "$root/opt/hoot"

# Rebuild the initrd with only the modules the microvm guest needs.
chroot "$root" update-initramfs -u -k all

# The standard image never carries a coding-agent CLI or a provider
# credential. Fail the build if a package brought one in.
for name in aider amp claude codex copilot cursor-agent gemini goose opencode qwen; do
	for dir in usr/local/bin usr/bin bin opt/hoot/bin; do
		[ ! -e "$root/$dir/$name" ] || die "coding-agent CLI $dir/$name in the image"
	done
done
for path in root/.config root/.npmrc root/.netrc home/sandbox/.config; do
	[ ! -e "$root/$path" ] || die "$path in the image"
done

# Nothing host-specific or left over from the build.
rm -rf "$root"/var/lib/apt/lists/* "$root"/var/cache/apt/* "$root"/var/cache/debconf/*-old \
	"$root"/var/log/* "$root"/etc/ssh/ssh_host_* "$root"/root/.npm "$root"/tmp/* "$root"/var/tmp/*
: >"$root/etc/machine-id"
