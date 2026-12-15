// bun packages/sdk/tools-build.ts <output.json> [--fixtures|--agent-fixture]
//
// Writes the model-facing tool manifest for the Rust host. It loads each
// reviewed `plugins/<id>/tools.ts` in the repository, so adding tools needs no
// change to build.rs. With --fixtures it writes the SDK examples instead.
// Zod and schema generation run here, never inside QuickJS.
import { readdir } from "node:fs/promises";
import { createHash } from "node:crypto";
import { buildSkills, type SkillBundle } from "./skill-build";
import type { SkilledProvider } from "./skills";
import { dirname, resolve } from "node:path";
import { toolManifest, type ProviderTools } from "./tools";

const [, , output, flag] = Bun.argv;
if (!output || (flag !== undefined && flag !== "--fixtures" && flag !== "--agent-fixture"))
  throw new Error(
    "Usage: bun packages/sdk/tools-build.ts <output.json> [--fixtures|--agent-fixture]",
  );

const root = resolve(import.meta.dir, "../..");
const FIXTURES = [
  "packages/sdk/fixtures/skills/tools.ts",
  "packages/sdk/fixtures/graphql/tools.ts",
  "packages/sdk/fixtures/memo/guides.ts",
  "packages/sdk/fixtures/http/tools.ts",
];

async function declarations(): Promise<[string, string | undefined][]> {
  // Agent launches use a separate host contract from generic tools.
  if (flag === "--agent-fixture") return [["packages/sdk/fixtures/agent/tools.ts", undefined]];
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

const bundles: SkillBundle[] = [];
const maxBytes = 2 * 1024 * 1024;
let remaining = maxBytes;
const providers: ProviderTools[] = [];
for (const [path, id] of await declarations()) {
  const provider = (await import(resolve(root, path))).default as ProviderTools;
  if (!provider || typeof provider.id !== "string")
    throw new Error(`${path} must default-export a tool provider`);
  if (id !== undefined && provider.id !== id)
    throw new Error(`${path} declares provider ${provider.id}, expected ${id}`);
  if ("skills" in provider) {
    const bundle = buildSkills(provider as SkilledProvider, dirname(resolve(root, path)));
    remaining -= Buffer.byteLength(JSON.stringify(bundle));
    if (remaining < 0) throw new Error("Skill manifest exceeds build budget");
    bundles.push(bundle);
  } else if (id !== undefined) {
    throw new Error("Plugins must declare a root skill");
  }
  providers.push(provider);
}
const manifest = toolManifest(providers);
const skills =
  JSON.stringify(
    {
      version: 1,
      tools_sha256: createHash("sha256").update(manifest).digest("hex"),
      plugins: bundles,
    },
    null,
    2,
  ) + "\n";
if (Buffer.byteLength(skills) > maxBytes) throw new Error("Skill manifest exceeds build budget");
if (process.env.HOOT_SKILL_OUTPUT) await Bun.write(process.env.HOOT_SKILL_OUTPUT, skills);
await Bun.write(output, manifest);
