import { PLUGIN_ID } from "./identity.js";
import type { ProviderTools } from "./tools.js";

export interface Skill<Tool extends string = string> {
  readonly name: string;
  readonly description: string;
  readonly instructions: "./SKILL.md" | `./skills/${string}.md`;
  readonly tools: readonly Tool[];
}

export interface SkillPlugin<
  Id extends string = string,
  Tools extends ProviderTools = ProviderTools,
> {
  id: Id;
  name: string;
  auth?: unknown;
  config?: unknown;
  tools: Tools;
  skills: readonly Skill<`${NoInfer<Id>}_${NoInfer<Tools>["tools"][number]["name"]}`>[];
}

export type SkilledProvider = ProviderTools & {
  readonly skills: readonly Skill[];
  readonly name: string;
  readonly auth?: unknown;
  readonly config?: unknown;
};

export function defineSkill<const Tool extends string>(skill: Skill<Tool>): Skill<Tool> {
  const { name, description, instructions, tools } = skill;
  if (
    typeof name !== "string" ||
    !PLUGIN_ID.test(name) ||
    typeof description !== "string" ||
    !description.trim() ||
    description.length > 256 ||
    /\p{Cc}/u.test(description) ||
    typeof instructions !== "string" ||
    (instructions !== "./SKILL.md" &&
      !/^\.\/skills\/[a-z][a-z0-9_-]{0,63}\.md$/.test(instructions)) ||
    !Array.isArray(tools) ||
    !tools.length ||
    tools.length > 64 ||
    new Set(tools).size !== tools.length ||
    tools.some((t) => typeof t !== "string" || !/^[a-z][a-z0-9_]{0,63}$/.test(t))
  )
    throw new Error("Invalid skill declaration");
  return Object.freeze({ name, description, instructions, tools: Object.freeze([...tools]) });
}

export function validateSkills(provider: ProviderTools, skills: readonly Skill[]) {
  if (!provider.tools.length) {
    if (!Array.isArray(skills) || skills.length)
      throw new Error("Origin-only archives cannot declare skills");
    return Object.freeze([]);
  }
  if (!Array.isArray(skills) || !skills.length || skills.length > 16)
    throw new Error("Expected 1 to 16 skills");
  const names = new Set<string>();
  const files = new Set<string>();
  const allowed = new Set(provider.tools.map((t) => provider.id + "_" + t.name));
  const result = Array.from(skills, (s) => {
    const skill = defineSkill(s);
    if (names.has(skill.name) || files.has(skill.instructions))
      throw new Error("Duplicate skill name or file");
    if (skill.tools.some((t) => !allowed.has(t))) throw new Error("Unknown skill tool");
    names.add(skill.name);
    files.add(skill.instructions);
    return skill;
  });
  if (!files.has("./SKILL.md")) throw new Error("Expected one ./SKILL.md");
  return Object.freeze(result);
}

export function declareSkills(plugin: SkillPlugin): SkilledProvider {
  const { id, name, auth, config, tools, skills } = plugin;
  if (
    !tools ||
    !Object.isFrozen(tools) ||
    tools.id !== id ||
    typeof name !== "string" ||
    !name.trim() ||
    name.length > 80
  )
    throw new Error("Invalid skill provider");
  return Object.freeze({ ...tools, name, auth, config, skills: validateSkills(tools, skills) });
}
