import { createHash } from "node:crypto";
import { constants, closeSync, fstatSync, lstatSync, openSync, readSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { validateSkills, type SkilledProvider } from "./skills.js";
import { toolManifest } from "./tools.js";

const digest = (text: string) => createHash("sha256").update(text).digest("hex");

function readGuide(root: string, path: string, seen: Set<string>) {
  try {
    const file = resolve(root, path);
    for (let dir = dirname(file); ; dir = dirname(dir)) {
      if (!lstatSync(dir).isDirectory()) throw Error();
      if (dir === dirname(dir)) break;
    }
    const fd = openSync(file, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
    try {
      const stat = fstatSync(fd, { bigint: true });
      const key = stat.dev + ":" + stat.ino;
      if (!stat.isFile() || seen.has(key) || stat.size > 32768n) throw Error();
      seen.add(key);
      const bytes = Buffer.alloc(Number(stat.size));
      if (readSync(fd, bytes) !== bytes.length || fstatSync(fd).size !== bytes.length)
        throw Error();
      const body = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes);
      if (!body.trim() || body.includes("\0")) throw Error();
      return { body, bytes: bytes.length };
    } finally {
      closeSync(fd);
    }
  } catch {
    throw new Error("Invalid skill Markdown file: " + path);
  }
}

/** Build only from reviewed declarations. The root is the directory containing tools.ts. */
export function buildSkills(provider: SkilledProvider, root: string) {
  if (!provider.tools.length && (!Array.isArray(provider.skills) || provider.skills.length))
    throw new Error("A provider without tools cannot declare skills");
  const declarations = provider.tools.length ? validateSkills(provider, provider.skills) : [];
  const seen = new Set<string>();
  const bodies: Record<string, string> = {};
  let total = 0;
  const skills = [...declarations]
    .sort((a, b) => (a.name < b.name ? -1 : 1))
    .map((skill) => {
      const { body, bytes } = readGuide(root, skill.instructions, seen);
      total += bytes;
      if (total > 131072) throw new Error("Skill Markdown exceeds plugin budget");
      const id = provider.id + "/" + skill.name;
      bodies[id] = body;
      const tools = provider.tools
        .filter((t) => skill.tools.includes(provider.id + "_" + t.name))
        .map((t) => ({ name: provider.id + "_" + t.name, access: t.access }))
        .sort((a, b) => (a.name < b.name ? -1 : 1));
      return {
        id,
        name: skill.name,
        description: skill.description,
        instructions: skill.instructions,
        default: skill.instructions === "./SKILL.md",
        tools,
        bytes,
        sha256: digest(body),
      };
    });
  const metadata = {
    version: 1 as const,
    plugin: provider.id,
    tool_revision: digest(toolManifest([provider])),
    skills,
  };
  return { ...metadata, revision: digest(JSON.stringify(metadata)), bodies };
}

export type SkillBundle = ReturnType<typeof buildSkills>;

/** Pass the current host offer on each call, including after a revocation. */
export function eligibleSkills(bundle: SkillBundle, offered: ReadonlySet<string>) {
  return bundle.skills.filter((skill) => skill.tools.every((tool) => offered.has(tool.name)));
}

/** Resolve one selection against a trusted revision, without opening files at runtime. */
export function loadSkill(
  bundle: SkillBundle,
  revision: string,
  id: string,
  offered: ReadonlySet<string>,
) {
  const { version, plugin, tool_revision, skills } = bundle;
  const skill = eligibleSkills(bundle, offered).find((s) => s.id === id);
  const body = bundle.bodies[id];
  if (
    !skill ||
    version !== 1 ||
    revision !== bundle.revision ||
    digest(JSON.stringify({ version, plugin, tool_revision, skills })) !== revision ||
    typeof body !== "string" ||
    Buffer.byteLength(body) !== skill.bytes ||
    digest(body) !== skill.sha256
  )
    throw new Error("Skill unavailable");
  return body;
}
