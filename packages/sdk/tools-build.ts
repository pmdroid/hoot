// bun packages/sdk/tools-build.ts <output.json> [--fixtures]
//
// Writes the model-facing tool manifest for the Rust host. It loads each
// reviewed `plugins/<id>/tools.ts` in the repository, so adding tools needs no
// change to build.rs. With --fixtures it writes the SDK examples instead.
// Zod and schema generation run here, never inside QuickJS.
import { readdir } from "node:fs/promises";
import { resolve } from "node:path";
import { toolManifest, type ProviderTools } from "./tools";

const [, , output, flag] = Bun.argv;
if (!output || (flag !== undefined && flag !== "--fixtures"))
  throw new Error("Usage: bun packages/sdk/tools-build.ts <output.json> [--fixtures]");

const root = resolve(import.meta.dir, "../..");
const FIXTURES = [
  "plugins/datadog/tools.ts",
  "packages/sdk/fixtures/graphql/tools.ts",
  "packages/sdk/fixtures/memo/tools.ts",
];

async function declarations(): Promise<[string, string | undefined][]> {
  if (flag) return FIXTURES.map((path) => [path, undefined]);
  const found: [string, string | undefined][] = [];
  for (const dir of (await readdir(resolve(root, "plugins"), { withFileTypes: true })).sort(
    (a, b) => (a.name < b.name ? -1 : 1),
  )) {
    const path = `plugins/${dir.name}/tools.ts`;
    if (dir.isDirectory() && (await Bun.file(resolve(root, path)).exists()))
      found.push([path, dir.name]);
  }
  return found;
}

const providers: ProviderTools[] = [];
for (const [path, id] of await declarations()) {
  const provider = (await import(resolve(root, path))).default as ProviderTools;
  if (!provider || typeof provider.id !== "string")
    throw new Error(`${path} must default-export defineTools()`);
  if (id !== undefined && provider.id !== id)
    throw new Error(`${path} declares provider ${provider.id}, expected ${id}`);
  providers.push(provider);
}
await Bun.write(output, toolManifest(providers));
