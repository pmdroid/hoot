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
cat > consumer.ts <<'TS'
import { definePlugin, defineRestPlugin } from "@pmdroid/hoot";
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
node check.js
