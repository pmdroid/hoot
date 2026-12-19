#!/usr/bin/env bash
# Compile against the SDK in this checkout, including its route argument support.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
sdk=$(cd "$here/../../packages/sdk" && pwd)
npm --prefix "$sdk" run build
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
cp "$here"/{*.ts,package.json,SKILL.md,responses.json} "$scratch/"
cd "$scratch"
node - <<'NODE' > origin.ts
const origin = process.env.HOOT_PAWS_ORIGIN;
if (!origin || origin.length > 180 || !origin.startsWith("https:") || URL.parse(origin)?.origin !== origin) {
  console.error("Set HOOT_PAWS_ORIGIN to the Paws installation's exact HTTPS origin.");
  process.exit(1);
}
process.stdout.write("export const origin = " + JSON.stringify(origin) + ";\n");
NODE
mkdir -p node_modules/@pmdroid
ln -s "$sdk" node_modules/@pmdroid/hoot
"$sdk/node_modules/.bin/tsc" --noEmit --strict --skipLibCheck --module NodeNext --target ES2022 ./*.ts
bun "$sdk/cli/hoot.mjs" test
bun "$sdk/cli/hoot.mjs" build
cp plugin.hoot "$here/plugin.hoot"
