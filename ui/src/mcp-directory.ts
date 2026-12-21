import starters from "./mcp-starters.json" with { type: "json" };

// Reviewed form presets, not installed integrations or network authority.
// Endpoint, credentials, tool approval and channel grants are checked by the host.
export type McpHeaderField = Readonly<{
  label: string;
  name: string;
  prefix?: string;
}>;

export type McpAuthPreset =
  | Readonly<{
      id: string;
      kind: "headers";
      label: string;
      fields: readonly McpHeaderField[];
      help?: string;
    }>
  | Readonly<{
      id: string;
      kind: "oauth" | "none";
      label: string;
      help?: string;
    }>;

export type McpStarter = Readonly<{
  id: string;
  name: string;
  summary: string;
  category?: string;
  docsUrl: string;
  icon?: Readonly<{ path: string; color: string }>;
  endpoints: readonly Readonly<{ label: string; url: string }>[];
  auth: readonly McpAuthPreset[];
}>;

const record = (value: unknown): value is Record<string, unknown> =>
  !!value && typeof value === "object" && !Array.isArray(value);
const text = (value: unknown, max: number): value is string =>
  typeof value === "string" &&
  !!value.trim() &&
  value.length <= max &&
  !/[<>]/.test(value) &&
  [...value].every((char) => char.charCodeAt(0) >= 32 && char.charCodeAt(0) !== 127);
const slug = (value: unknown): value is string =>
  typeof value === "string" && /^[a-z][a-z0-9-]{0,47}$/.test(value);
const optionalText = (value: unknown, max: number) => value === undefined || text(value, max);

function https(value: unknown, anchor = false) {
  if (
    typeof value !== "string" ||
    !value.startsWith("https://") ||
    value.length > 2048 ||
    /[\s\\]/.test(value)
  )
    return false;
  try {
    const url = new URL(value);
    return (
      !!url.hostname &&
      !url.username &&
      !url.password &&
      !url.search &&
      (anchor || !url.hash) &&
      !url.port
    );
  } catch {
    return false;
  }
}

export function validateMcpDirectory(value: unknown): readonly McpStarter[] {
  if (!Array.isArray(value)) return [];
  const result: McpStarter[] = [];
  const seen = new Set<string>();
  for (const raw of value.slice(0, 4096)) {
    if (
      !record(raw) ||
      !slug(raw.id) ||
      seen.has(raw.id) ||
      !text(raw.name, 80) ||
      !text(raw.summary, 160) ||
      !optionalText(raw.category, 48) ||
      !https(raw.docsUrl, true) ||
      !Array.isArray(raw.endpoints) ||
      !raw.endpoints.length ||
      raw.endpoints.length > 24 ||
      !raw.endpoints.every(
        (site: unknown) => record(site) && text(site.label, 80) && https(site.url),
      ) ||
      !Array.isArray(raw.auth) ||
      !raw.auth.length ||
      raw.auth.length > 8
    )
      continue;
    if (
      raw.icon !== undefined &&
      (!record(raw.icon) ||
        typeof raw.icon.path !== "string" ||
        raw.icon.path.length > 4096 ||
        !/^[Mm][0-9MmLlHhVvCcSsQqTtAaZz., +-]+$/.test(raw.icon.path) ||
        !/[0-9]/.test(raw.icon.path) ||
        typeof raw.icon.color !== "string" ||
        !/^#[0-9a-f]{6}$/i.test(raw.icon.color))
    )
      continue;
    const authIds = new Set<string>();
    if (
      !raw.auth.every((profile: unknown) => {
        if (
          !record(profile) ||
          !slug(profile.id) ||
          authIds.has(profile.id) ||
          !text(profile.label, 80) ||
          !optionalText(profile.help, 220)
        )
          return false;
        authIds.add(profile.id);
        if (profile.kind === "oauth" || profile.kind === "none") return true;
        if (
          profile.kind !== "headers" ||
          !Array.isArray(profile.fields) ||
          !profile.fields.length ||
          profile.fields.length > 4
        )
          return false;
        const names = new Set<string>();
        return profile.fields.every((field: unknown) => {
          if (
            !record(field) ||
            !text(field.label, 80) ||
            typeof field.name !== "string" ||
            !/^[A-Za-z][A-Za-z0-9-]{0,63}$/.test(field.name) ||
            (field.prefix !== undefined &&
              (field.name.toLowerCase() !== "authorization" ||
                typeof field.prefix !== "string" ||
                !/^[A-Za-z][A-Za-z0-9-]{0,31} (?![\s\S])/.test(field.prefix)))
          )
            return false;
          const name = field.name.toLowerCase();
          if (names.has(name)) return false;
          names.add(name);
          return true;
        });
      })
    )
      continue;
    const entry = raw as McpStarter;
    result.push(entry);
    seen.add(entry.id);
  }
  return result;
}

export const mcpDirectory = validateMcpDirectory(starters);

/** Look up a local preset. Unknown IDs do not create a trusted entry. */
export function starterById(id: string): McpStarter | undefined {
  return mcpDirectory.find((entry) => entry.id === id);
}
