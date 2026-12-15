import { readdirSync } from "node:fs";
import { resolve } from "node:path";
const out = Bun.argv[2];
const entries = [];
for (const id of readdirSync("plugins").sort()) {
  const path = resolve("plugins", id, "release.ts");
  if (!(await Bun.file(path).exists())) continue;
  if (!/^[a-z][a-z0-9_]{0,47}$/.test(id)) throw Error("Invalid source id");
  const { label, placeholder, origins } = (await import(path)).default;
  const build = await Bun.build({
    entrypoints: [path],
    target: "browser",
    format: "iife",
    env: "disable",
  });
  if (!build.success || build.outputs.length !== 1) throw Error("Expected one release planner");
  await Bun.write(resolve(out, id + ".release.js"), build.outputs[0]);
  entries.push({ id, label, placeholder, origins });
}
await Bun.write(resolve(out, "sources.json"), JSON.stringify(entries));
await Bun.write(
  resolve(out, "sources.rs"),
  "&[" +
    entries
      .map(({ id }) => `plugins::Bundle{id:"${id}",source:include_str!("${id}.release.js")}`)
      .join(",") +
    "]",
);
