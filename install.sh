#!/bin/sh
# Installs the hoot executable from the latest GitHub release and starts the
# setup wizard.
#
#   curl -fsSL https://raw.githubusercontent.com/pmdroid/hoot/main/install.sh | sh
#
# Settings, all optional:
#   HOOT_VERSION      Release tag to install, such as v0.2.0. Default: latest.
#   HOOT_INSTALL_DIR  Where to put hoot. Default: /usr/local/bin when it is
#                     writable, otherwise ~/.local/bin.
#   HOOT_NO_INIT=1    Install only; skip hoot init.
#
# The archive is checked against the SHA-256 the release publishes before
# anything is installed. Supported: Linux and macOS on x86_64 and arm64.

set -eu

REPO="pmdroid/hoot"

say() {
	printf '%s\n' "$*"
}

fail() {
	printf 'hoot install: %s\n' "$*" >&2
	exit 1
}

target() {
	os=$(uname -s)
	arch=$(uname -m)
	case "$arch" in
	x86_64 | amd64) arch=x86_64 ;;
	aarch64 | arm64) arch=aarch64 ;;
	*) fail "no release for the $arch processor; build from source instead (see docs/installation.md)" ;;
	esac
	case "$os" in
	Linux) printf '%s-unknown-linux-gnu' "$arch" ;;
	Darwin) printf '%s-apple-darwin' "$arch" ;;
	*) fail "no release for $os; Hoot runs on Linux and macOS" ;;
	esac
}

download() {
	if command -v curl >/dev/null 2>&1; then
		curl --proto '=https' --tlsv1.2 -fsSL -o "$2" "$1"
	elif command -v wget >/dev/null 2>&1; then
		wget -q --https-only -O "$2" "$1"
	else
		fail "needs curl or wget"
	fi
}

sha256() {
	if command -v sha256sum >/dev/null 2>&1; then
		sha256sum "$1" | cut -d ' ' -f 1
	elif command -v shasum >/dev/null 2>&1; then
		shasum -a 256 "$1" | cut -d ' ' -f 1
	else
		fail "needs sha256sum or shasum to check the download"
	fi
}

install_dir() {
	if [ -n "${HOOT_INSTALL_DIR:-}" ]; then
		printf '%s' "$HOOT_INSTALL_DIR"
	elif [ -d /usr/local/bin ] && [ -w /usr/local/bin ]; then
		printf '/usr/local/bin'
	else
		printf '%s/.local/bin' "$HOME"
	fi
}

main() {
	name="hoot-$(target)"
	version="${HOOT_VERSION:-latest}"
	if [ "$version" = latest ]; then
		base="https://github.com/$REPO/releases/latest/download"
	else
		base="https://github.com/$REPO/releases/download/$version"
	fi

	tmp=$(mktemp -d)
	trap 'rm -rf "$tmp"' EXIT INT TERM

	say "Downloading $name ($version)"
	download "$base/$name.tar.gz" "$tmp/$name.tar.gz" ||
		fail "could not download $base/$name.tar.gz"
	download "$base/$name.tar.gz.sha256" "$tmp/$name.tar.gz.sha256" ||
		fail "could not download the checksum for $name.tar.gz"

	expected=$(cut -d ' ' -f 1 <"$tmp/$name.tar.gz.sha256")
	actual=$(sha256 "$tmp/$name.tar.gz")
	if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
		fail "checksum mismatch for $name.tar.gz; nothing was installed"
	fi

	tar -xzf "$tmp/$name.tar.gz" -C "$tmp" hoot

	dir=$(install_dir)
	mkdir -p "$dir"
	cp "$tmp/hoot" "$dir/hoot.new"
	chmod 0755 "$dir/hoot.new"
	mv -f "$dir/hoot.new" "$dir/hoot"
	say "Installed $("$dir/hoot" --version) to $dir/hoot"

	case ":$PATH:" in
	*":$dir:"*) hoot="hoot" ;;
	*)
		hoot="$dir/hoot"
		say "$dir is not on your PATH. Add it, or run $dir/hoot."
		;;
	esac

	if [ "${HOOT_NO_INIT:-}" = 1 ]; then
		say "Next: run $hoot init to set up Hoot."
		return
	fi
	# Piped through sh, standard input is this script, so the wizard reads
	# the terminal directly.
	if ! (: </dev/tty) 2>/dev/null; then
		say "No terminal to ask questions in. Next: run $hoot init."
		return
	fi
	say ""
	say "Starting $hoot init. It writes hoot.env in $(pwd)."
	"$dir/hoot" init </dev/tty
}

main "$@"
