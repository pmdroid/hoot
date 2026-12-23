#!/bin/sh
# Verify the files handed to gh, without creating a release.
set -eu
root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM
mkdir "$tmp/dist" "$tmp/bin" "$tmp/published"
cat > "$tmp/bin/gh" <<'SH'
#!/bin/sh
set -eu
[ "$1 $2 $3 $4 $5 $6" = "release create v0.0.0-test --title v0.0.0-test --generate-notes" ]
shift 6
[ "$#" -eq 9 ]
for asset do
	cp "$asset" "$PUBLISHED/"
done
SH
chmod +x "$tmp/bin/gh"
# Package an executable fixture in the same layout as the four builds.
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
# Unrelated artifacts must not accidentally be published.
touch "$tmp/dist/unrelated.tar.gz" "$tmp/dist/unrelated.tar.gz.sha256"
export PUBLISHED="$tmp/published"
PATH="$tmp/bin:$PATH" sh "$root/scripts/release-assets.sh" publish "$tmp/dist" v0.0.0-test
[ "$(find "$PUBLISHED" -type f | wc -l | tr -d ' ')" -eq 9 ]
for target in x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu x86_64-apple-darwin aarch64-apple-darwin; do
	name="hoot-$target.tar.gz"
	[ -f "$PUBLISHED/$name" ] && [ -f "$PUBLISHED/$name.sha256" ]
done
(cd "$PUBLISHED" && sha256sum --check SHA256SUMS)
# Once the separately developed installer lands, exercise its actual
# download path using the exact nine files the publisher selected.
if [ -f "$root/tests/check-installer.sh" ]; then
	sh "$root/tests/check-installer.sh" "$PUBLISHED"
fi
name=hoot-x86_64-unknown-linux-gnu.tar.gz.sha256
rm -rf "$PUBLISHED"
mkdir "$PUBLISHED"
mv "$tmp/dist/$name" "$tmp/missing"
if PATH="$tmp/bin:$PATH" sh "$root/scripts/release-assets.sh" publish "$tmp/dist" v0.0.0-test; then
	echo "accepted a missing checksum" >&2; exit 1
fi
[ -z "$(ls -A "$PUBLISHED")" ]
printf 'wrong\n' > "$tmp/dist/$name"
if PATH="$tmp/bin:$PATH" sh "$root/scripts/release-assets.sh" publish "$tmp/dist" v0.0.0-test; then
	echo "accepted a corrupt checksum" >&2; exit 1
fi
[ -z "$(ls -A "$PUBLISHED")" ]
printf 'Release asset selection and checksum refusal passed.\n'
