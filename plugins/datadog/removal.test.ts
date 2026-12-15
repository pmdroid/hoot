import { test, expect } from "bun:test";
import { cpSync, mkdtempSync, rmSync, symlinkSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve, basename } from "node:path";

test("a bundle without Datadog drops its tools, skills, destinations and setup choices", () => {
  const dir = mkdtempSync(join(tmpdir(), "hoot-omit-"));
  const root = resolve(import.meta.dir, "../..");
  try {
    const sdk = join(dir, "packages/sdk");
    cpSync(join(root, "packages/sdk"), sdk, {
      recursive: true,
      filter: (path) => !["node_modules", "dist"].includes(basename(path)),
    });
    symlinkSync(join(root, "packages/sdk/node_modules"), join(sdk, "node_modules"));
    cpSync(join(root, "plugins"), join(dir, "plugins"), {
      recursive: true,
      filter: (path) => basename(path) !== "datadog",
    });
    for (const kind of ["tools", "setup", "access", "fixtures"]) {
      const output = join(dir, kind + ".json");
      const fixture = kind === "fixtures";
      const result = Bun.spawnSync(
        [
          "bun",
          join(sdk, (fixture ? "tools" : kind) + "-build.ts"),
          output,
          ...(fixture ? ["--fixtures"] : []),
        ],
        { env: { ...process.env, HOOT_SKILL_OUTPUT: join(dir, "skills.json") } },
      );
      expect(result.exitCode, result.stderr.toString()).toBe(0);
      const json = readFileSync(output, "utf8");
      expect(json).not.toContain("datadog");
      if (kind === "tools" || kind === "setup") expect(json).toContain("linear");
      if (kind === "tools")
        expect(readFileSync(join(dir, "skills.json"), "utf8")).not.toContain("datadog/");
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
