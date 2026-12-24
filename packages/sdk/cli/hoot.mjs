#!/usr/bin/env bun
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import {
  lstatSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  renameSync,
  writeFileSync,
} from "node:fs";
import { join, resolve } from "node:path";
import { runInNewContext } from "node:vm";
import { bundle } from "../bundle.mjs";
import { isPluginId } from "../dist/identity.js";
import { toolManifest } from "../dist/tools.js";
import { setupManifest, operationRefs } from "../dist/setup.js";
import { permissions } from "./access.mjs";
import { buildSkills } from "../dist/skill-build.js";
import sdk from "../package.json";

const digest = (value) => createHash("sha256").update(value).digest("hex");
const limit = 2 * 1024 * 1024;
function canonical(value) {
  if (Array.isArray(value)) return value.map(canonical);
  if (value && typeof value === "object")
    return Object.fromEntries(
      Object.keys(value)
        .sort()
        .map((key) => [key, canonical(value[key])]),
    );
  return value;
}
function init(id, template) {
  assert(template === undefined || template === "--mcp", "Unknown template");
  assert(isPluginId(id), "Expected a plugin id");
  const root = join("plugins", id);
  if (!lstatSync("plugins", { throwIfNoEntry: false })) mkdirSync("plugins");
  assert(lstatSync("plugins").isDirectory());
  mkdirSync(root);
  mkdirSync(join(root, "skills"));
  const fixtures = join(import.meta.dir, template === "--mcp" ? "mcp" : "fixtures");
  for (const file of readdirSync(fixtures, { recursive: true })) {
    if (file === "skills") continue;
    writeFileSync(
      join(root, file),
      readFileSync(join(fixtures, file), "utf8").replaceAll("sample", id),
    );
  }
  writeFileSync(
    join(root, "package.json"),
    JSON.stringify(
      {
        name: "hoot-" + id,
        version: "1.0.0",
        type: "module",
        files: ["plugin.hoot"],
        devDependencies: { "@pmdroid/hoot": sdk.version },
      },
      null,
      2,
    ) + "\n",
  );
  console.log(
    "Created " + root + ". Install dependencies with npm install --ignore-scripts there.",
  );
}
function regular(path, size = limit) {
  const stat = lstatSync(path);
  assert(stat.isFile() && stat.size <= size, "Expected a bounded regular file");
  return path;
}
async function compile() {
  const root = process.cwd();
  const pkg = JSON.parse(readFileSync(regular("package.json"), "utf8"));
  assert(
    /^(0|[1-9]\d*)(\.(0|[1-9]\d*)){2}$/.test(pkg.version) && typeof pkg.version === "string",
    "Expected a release version",
  );
  assert(pkg.devDependencies?.[sdk.name] === sdk.version, "Pin the same SDK as the CLI");
  const load = async (file) => (await import(regular(resolve(file)))).default;
  const planner = await load("index.ts");
  const provider = await load("tools.ts");
  const config = await load("setup.ts");
  const declaration = await load("access.ts");
  const id = provider.id;
  assert(
    isPluginId(id) && planner.id === id && config.id === id && declaration.plugin === id,
    "Plugin id mismatch",
  );
  const tools = JSON.parse(toolManifest([provider]));
  const setup = JSON.parse(setupManifest([config]));
  const access = permissions(declaration, config.entry);
  const operations = declaration.operations;
  assert.deepEqual([...planner.operations].sort(), Object.keys(operations).sort());
  assert.deepEqual(tools.providers[0].operations, Object.keys(operations).sort());
  for (const t of provider.tools)
    assert(
      t.output && operations[t.operation]?.access === t.access,
      "Missing output or inconsistent access",
    );
  for (const ref of operationRefs(config.entry))
    assert.equal(operations[ref.operation]?.access, "read");
  if (declaration.credential.kind === "origin_only") assert.equal(provider.tools.length, 0);
  else if (!declaration.repository) assert(provider.tools.length > 0, "Expected plugin tools");
  const skills = buildSkills(provider, root);
  const source = await (await bundle(id, resolve("index.ts"), true)).text();
  assert(!source.includes(root) && !source.includes(import.meta.dir), "Local path in bundle");
  const files = { "plugin.js": source };
  const hashes = { "plugin.js": digest(source) };
  if (lstatSync("icon.rgba", { throwIfNoEntry: false })) {
    const icon = readFileSync(regular("icon.rgba", 16384));
    assert.equal(icon.length, 16384);
    files["icon.rgba"] = icon.toString("base64");
    hashes["icon.rgba"] = digest(icon);
  }
  const manifest = {
    format: 1,
    runtime: ">=1 <2",
    sdk: sdk.version,
    id,
    version: pkg.version,
    entry: "plugin.js",
    hashes,
    tools,
    setup,
    access,
    skills,
  };
  const bytes = Buffer.from(JSON.stringify(canonical({ "manifest.json": manifest, ...files })));
  assert(bytes.length <= limit, "Bundle exceeds 2 MiB");
  return { bytes, source, provider };
}
function fixtures({ source, provider }) {
  const cases = JSON.parse(readFileSync(regular("responses.json"), "utf8"));
  if (!provider.tools.length) {
    assert.deepEqual(cases, [], "Origin-only archives do not declare response fixtures");
    assert.throws(
      () =>
        runInNewContext(
          source + '\nhootRun({operation:"connection",args:{},results:[]})',
          {},
          { timeout: 1000 },
        ),
      /Unknown HTTP operation/,
    );
    console.log("Origin-only archive rejects planner invocations");
    return;
  }
  assert(Array.isArray(cases) && cases.length, "Expected fixture responses");
  for (const { operation, args, response, expected } of cases) {
    const tool = provider.tools.find((t) => t.operation === operation);
    assert(tool, "Unknown fixture operation");
    tool.input.parse(args);
    const run = (results) =>
      JSON.parse(
        runInNewContext(
          source + "\nJSON.stringify(hootRun(JSON.parse(input)))",
          { input: JSON.stringify({ operation, args, results }) },
          { timeout: 1000 },
        ),
      );
    assert.equal(run([]).call.operation, operation);
    const data = run([response]).done.data;
    tool.output.parse(data);
    assert.deepEqual(data, expected);
  }
  console.log(cases.length + " fixtures passed");
}
const [, , command, arg] = Bun.argv;
if (command === "init") init(arg, Bun.argv[4]);
else if (command === "test") fixtures(await compile());
else if (command === "build") {
  const { bytes } = await compile();
  const temp = "plugin.hoot." + process.pid;
  writeFileSync(temp, bytes, { flag: "wx" });
  renameSync(temp, "plugin.hoot");
  console.log(digest(bytes) + "  plugin.hoot");
} else throw Error("Usage: bunx @pmdroid/hoot init <id> [--mcp] | test | build");
