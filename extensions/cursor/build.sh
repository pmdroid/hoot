#!/usr/bin/env bash
# Compile against the SDK in this checkout, including its route argument support.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
sdk=$(cd "$here/../../packages/sdk" && pwd)
npm --prefix "$sdk" run build
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
cp "$here"/{*.ts,check-repositories.mjs,package.json,SKILL.md,responses.json} "$scratch/"
cd "$scratch"
mkdir -p node_modules/@pmdroid
ln -s "$sdk" node_modules/@pmdroid/hoot
"$sdk/node_modules/.bin/tsc" --noEmit --strict --skipLibCheck --module NodeNext --target ES2022 ./*.ts
bun check-repositories.mjs
bun "$sdk/cli/hoot.mjs" test
bun "$sdk/cli/hoot.mjs" build
cp plugin.hoot "$here/plugin.hoot"
