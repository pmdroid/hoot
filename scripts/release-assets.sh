#!/bin/sh
# The verifier and publisher use the same exact asset list.
set -eu

mode=${1:?Usage: release-assets.sh verify DIST | publish DIST TAG}
dist=${2:?Missing asset directory}
case "$mode" in
verify) [ "$#" -eq 2 ] ;;
publish) [ "$#" -eq 3 ]; tag=$3 ;;
*) echo "unknown release action: $mode" >&2; exit 1 ;;
esac

targets='x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu x86_64-apple-darwin aarch64-apple-darwin'
set --
manifest=$(mktemp "$dist/.SHA256SUMS.XXXXXX")
trap 'rm -f "$manifest"' EXIT INT TERM
for target in $targets; do
	name="hoot-$target.tar.gz"
	archive="$dist/$name"
	sidecar="$archive.sha256"
	if [ ! -f "$archive" ] || [ ! -f "$sidecar" ]; then
		echo "missing release archive or checksum for $target" >&2
		exit 1
	fi
	# The filename and digest must match the actual archive, not another
	# archive, and the sidecar must contain exactly one checksum record.
	actual=$(cd "$dist" && sha256sum "$name")
	if [ "$(cat "$sidecar")" != "$actual" ]; then
		echo "invalid release checksum for $target" >&2
		exit 1
	fi
	printf '%s\n' "$actual" >> "$manifest"
	set -- "$@" "$archive" "$sidecar"
done
mv -f "$manifest" "$dist/SHA256SUMS"
set -- "$@" "$dist/SHA256SUMS"

if [ "$mode" = publish ]; then
	gh release create "$tag" --title "$tag" --generate-notes "$@"
fi
