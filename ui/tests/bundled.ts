import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { SetupManifest } from "../src/setup";

function declarations(): SetupManifest {
  const dir = mkdtempSync(join(tmpdir(), "hoot-setup-"));
  try {
    const file = join(dir, "setup.json");
    execFileSync("bun", ["../packages/sdk/setup-build.ts", file]);
    return JSON.parse(readFileSync(file, "utf8"));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}
export const bundled = declarations().plugins;
