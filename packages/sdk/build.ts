// bun packages/sdk/build.ts linear <output.js>
import { resolve } from "node:path";
import { mkdir } from "node:fs/promises";
import { dirname } from "node:path";

const [, , id, output] = Bun.argv;
if (!id || !/^[a-z][a-z0-9_]{0,47}$/.test(id) || !output)
  throw new Error("Usage: bun packages/sdk/build.ts <plugin> <output.js>");

const root = resolve(import.meta.dir, "../..");
const build = await Bun.build({
  entrypoints: [resolve(root, "packages/sdk/entry.ts")],
  target: "browser",
  format: "iife",
  splitting: false,
  minify: false,
  plugins: [{
    name: "hoot-entry",
    setup(builder) {
      builder.onResolve({ filter: /^hoot:plugin$/ }, () => ({
        path: resolve(root, "plugins", id, "index.ts"),
      }));
    },
  }],
  define: { HOOT_PLUGIN_ID: JSON.stringify(id) },
});
if (!build.success || build.outputs.length !== 1 || build.outputs[0].kind !== "entry-point")
  throw new Error("Expected one self-contained plugin bundle");
await mkdir(dirname(output), { recursive: true });
await Bun.write(output, build.outputs[0]);
