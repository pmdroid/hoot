// bun packages/sdk/access-build.ts <output.json> [--fixtures]
//
// Writes the access manifest (v1) for the Rust host from each reviewed
// `plugins/<id>/access.ts`, so adding a provider needs no change to build.rs.
// With --fixtures it writes the SDK test declarations instead. The host still
// rejects any declaration that its independent approval does not cover.
import { readdir } from "node:fs/promises";
import { resolve } from "node:path";
import { accessManifest, type AccessManifest } from "./access";

const [, , output, flag] = Bun.argv;
if (!output || (flag !== undefined && flag !== "--fixtures"))
  throw new Error("Usage: bun packages/sdk/access-build.ts <output.json> [--fixtures]");

const root = resolve(import.meta.dir, "../..");
const declarations: AccessManifest[] = [];
if (flag) {
  declarations.push(
    ...(await import(resolve(root, "packages/sdk/fixtures/http/access.ts"))).default,
  );
} else {
  const dirs = (await readdir(resolve(root, "plugins"), { withFileTypes: true }))
    .filter((d) => d.isDirectory())
    .map((d) => d.name)
    .sort();
  for (const id of dirs) {
    const path = resolve(root, "plugins", id, "access.ts");
    if (!(await Bun.file(path).exists())) continue;
    const declaration = (await import(path)).default as AccessManifest;
    if (declaration?.plugin !== id)
      throw new Error(`plugins/${id}/access.ts must default-export defineAccess() for ${id}`);
    declarations.push(declaration);
  }
}
await Bun.write(output, accessManifest(declarations));
