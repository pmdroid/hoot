import { expect, test } from "bun:test";
import { operationRefs, setupManifest } from "./setup";
import { toolManifest } from "./tools";
import matrix from "./fixtures/tool-parity.json";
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
    expect(skills.filter((s) => s.instructions === "./SKILL.md")).toHaveLength(1);
    expect(new Set(skills.map((s) => s.name)).size).toBe(skills.length);
    for (const skill of skills) {
      if (skill.instructions !== "./SKILL.md")
        expect(skill.instructions).toBe(`./skills/${skill.name}.md`);
      for (const name of skill.tools) expect(Object.hasOwn(inventory, name)).toBe(true);
    }
  }
});

test("guides use shipped names and omit retired or unmerged spellings", async () => {
  const docs = `${import.meta.dir}/../../docs`;
  const excluded = [...matrix.removed, ...Object.values(matrix.proposed17)];
  for await (const path of new Bun.Glob("*.md").scan(docs)) {
    const guide = await Bun.file(`${docs}/${path}`).text();
    const words = new Set(guide.match(/\b[a-z]+_[a-z_]+\b/g));
    for (const name of excluded) expect(words.has(name), `${path}: ${name}`).toBe(false);
  }
});
