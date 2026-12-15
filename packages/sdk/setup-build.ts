// bun packages/sdk/setup-build.ts <output.json> [--fixtures]
//
// Writes the versioned Apps manifest for the Rust host and the dashboard. It
// loads each reviewed `plugins/<id>/setup.ts` in the repository, so adding a
// plugin's Apps entry needs no change to build.rs, routes or React. With
// --fixtures it writes the SDK sample plugins instead.
import { readdir } from "node:fs/promises";
import { resolve } from "node:path";
import { setupManifest, type PluginSetup } from "./setup";

const [, , output, flag] = Bun.argv;
if (!output || (flag !== undefined && flag !== "--fixtures"))
  throw new Error("Usage: bun packages/sdk/setup-build.ts <output.json> [--fixtures]");

const root = resolve(import.meta.dir, "../..");
export const FIXTURES = [
  "packages/sdk/fixtures/setup/github.ts",
  "packages/sdk/fixtures/setup/setup.ts",
];

async function declarations(): Promise<[string, string | undefined][]> {
  if (flag) return FIXTURES.map((path) => [path, undefined]);
  const found: [string, string | undefined][] = [];
  for (const dir of (await readdir(resolve(root, "plugins"), { withFileTypes: true })).sort(
    (a, b) => (a.name < b.name ? -1 : 1),
  )) {
    const path = `plugins/${dir.name}/setup.ts`;
    if (dir.isDirectory() && (await Bun.file(resolve(root, path)).exists()))
      found.push([path, dir.name]);
  }
  return found;
}

const plugins: PluginSetup[] = [];
for (const [path, id] of await declarations()) {
  const setup = (await import(resolve(root, path))).default as PluginSetup;
  if (!setup || typeof setup.id !== "string")
    throw new Error(`${path} must default-export defineSetup()`);
  if (id !== undefined && setup.id !== id)
    throw new Error(`${path} declares plugin ${setup.id}, expected ${id}`);
  plugins.push(setup);
}
await Bun.write(output, setupManifest(plugins));
