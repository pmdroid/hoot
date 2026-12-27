#!/usr/bin/env bash
# Rebuild every committed .hoot archive from its sources and fail when the
# result differs from the committed bytes. Run it through make check-archives
# after npm ci in packages/sdk. A failure leaves the rebuilt archives in the
# working tree for review.
set -euo pipefail
cd "$(dirname "$0")/.."
sdk="$PWD/packages/sdk"

# Archives with a build recipe below.
rebuilt=(
  extensions/cursor/plugin.hoot
  extensions/pagerduty/plugin.hoot
  extensions/paws/paws.hoot
  src/registry/queue.hoot
  src/registry/queue-new.hoot
)
# Archives kept as they are. Their sources are not in this repository.
frozen=(
  # The MCP scaffold with a write tool added by hand.
  tests/fixtures/mcp.hoot
  # The Paws 1.7.0 release, kept to test the upgrade to the current archive.
  tests/fixtures/paws-actions-1.7.0.hoot
)

# A new archive needs a recipe here or a place in the frozen list.
known=" ${rebuilt[*]} ${frozen[*]} "
for archive in $(git ls-files '*.hoot'); do
  if [[ "$known" != *" $archive "* ]]; then
    echo "$archive is committed but tests/archives.sh neither rebuilds it nor lists it as frozen." >&2
    exit 1
  fi
done

# Bun minifies plugin.js, and each version names things differently.
want=$(sed -n 's/^bun = "\(.*\)"$/\1/p' mise.toml)
have=$(bun --version)
if [[ "$have" != "$want" ]]; then
  echo "Found Bun $have, but mise.toml pins $want. Archives only rebuild to the same bytes with the pinned version." >&2
  exit 1
fi

extensions/cursor/build.sh
extensions/pagerduty/build.sh
extensions/paws/build.sh

# The registry tests install the SDK CLI's queue scaffold, then update it to
# a second release that changes the tool guidance, the setup summary and two
# guides. The extension builds above have already compiled the SDK.
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
cli() { bun "$sdk/cli/hoot.mjs" "$@"; }
(
  cd "$scratch"
  cli init queue
  cd plugins/queue
  mkdir -p node_modules/@pmdroid
  ln -s "$sdk" node_modules/@pmdroid/hoot
  cli build
  cp plugin.hoot "$scratch/first.hoot"

  sed -i 's/"version": "1.0.0"/"version": "1.0.1"/' package.json
  sed -i 's/Report the current counts and flag missing data\./Report updated counts and flag missing data./' tools.ts
  sed -i 's/Inspect queue health\./Inspect queue health now./' setup.ts
  echo "Check recent counts." >> SKILL.md
  echo "Compare the latest queue." >> skills/backlog.md
  # Stop when the scaffold no longer holds the text replaced above.
  grep -q '"version": "1.0.1"' package.json
  grep -q 'Report updated counts' tools.ts
  grep -q 'Inspect queue health now\.' setup.ts
  cli build
  cp plugin.hoot "$scratch/second.hoot"
)
cp "$scratch/first.hoot" src/registry/queue.hoot
cp "$scratch/second.hoot" src/registry/queue-new.hoot

if ! git diff --exit-code --stat -- "${rebuilt[@]}"; then
  echo "The archives above no longer match their sources. Review the rebuilt files and commit them with the change that caused the difference." >&2
  exit 1
fi
echo "All ${#rebuilt[@]} rebuilt archives match the committed bytes."
