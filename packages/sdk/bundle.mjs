import { lstatSync } from "node:fs";
import { resolve, dirname, relative } from "node:path";
export async function bundle(id, entry, portable = false) {
  const build = await Bun.build({
    entrypoints: [resolve(import.meta.dir, "entry.ts")],
    target: "browser",
    format: "iife",
    splitting: false,
    minify: portable,
    env: "disable",
    plugins: [
      {
        name: "hoot-entry",
        setup(builder) {
          if (portable) {
            const sdk = resolve(import.meta.dir, "dist/index.js");
            builder.onResolve({ filter: /.*/ }, ({ path, importer, kind }) => {
              if (!importer || path === "hoot:plugin") return;
              if (importer === resolve(import.meta.dir, "entry.ts") || path === "@pmdroid/hoot")
                return { path: sdk };
              if (importer.startsWith(dirname(sdk) + "/")) return;
              if (kind !== "import-statement" || !/^\.\/[a-zA-Z0-9_/-]+(?:\.[jt]s)?$/.test(path))
                throw Error("Only local TypeScript and the SDK can enter plugin.js");
              const file = resolve(dirname(importer), path.replace(/\.[jt]s$/, "") + ".ts");
              if (relative(dirname(entry), file).startsWith("..") || !lstatSync(file).isFile())
                throw Error("Invalid module");
              for (let dir = dirname(file); dir !== dirname(entry); dir = dirname(dir)) {
                if (!lstatSync(dir).isDirectory() || dir.endsWith("/node_modules"))
                  throw Error("Invalid module directory");
              }
              return { path: file };
            });
          }
          builder.onResolve({ filter: /^hoot:plugin$/ }, () => ({
            path: entry,
          }));
        },
      },
    ],
    define: { HOOT_PLUGIN_ID: JSON.stringify(id) },
  });
  if (!build.success || build.outputs.length !== 1 || build.outputs[0].kind !== "entry-point")
    throw new Error("Expected one self-contained plugin bundle");
  return build.outputs[0];
}
