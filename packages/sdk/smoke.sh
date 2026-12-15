#!/usr/bin/env bash
# Exercise both exported modules and their declarations outside the source tree.
set -euo pipefail
sdk="$(pwd)"
consumer="$(mktemp -d)"
trap 'rm -rf "$consumer"' EXIT
version="$(node -p "require('./package.json').version")"
cd "$consumer"
echo '{"private":true,"type":"module"}' > package.json
npm install --ignore-scripts --no-audit --no-fund "$sdk/pmdroid-hoot-$version.tgz"
cat > consumer.ts <<'TS'
import { definePlugin } from "@pmdroid/hoot";
import { auth } from "@pmdroid/hoot/auth";

const plugin = definePlugin({
  id: "sample",
  run: ({ args }) => ({ done: { data: args, link: "" } }),
});
const form = auth.githubApp({ id: "github_app", provider: "github", label: "GitHub" });
if (plugin.id !== "sample" || form.id !== "github_app") throw Error("SDK smoke test failed");
TS
"$sdk/node_modules/.bin/tsc" --strict --target ES2022 --module NodeNext consumer.ts
node consumer.js
