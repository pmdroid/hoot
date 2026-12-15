import { bundle } from "./bundle.mjs";
// bun packages/sdk/build.ts linear <output.js> [entry.ts]
// The entry defaults to plugins/<id>/index.ts and must stay inside the repository.
import { mkdir } from "node:fs/promises";
import { dirname, relative, resolve } from "node:path";

const [, , id, output, source] = Bun.argv;
if (!id || !/^[a-z][a-z0-9_]{0,47}$/.test(id) || !output)
  throw new Error("Usage: bun packages/sdk/build.ts <plugin> <output.js> [entry.ts]");

const root = resolve(import.meta.dir, "../..");
const entry = source ? resolve(root, source) : resolve(root, "plugins", id, "index.ts");
const inside = relative(root, entry);
if (inside.startsWith("..") || !entry.endsWith(".ts"))
  throw new Error("Plugin entry must be a TypeScript file inside the repository");
await mkdir(dirname(output), { recursive: true });
await Bun.write(output, await bundle(id, entry));
