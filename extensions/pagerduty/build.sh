#!/usr/bin/env bash
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
sdk=$(cd "$here/../../packages/sdk" && pwd)
npm --prefix "$sdk" run build
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
cp -R "$here"/{*.ts,package.json,SKILL.md,skills,responses.json,check.mjs} "$scratch/"
cd "$scratch"
mkdir -p node_modules/@pmdroid
ln -s "$sdk" node_modules/@pmdroid/hoot
"$sdk/node_modules/.bin/tsc" --noEmit --strict --skipLibCheck --module NodeNext --target ES2022 ./*.ts
bun check.mjs
bun "$sdk/cli/hoot.mjs" test
bun "$sdk/cli/hoot.mjs" build
cp plugin.hoot "$here/plugin.hoot"
