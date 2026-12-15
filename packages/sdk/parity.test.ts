import { expect, test } from "bun:test";
import { operationRefs, setupManifest } from "./setup";
import { toolManifest, z } from "./tools";
import matrix from "./fixtures/tool-parity.json";
import { buildSkills, eligibleSkills, loadSkill } from "./skill-build";
import references from "./fixtures/skill-references.json";

test("setup operations stay private and skill references belong to their provider", async () => {
  for (const [id, inventory] of Object.entries(matrix.providers)) {
    const root = `${import.meta.dir}/../../plugins/${id}`;
    const tools = (await import(`${root}/tools.ts`)).default;
    const setup = (await import(`${root}/setup.ts`)).default;
    const [provider] = JSON.parse(toolManifest([tools])).providers;
    const [entry] = JSON.parse(setupManifest([setup])).plugins;
    expect(entry.id).toBe(id);
    expect(provider.id).toBe(id);
    const operations = operationRefs(entry);
    expect(operations.length).toBeGreaterThan(0);
    for (const { operation } of operations) {
      expect(provider.operations).toContain(operation);
      expect(Object.values(inventory)).not.toContain(operation);
    }

    const skills = references[id as keyof typeof references];
    expect(
      tools.skills.map(({ name, instructions, tools }: (typeof skills)[number]) => ({
        name,
        instructions,
        tools,
      })),
    ).toEqual(skills);
    const bundle = buildSkills(tools, root);
    expect(skills.filter((s) => s.instructions === "./SKILL.md")).toHaveLength(1);
    expect(new Set(skills.map((s) => s.name)).size).toBe(skills.length);
    for (const skill of skills) {
      const offered = new Set(skill.tools);
      const key = id + "/" + skill.name;
      const body = loadSkill(bundle, bundle.revision, key, offered);
      const mentions = body.match(/\b(?:datadog|sentry|github|linear)_[a-z_]+\b/g);
      expect(new Set(mentions)).toEqual(offered);
      offered.delete(skill.tools[0]);
      expect(() => loadSkill(bundle, bundle.revision, key, offered)).toThrow("Skill unavailable");
      for (const name of skill.tools) expect(Object.hasOwn(inventory, name)).toBe(true);
    }
  }
});

test("guides use shipped names and omit retired or unmerged spellings", async () => {
  const docs = `${import.meta.dir}/../../docs`;
  const excluded = [...matrix.removed, ...Object.keys(matrix.renamed)];
  for await (const path of new Bun.Glob("*.md").scan(docs)) {
    const guide = await Bun.file(`${docs}/${path}`).text();
    const words = new Set(guide.match(/\b[a-z]+_[a-z_]+\b/g));
    for (const name of excluded) expect(words.has(name), `${path}: ${name}`).toBe(false);
  }
});

test("every bundled example and alias agrees with the public catalog", async () => {
  for (const id of Object.keys(matrix.providers)) {
    const source = (await import(`../../plugins/${id}/tools.ts`)).default;
    const [provider] = JSON.parse(toolManifest([source])).providers;
    const aliases = Object.entries(matrix.renamed).filter(([, name]) => name.startsWith(`${id}_`));
    expect(Object.fromEntries(provider.legacy.map((a: any) => [a.name, a.tool]))).toEqual(
      Object.fromEntries(aliases),
    );
    for (const tool of provider.tools) {
      const input = z.fromJSONSchema(tool.parameters);
      expect(input.safeParse(tool.example).success, tool.name).toBe(true);
      expect(input.safeParse({ ...tool.example, unexpected: true }).success, tool.name).toBe(false);
      for (const [field, spec] of Object.entries<any>(tool.parameters.properties)) {
        const limit = spec["x-maxUtf8Bytes"];
        if (!limit) continue;
        const declaration = source.tools.find((t: any) => t.name === tool.local_name);
        const exact = "é".repeat(limit / 2);
        for (const [value, valid] of [
          [exact, true],
          [exact + "a", false],
        ]) {
          expect(
            declaration.input.safeParse({ ...tool.example, [field]: value }).success,
            tool.name,
          ).toBe(valid);
        }
      }
    }
  }
});

const conversations = [
  {
    plugin: "datadog",
    grants: ["datadog"],
    turns: [
      ["Which checkout monitors exist?", "datadog", ["datadog_list_monitors", "any state"]],
      [
        "Which are firing now?",
        "investigate_alert",
        ["datadog_list_alerting_monitors", "recovered", "datadog_search_logs"],
      ],
      [
        "Was checkout slower than usual?",
        "analyze_latency",
        ["datadog_query_metrics", "baseline", "datadog_search_traces"],
      ],
    ],
  },
  {
    plugin: "sentry",
    grants: ["sentry", "sentry_fixed"],
    turns: [
      ["Any errors here?", "fixed", ["sentry_list_issues", "minutes 30 alone"]],
      [
        "When did this group start?",
        "sentry",
        ["first seen", "sentry_search_events", "sentry_get_stack_trace", "sentry_list_releases"],
      ],
    ],
  },
  {
    plugin: "sentry",
    grants: ["sentry", "sentry_all"],
    turns: [
      [
        "Any API errors in production?",
        "by_project",
        ["sentry_list_projects", "sentry_list_environments", "sentry_list_project_issues"],
      ],
    ],
  },
  {
    plugin: "github",
    grants: ["github"],
    turns: [
      [
        "Did PR 42 change this frame?",
        "github",
        [
          "github_read_file",
          "github_get_pull_request",
          "no patch",
          "head_sha",
          "github_list_checks",
          "deployment unverified",
        ],
      ],
    ],
  },
  {
    plugin: "linear",
    grants: ["linear"],
    turns: [
      [
        "What's open without a project?",
        "linear",
        ["linear_list_teams", "linear_list_open_issues", "null"],
      ],
      [
        "Follow ENG-42",
        "follow",
        ["linear_get_issue", "linear_follow_issue", "requester confirmation"],
      ],
    ],
  },
  {
    plugin: "linear",
    grants: ["linear", "writer"],
    turns: [
      [
        "File a timeout if new",
        "draft_change",
        ["linear_search_issue_titles", "linear_create_issue", "requester confirms"],
      ],
    ],
  },
] as const;

for (const { plugin, grants, turns } of conversations) {
  test(`guide conversation for ${grants.join("+")}`, async () => {
    const root = `${import.meta.dir}/../../plugins/${plugin}`;
    const source = (await import(`${root}/tools.ts`)).default;
    const [provider] = JSON.parse(toolManifest([source])).providers;
    const capabilities = new Set<string>(grants);
    const offered = new Set<string>();
    for (const tool of provider.tools)
      if (tool.capabilities.every((c: string) => capabilities.has(c))) offered.add(tool.name);
    const bundle = buildSkills(source, root);
    const catalog = eligibleSkills(bundle, offered);
    if (plugin === "linear")
      expect(catalog.some((s) => s.name === "draft_change")).toBe(capabilities.has("writer"));
    if (plugin === "sentry")
      expect(catalog.filter((s) => !s.default).map((s) => s.name)).toEqual([
        capabilities.has("sentry_fixed") ? "fixed" : "by_project",
      ]);
    const transcript: string[] = [];
    for (const [question, selection, steps] of turns) {
      transcript.push(question);
      const skill = catalog.find((s) => s.name === selection);
      expect(skill, selection).toBeDefined();
      const body = loadSkill(bundle, bundle.revision, skill!.id, offered);
      let offset = 0;
      for (const step of steps) {
        const position = body.indexOf(step, offset);
        expect(position, selection).toBeGreaterThanOrEqual(offset);
        offset = position + step.length;
      }
      transcript.push(body);
    }
    if (plugin === "datadog") {
      const rootBody = bundle.bodies["datadog/datadog"];
      expect(transcript.join("\n").split(rootBody)).toHaveLength(2);
      expect(transcript.slice(2).join("\n")).not.toContain(rootBody.split("\n")[0]);
    }
  });
}
