import { test, expect, afterEach } from "bun:test";
import {
  cpSync,
  linkSync,
  mkdtempSync,
  rmSync,
  symlinkSync,
  writeFileSync,
  readFileSync,
  mkdirSync,
} from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { definePlugin, defineSkill } from "./index";
import { buildSkills, eligibleSkills, loadSkill } from "./skill-build";
import fixture from "./fixtures/skills/tools";
import memo from "./fixtures/memo/tools";
import { toolManifest } from "./tools";

const source = join(import.meta.dir, "fixtures/skills");
const dirs: string[] = [];
function temp() {
  const dir = mkdtempSync(join(tmpdir(), "hoot-skills-"));
  dirs.push(dir);
  return dir;
}
afterEach(() => {
  for (const dir of dirs.splice(0)) rmSync(dir, { recursive: true, force: true });
});

test("two clean builds pair the host tool revision and the three selectable guides", () => {
  let previous: string | undefined;
  for (let i = 0; i < 2; i++) {
    const dir = temp();
    const result = Bun.spawnSync(
      ["bun", join(import.meta.dir, "tools-build.ts"), join(dir, "tools.json"), "--fixtures"],
      { env: { ...process.env, HOOT_SKILL_OUTPUT: join(dir, "skills.json") } },
    );
    expect(result.exitCode).toBe(0);
    const json = readFileSync(join(dir, "skills.json"), "utf8");
    if (previous) expect(json).toBe(previous);
    previous = json;
    const manifest = JSON.parse(json);
    expect(manifest.tools_sha256).toBe(
      Bun.SHA256.hash(readFileSync(join(dir, "tools.json")), "hex"),
    );
    const bundle = buildSkills(fixture, source);
    expect(manifest.plugins.find((item: typeof bundle) => item.plugin === bundle.plugin)).toEqual(
      bundle,
    );
    expect(bundle).toEqual(JSON.parse(readFileSync(join(source, "manifest.json"), "utf8")));
    expect(bundle.skills.filter((s) => s.default).map((s) => s.id)).toEqual(["datadog/datadog"]);
    expect(new Set(bundle.skills.map((s) => s.description)).size).toBe(3);
    expect(new Set(bundle.skills.map((s) => JSON.stringify(s.tools))).size).toBe(3);
    const offer = new Set(fixture.skills.flatMap((s) => s.tools));
    for (const s of eligibleSkills(bundle, offer)) {
      expect(s).not.toHaveProperty("body");
      expect(loadSkill(bundle, bundle.revision, s.id, offer)).toBe(
        readFileSync(join(source, s.instructions), "utf8"),
      );
    }
  }
});

test("a specialist update changes only its digest and the plugin revision, rollback restores both", () => {
  const dir = temp();
  cpSync(source, dir, { recursive: true });
  symlinkSync("absent", join(dir, "skills/undeclared.md"));
  const before = buildSkills(fixture, dir);
  for (const s of before.skills.filter((s) => !s.default)) {
    const path = join(dir, s.instructions);
    const text = 'import "./never-execute.js";';
    writeFileSync(path, text);
    const next = buildSkills(fixture, dir);
    expect(() =>
      loadSkill(
        next,
        before.revision,
        s.id,
        new Set(fixture.skills.flatMap((skill) => skill.tools)),
      ),
    ).toThrow();
    expect(next.revision).not.toBe(before.revision);
    expect(next.tool_revision).toBe(before.tool_revision);
    expect(next.bodies[s.id]).toBe(text);
    for (const item of next.skills)
      expect(item.sha256 === before.skills.find((x) => x.id === item.id)!.sha256).toBe(
        item.id !== s.id,
      );
    writeFileSync(path, before.bodies[s.id]);
    expect(buildSkills(fixture, dir)).toEqual(before);
  }
});

test("read and write guidance remains separate for legacy consumers", () => {
  const dir = temp();
  writeFileSync(join(dir, "SKILL.md"), memo.instructions!);

  mkdirSync(join(dir, "skills"));
  writeFileSync(join(dir, "skills/save.md"), memo.writeInstructions!);
  const provider = definePlugin({
    id: "memo_fixture",
    name: "Memo",
    tools: memo,
    skills: [
      defineSkill({
        name: "read",
        description: "Count words.",
        instructions: "./SKILL.md",
        tools: ["memo_fixture_count_words"],
      }),
      defineSkill({
        name: "save",
        description: "Save a memo.",
        instructions: "./skills/save.md",
        tools: ["memo_fixture_save"],
      }),
    ],
  });
  expect(toolManifest([provider])).toBe(toolManifest([memo]));
  expect(buildSkills(provider, dir).skills.map((s) => s.tools[0].access)).toEqual([
    "read",
    "write",
  ]);
});

const [root, other] = fixture.skills;
test("build checks declarations even when TypeScript is bypassed", () => {
  for (const skills of [
    [],
    [other],
    [root, root],
    [root, { ...other, name: root.name }],
    [root, other, { ...other, name: "duplicate" }],
    ...[
      { name: "Bad-name" },
      { description: " " },
      { tools: [] },
      { tools: ["datadog_monitors"] },
      { tools: ["github_search"] },
      { tools: ["datadog_unknown"] },
      ...[
        "../file.md",
        "./skills/../../file.md",
        "https://example.org/a.md",
        "./skills/a.js",
        "./skills/a\\b.md",
      ].map((instructions) => ({ instructions })),
    ].map((fields) => [root, { ...other, ...fields }]),
  ]) {
    expect(() =>
      buildSkills(Object.freeze({ ...fixture, skills }) as typeof fixture, source),
    ).toThrow();
  }
});

test("reject missing, malformed, oversized, empty and linked guides", () => {
  const dir = temp();
  const file = join(dir, "SKILL.md");
  const one = Object.freeze({ ...fixture, skills: [root] });
  expect(() => buildSkills(one, dir)).toThrow();
  for (const body of ["", " \n", new Uint8Array([0xc3, 0x28]), "é".repeat(16385)]) {
    writeFileSync(file, body);
    expect(() => buildSkills(one, dir)).toThrow();
  }
  rmSync(file);
  symlinkSync(join(source, "SKILL.md"), file);
  expect(() => buildSkills(one, dir)).toThrow();
  rmSync(file);
  writeFileSync(file, "guide");
  symlinkSync(join(source, "skills"), join(dir, "skills"));
  expect(() => buildSkills(fixture, dir)).toThrow();
  rmSync(join(dir, "skills"));
  mkdirSync(join(dir, "skills"));
  linkSync(file, join(dir, other.instructions));
  expect(() => buildSkills(Object.freeze({ ...fixture, skills: [root, other] }), dir)).toThrow();
});

test("limit count and total bytes across individually valid guides", () => {
  const dir = temp();
  mkdirSync(join(dir, "skills"));
  const skills = [
    root,
    ...Array.from({ length: 16 }, (_, i) => ({
      ...other,
      name: "s" + i,
      instructions: `./skills/s${i}.md` as const,
    })),
  ];
  for (const s of skills) writeFileSync(join(dir, s.instructions), "a".repeat(32768));
  expect(() => buildSkills(Object.freeze({ ...fixture, skills }), dir)).toThrow("16");
  expect(() => buildSkills(Object.freeze({ ...fixture, skills: skills.slice(0, 5) }), dir)).toThrow(
    "budget",
  );
});

test("recheck the host offer and reviewed content on each selection", () => {
  const bundle = buildSkills(fixture, source);
  const offer = new Set(fixture.skills.flatMap((s) => s.tools));
  expect(eligibleSkills(bundle, offer)).toHaveLength(3);
  offer.delete("datadog_search_traces");
  expect(eligibleSkills(bundle, offer).map((s) => s.name)).toEqual(["investigate_alert"]);
  const load = (name: string) => loadSkill(bundle, bundle.revision, "datadog/" + name, offer);
  expect(() => load("analyze_latency")).toThrow();
  bundle.bodies["datadog/investigate_alert"] = "changed";
  expect(() => load("investigate_alert")).toThrow();
});
