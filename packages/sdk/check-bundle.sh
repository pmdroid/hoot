#!/usr/bin/env bash
# Run in a disposable consumer with the absolute path to the native binary.
set -euo pipefail
pin() { sha256sum "$1" | cut -d' ' -f1; }
load() { PATH=/empty "$HOOT_BIN" check-bundle "$@"; }
reject() { if load "$@" 2>/dev/null; then echo "Unexpected acceptance of $1" >&2; exit 1; fi; }

load plugin.hoot "$(pin plugin.hoot)"
load "$1" "$(pin plugin.hoot)"
reject plugin.hoot wrong-pin
openssl genpkey -algorithm Ed25519 -out key.pem
openssl pkey -in key.pem -pubout -outform DER -out key.der
openssl pkeyutl -sign -inkey key.pem -rawin -in plugin.hoot -out plugin.sig
load plugin.hoot key.der plugin.sig
ln -s plugin.hoot link.hoot
reject link.hoot "$(pin plugin.hoot)"
truncate -s 2097153 huge.hoot
reject huge.hoot "$(pin huge.hoot)"

# Supply fresh pins so each malformed archive reaches the native parser.
node --input-type=module <<'JS'
import {readFileSync, writeFileSync} from "node:fs";
const bytes=readFileSync("plugin.hoot");
for(const [name,mutate] of Object.entries({
  duplicate: m=>m.tools.providers[0].tools.push(m.tools.providers[0].tools[0]),
  runtime: m=>m.runtime=">=2 <3",
  sdk: m=>m.sdk="1.0.0",
  version: m=>m.format=2,
  missing: (_,a)=>delete a["plugin.js"],
  payload: (_,a)=>a["plugin.js"]+=" ",
  setup: m=>m.setup.version=2,
  ui: m=>m.setup.plugins[0].component="ui.js",
  path: (_,a)=>a["../file"]="x",
  svg: (_,a)=>a["icon.svg"]="<svg/>",
  body: m=>m.skills.bodies["queue/overview"]+="x",
  skill: m=>m.skills.skills[0].tools[0].name="queue_missing",
  access: m=>m.access.plugins[0].operations.alerts.access="write",
  secret: m=>m.access.plugins[0].credential.value="secret"
})){
  const archive=JSON.parse(bytes);
  mutate(archive["manifest.json"],archive);
  writeFileSync("bad-"+name+".hoot",JSON.stringify(archive,(_,v)=>
    v && typeof v==="object"&&!Array.isArray(v)?Object.fromEntries(Object.keys(v).sort().map(k=>[k,v[k]])):v));
}
JS
for bad in bad-*.hoot; do reject "$bad" "$(pin "$bad")"; done
reject bad-body.hoot key.der plugin.sig
