#!/bin/sh
# Test the actual entry point offline. A path argument supplies the exact
# files selected by the release publisher; otherwise create a local fixture.
set -eu
root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM
mkdir "$tmp/shims" "$tmp/bin" "$tmp/dist" "$tmp/work"
if [ "$#" -eq 1 ]; then
	cp "$1"/hoot-*.tar.gz "$1"/hoot-*.tar.gz.sha256 "$tmp/dist/"
else
	cat > "$tmp/hoot" <<'SH'
#!/bin/sh
[ "${1:-}" = --version ] || exit 99
printf 'hoot fixture\n'
SH
	chmod +x "$tmp/hoot"
	for target in x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu x86_64-apple-darwin aarch64-apple-darwin; do
		name="hoot-$target.tar.gz"
		tar -czf "$tmp/dist/$name" -C "$tmp" hoot
		(cd "$tmp/dist" && sha256sum "$name" > "$name.sha256")
	done
fi
cat > "$tmp/shims/uname" <<'SH'
#!/bin/sh
case "$1" in
-s) printf '%s\n' "$TEST_OS" ;;
-m) printf '%s\n' "$TEST_ARCH" ;;
*) exit 1 ;;
esac
SH
cat > "$tmp/shims/curl" <<'SH'
#!/bin/sh
set -eu
while [ "$#" -gt 0 ]; do
	case "$1" in
	-o) out="$2"; shift 2 ;;
	--proto) shift 2 ;;
	-*) shift ;;
	*) url="$1"; shift ;;
	esac
done
if [ "${HOOT_VERSION:-latest}" = latest ]; then
	base="https://github.com/pmdroid/hoot/releases/latest/download"
else
	base="https://github.com/pmdroid/hoot/releases/download/$HOOT_VERSION"
fi
case "$url" in
"$base/hoot-$TEST_TARGET.tar.gz" | "$base/hoot-$TEST_TARGET.tar.gz.sha256") ;;
*) exit 1 ;;
esac
cp "$RELEASE_FIXTURE/${url##*/}" "$out"
SH
chmod +x "$tmp/shims/"*
export RELEASE_FIXTURE="$tmp/dist"
export HOOT_INSTALL_DIR="$tmp/bin"
export INSTALLER="$root/install.sh"
PATH="$tmp/shims:$PATH"
export PATH
unset HOOT_NO_INIT HOOT_VERSION
cd "$tmp/work"
printf 'existing local configuration\n' > hoot.env
printf 'existing service configuration and key\n' > "$tmp/external.env"
cp hoot.env "$tmp/local.before"
cp "$tmp/external.env" "$tmp/external.before"
printf '#!/bin/sh\nprintf "old binary\\n"\n' > "$tmp/old"
assert_preserved_config() {
	cmp hoot.env "$tmp/local.before"
	cmp "$tmp/external.env" "$tmp/external.before"
}
# Use a pseudo-terminal, because the original installer launched the wizard
# only when a TTY was available. Successful upgrades must never invoke init.
run_installer() {
	if command -v script >/dev/null 2>&1; then
		script -qec 'sh "$INSTALLER"' /dev/null
	else
		sh "$INSTALLER"
	fi
}
for mapping in 'Linux x86_64 x86_64-unknown-linux-gnu' 'Linux aarch64 aarch64-unknown-linux-gnu' 'Darwin x86_64 x86_64-apple-darwin' 'Darwin arm64 aarch64-apple-darwin'; do
	set -- $mapping
	export TEST_OS="$1" TEST_ARCH="$2" TEST_TARGET="$3"
	for tag in latest v0.0.0-test; do
		export HOOT_VERSION="$tag"
		cp "$tmp/old" "$HOOT_INSTALL_DIR/hoot"
		chmod +x "$HOOT_INSTALL_DIR/hoot"
		run_installer
		[ "$("$HOOT_INSTALL_DIR/hoot" --version)" = "hoot fixture" ]
		assert_preserved_config
	done
done
export TEST_OS=Linux TEST_ARCH=x86_64 TEST_TARGET=x86_64-unknown-linux-gnu
export HOOT_VERSION=latest HOOT_NO_INIT=1
# Fresh explicit binary-only install still works without creating a config.
mkdir "$tmp/fresh"
(cd "$tmp/fresh" && run_installer && [ ! -e hoot.env ])
cp "$tmp/old" "$HOOT_INSTALL_DIR/hoot"
chmod +x "$HOOT_INSTALL_DIR/hoot"
sidecar="$RELEASE_FIXTURE/hoot-$TEST_TARGET.tar.gz.sha256"
mv "$sidecar" "$tmp/original.sha256"
if run_installer > "$tmp/missing.log" 2>&1; then
	echo "accepted missing checksum" >&2; exit 1
fi
grep -q 'could not download the checksum' "$tmp/missing.log"
cmp "$HOOT_INSTALL_DIR/hoot" "$tmp/old"
printf '%064d\n' 0 > "$sidecar"
if run_installer > "$tmp/bad.log" 2>&1; then
	echo "accepted corrupt checksum" >&2; exit 1
fi
grep -q 'checksum mismatch' "$tmp/bad.log"
cmp "$HOOT_INSTALL_DIR/hoot" "$tmp/old"
assert_preserved_config
printf 'Installer passed eight platform/version cases, explicit binary-only and two checksum refusals.\n'
