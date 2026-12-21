#!/usr/bin/env bash
# Exercise every exported module and their declarations outside the source tree.
set -euo pipefail
sdk="$(pwd)"
consumer="$(mktemp -d)"
trap 'rm -rf "$consumer"' EXIT
version="$(node -p "require('./package.json').version")"
cd "$consumer"
echo '{"private":true,"type":"module"}' > package.json
npm install --ignore-scripts --no-audit --no-fund "$sdk/pmdroid-hoot-$version.tgz"
cp -R node_modules/@pmdroid/hoot/templates/sample ./sample
node --input-type=module <<'JS'
import fixture from "@pmdroid/hoot/fixtures/skills.json" with {type:"json"};
import {eligibleSkills,loadSkill} from "@pmdroid/hoot/skill-build";
const offered = new Set(fixture.skills.flatMap(s=>s.tools.map(t=>t.name)));
const guides = eligibleSkills(fixture, offered).map(s=>loadSkill(fixture, fixture.revision,s.id,offered));
if(new Set(guides).size!==3) throw Error("Missing packaged skills");
JS
mkdir skills
echo "Read items." > SKILL.md
echo "Check alerts." > skills/investigate-alert.md
cat > consumer.ts <<'TS'
import { buildSkills } from "@pmdroid/hoot/skill-build";
import starter from "./sample/tools.js";
if (!buildSkills(starter, "./sample").bodies["sample/overview"]) throw Error("Missing starter guide");
import { defineSkill, definePlugin, defineRestPlugin } from "@pmdroid/hoot";
import { auth } from "@pmdroid/hoot/auth";
import { MANIFEST_VERSION, defineTools, tool, toolManifest, z } from "@pmdroid/hoot/tools";
import { accessManifest, credential, defineAccess, http } from "@pmdroid/hoot/access";
import { defineSetup, field, section, source } from "@pmdroid/hoot/setup";

const plugin = definePlugin({
  id: "sample",
  run: ({ args }) => ({ done: { data: args, link: "" } }),
});
const rest = defineRestPlugin("sample_rest", {
  items: { plan: () => ({ limit: 5 }), project: (data) => ({ count: data.items.length }) },
});
if (!("read" in rest.run({ operation: "items", args: {}, results: [] }))) throw Error("SDK smoke test failed");
const form = auth.githubApp({ id: "github_app", provider: "github", label: "GitHub" });
const tools = defineTools({
  plugin: rest,
  displayName: "Sample",
  description: "Items from the sample service.",
  instructions: "Prefer small limits.",
  tools: [
    tool({
      name: "list_items",
      operation: "items",
      access: "read",
      capabilities: ["sample_rest"],
      description: "List open items.",
      input: z.strictObject({ limit: z.number().int().min(1).max(10).optional().describe("Items, 1 to 10.") }),
      example: { limit: 3 },
    }),
  ],
});
const root = defineSkill({name:"overview",description:"Browse items.",instructions:"./SKILL.md",tools:["sample_rest_list_items"]});
const sample = {id:"sample_rest",name:"Sample",tools} as const;
const built = buildSkills(definePlugin({...sample,skills:[root]}),".");
if (built.skills.length !== 1 || !built.skills[0].default || !built.bodies["sample_rest/overview"]) throw Error("Root skill missing");
if(false) {
  // @ts-expect-error unknown local tool
  definePlugin({...sample,skills:[defineSkill({...root,tools:["sample_rest_missing"]})]});
  // @ts-expect-error foreign tool
  definePlugin({...sample,skills:[defineSkill({...root,tools:["foreign_list_items"]})]});
}
const datadogTools = defineTools({
  plugin:{id:"datadog",operations:["read"]}, displayName:"Datadog",description:"Investigate telemetry.",
  tools: (["list_alerting_monitors","search_logs","query_metrics","search_traces"] as const).map(name=>tool({
    name,operation:"read",access:"read",capabilities:["datadog"],description:"Query telemetry.",input:z.strictObject({}),example:{}
  })),
});
const names = ["datadog_list_alerting_monitors","datadog_search_logs","datadog_query_metrics","datadog_search_traces"] as const;
const datadog = definePlugin({
  id:"datadog",name:"Datadog",auth:form,config:{},tools:datadogTools,
  skills:[
    defineSkill({name:"datadog",description:"Investigate telemetry.",instructions:"./SKILL.md",tools:names}),
    defineSkill({name:"investigate_alert",description:"Explain an alert.",instructions:"./skills/investigate-alert.md",tools:names})
  ]
});
if(buildSkills(datadog,".").skills.length!==2) throw Error("Missing specialist");
const manifest = JSON.parse(toolManifest([tools]));
if (manifest.version !== MANIFEST_VERSION || MANIFEST_VERSION !== 2 || manifest.providers[0].tools[0].name !== "sample_rest_list_items")
  throw Error("SDK smoke test failed");
if (plugin.id !== "sample" || form.id !== "github_app") throw Error("SDK smoke test failed");
const access = defineAccess({
  plugin: "sample_rest",
  origins: ["https://api.sample.example"],
  credential: credential.apiKey({
    fields: [{ name: "key", label: "Key", kind: "secret", max_bytes: 64 }],
    headers: [{ name: "X-Key", field: "key" }],
  }),
  operations: { items: http.get("https://api.sample.example", "/v1/items", { query: ["limit"] }) },
});
if (JSON.parse(accessManifest([access])).plugins[0].operations.items.method !== "GET")
  throw Error("SDK smoke test failed");
const key = auth.apiKey({ id: "sample_rest_key", provider: "sample_rest", label: "Sample key" });
const declare = () => defineSetup({
  plugin: rest,
  displayName: "Sample",
  summary: "Items from the sample service.",
  guide: ["Create a key in Sample, then paste it here."],
  auth: [key],
  sources: { items: source({ operation: "items", search: true, item: { value: "id", label: "name" } }) },
  sections: [
    section({
      id: "main",
      title: "Settings",
      fields: [
        field.dynamicSelect({ id: "item", label: "Item", source: "items", required: true }),
        field.boolean({ id: "autoCreatePR", label: "Open pull requests", default: false }),
        field.slackChannel({ id: "channel", label: "Channel" }),
      ],
    }),
  ],
  // @ts-expect-error the test action must bind a planner operation
  actions: { test: { operation: "missing" } },
});
try {
  declare();
  throw Error("SDK smoke test failed");
} catch (error) {
  if (!String(error).includes("unknown operation missing")) throw error;
}
TS
cat > check.ts <<'TS'
import { defineSetup, operationRefs, setupManifest, type OperationRef } from "@pmdroid/hoot/setup";
import { operationKey } from "@pmdroid/hoot/identity";
import { auth } from "@pmdroid/hoot/auth";
import { defineRestPlugin } from "@pmdroid/hoot";

const rest = defineRestPlugin("sample_rest", { items: { project: () => ({}) } });
const setup = defineSetup({
  plugin: rest,
  displayName: "Sample",
  summary: "Items from the sample service.",
  guide: ["Paste a key."],
  auth: [auth.apiKey({ id: "sample_rest_key", provider: "sample_rest", label: "Sample key" })],
  actions: { test: { operation: "items" } },
});
const parsed = JSON.parse(setupManifest([setup]));
if (parsed.version !== 1 || parsed.plugins[0].auth[0].kind !== "apiKey") throw Error("SDK smoke test failed");
const refs: OperationRef[] = operationRefs(parsed.plugins[0]);
if (
  refs.length !== 1 ||
  !/^[0-9a-f]{64}$/.test(refs[0].revision) ||
  operationKey(refs[0].plugin, refs[0].operation) !== "sample_rest/items"
)
  throw Error("SDK smoke test failed");
let rejected = false;
try {
  defineSetup({ plugin: rest, displayName: "S", summary: "S", guide: ["<b>x</b>"], auth: [] });
} catch {
  rejected = true;
}
if (!rejected) throw Error("SDK smoke test failed");
TS
"$sdk/node_modules/.bin/tsc" --strict --target ES2022 --module NodeNext consumer.ts check.ts
node consumer.js
# Build the offline fixture with the installed package's public exports.
mkdir agent
for file in "$sdk"/fixtures/agent/*.ts; do
  sed -E 's|"\.\./\.\./([a-z]+)"|"@pmdroid/hoot/\1"|g; s|"(\./[a-z]+)"|"\1.js"|g' "$file" > "agent/${file##*/}"
done
"$sdk/node_modules/.bin/tsc" --strict --target ES2022 --module NodeNext agent/*.ts
node --input-type=module <<'JS'
import { agentManifest } from "@pmdroid/hoot/agents";
import contract from "./agent/agent.js";
if (JSON.parse(agentManifest([contract])).agents[0].auth !== "agent_fixture_key")
  throw Error("Invalid fixture contract");
JS
bun "$sdk/tools-build.ts" agent-tools.json --agent-fixture
bun "$sdk/build.ts" agent_fixture agent.js packages/sdk/fixtures/agent/index.ts
node --input-type=module <<'JS'
import "./agent.js";
const args = { prompt: "Fix it", target: "a/b", request_id: "6f1c2b9e-1d2a-4f60-9a51-2f0b8d3c7e10" };
const { launch } = globalThis.hootRun({ operation: "start", args, results: [] });
if (launch.body.repository !== args.target) throw Error("Invalid fixture launch");
JS
node check.js

# Use only the installed bin and SDK. Rebuild under an unrelated absolute path.
cli() { bunx --no-install @pmdroid/hoot "$@"; }
reject() { if "$@" >/dev/null 2>&1; then echo "Unexpected success: $*" >&2; exit 1; fi; }
reject cli init ../outside
(
  cli init gateway --mcp
  cd plugins/gateway
  "$sdk/node_modules/.bin/tsc" --strict --skipLibCheck --target ES2022 --module NodeNext --noEmit ./*.ts
  cli test
  cli build
  sed -i '/publicClient: true/a\  registration: {source: "metadata", issuer: "https://auth.gateway.example", registration_endpoint: "https://auth.gateway.example/register", token_endpoint_auth_method: "none"} as const,
    s/publicClient: true/publicClient: true as const/
    s/pkce: true/pkce: true as const/
    s/origins: \[api\]/origins: [api, "https:\/\/auth.gateway.example"]/' access.ts
  "$sdk/node_modules/.bin/tsc" --strict --skipLibCheck --target ES2022 --module NodeNext --noEmit ./*.ts
  cli build
  grep -q registration_endpoint plugin.hoot
  cp setup.ts original
  sed -i 's/\.\.\.oauth, provider/...oauth, scopes: ["other"], provider/' setup.ts
  reject cli build
  mv original setup.ts
  cli build
  if [[ -n "${HOOT_BIN:-}" ]]; then "$HOOT_BIN" check-bundle plugin.hoot "$(sha256sum plugin.hoot | cut -d' ' -f1)"; fi
)
(
  cli init catalog --mcp-catalog
  cd plugins/catalog
  "$sdk/node_modules/.bin/tsc" --strict --skipLibCheck --target ES2022 --module NodeNext --noEmit ./*.ts
  cli test
  cli build
  node --input-type=module <<'JS'
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
const m = JSON.parse(readFileSync("plugin.hoot"))["manifest.json"];
const access = m.access.plugins[0];
assert.equal(access.credential.kind, "api_key");
assert.deepEqual(Object.keys(access.operations), ["list"]);
assert.equal(access.operations.list.access, "read");
assert.equal(access.operations.list.origin, "https://api.catalog.example");
assert.equal(access.operations.list.route, "/mcp");
assert.equal(access.operations.list.mcp, "auto");
assert.equal(access.operations.list.mcp_tool, undefined);
assert.equal(m.setup.plugins[0].auth[0].kind, "apiKey");
JS
  if [[ -n "${HOOT_BIN:-}" ]]; then "$HOOT_BIN" check-bundle plugin.hoot "$(sha256sum plugin.hoot | cut -d' ' -f1)"; fi
)
for dir in first different/depth; do
  mkdir -p "$dir"
  (
    cd "$dir"
    cli init queue
    cd plugins/queue
    echo 'TOKEN=private-smoke-value' > .env
    "$sdk/node_modules/.bin/tsc" --strict --skipLibCheck --target ES2022 --module NodeNext --noEmit ./*.ts
    cli test
    cli build
    reject grep -F private-smoke-value plugin.hoot
    reject grep -F "$consumer" plugin.hoot
  )
done
cd first/plugins/queue
cmp plugin.hoot "$consumer/different/depth/plugins/queue/plugin.hoot"
if [[ -n "${HOOT_SAMPLE:-}" ]]; then cp plugin.hoot "$HOOT_SAMPLE"; fi
npm pack --ignore-scripts --silent
mkdir "$consumer/installed"
npm install --prefix "$consumer/installed" --ignore-scripts --no-audit --no-fund "$PWD/hoot-queue-1.0.0.tgz"
packed="$consumer/installed/node_modules/hoot-queue/plugin.hoot"
cmp plugin.hoot "$packed"
if [[ -n "${HOOT_BIN:-}" ]]; then
  bash "$sdk/check-bundle.sh" "$packed"
fi
echo "Check pagination." >> skills/backlog.md
cli build
reject cmp plugin.hoot "$packed"
mv SKILL.md original.md
reject cli build
ln -s original.md SKILL.md
reject cli build
