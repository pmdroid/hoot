// Build-time tool declarations. This module and Zod never enter a QuickJS
// bundle: `tools-build.ts` turns reviewed declarations into a JSON manifest
// that the Rust host reads. The manifest holds model-facing metadata only.
import { z } from "zod";
import { OPERATION, PLUGIN_ID } from "./identity.js";

export { z };

/** JSON Schema maxLength counts code points. The host also enforces this byte budget. */
export function utf8(input: z.ZodString, max: number) {
  return input
    .max(max)
    .refine((value) => new TextEncoder().encode(value).length <= max)
    .meta({ "x-maxUtf8Bytes": max });
}

/** Canonical positive decimal strings up to an inclusive bound, without JS number rounding. */
export function decimalPattern(max: string) {
  if (!/^[1-9][0-9]+$/.test(max)) throw new Error("Invalid decimal limit");
  const alternatives = [`[1-9][0-9]{0,${max.length - 2}}`, max];
  // For equal lengths the first unequal digit must be smaller than the bound's.
  for (let i = 0; i < max.length; i++) {
    const low = i === 0 ? 1 : 0;
    const high = Number(max[i]) - 1;
    if (high < low) continue;
    alternatives.push(`${max.slice(0, i)}[${low}-${high}][0-9]{${max.length - i - 1}}`);
  }
  return `(?:${alternatives.join("|")})`;
}

/**
 * Version 2 adds each provider's planner `operations` and an optional
 * `output` schema per tool. Tools without a Rust host binding need one.
 */
export const MANIFEST_VERSION = 2;

/** Whether a tool only reads data or proposes a change that a person must confirm. */
export type Access = "read" | "write";

/** Tool names and capabilities. */
const NAME = /^[a-z][a-z0-9_]{0,47}$/;
const ADVERTISED = /^[a-z][a-z0-9_]{0,63}$/;
const ACCESS: readonly string[] = ["read", "write"];

export const LIMITS = Object.freeze({
  displayName: 80,
  providerDescription: 300,
  instructions: 1500,
  toolDescription: 600,
  fieldDescription: 240,
  example: 512,
  fields: 24,
  capabilities: 8,
  tools: 64,
});

/** Provider ids owned by the host. */
export const RESERVED_PROVIDERS: readonly string[] = Object.freeze([
  "artifact",
  "config",
  "hoot",
  "local",
  "manage",
  "response",
  "slack",
]);
/** Host tools whose names a plugin may not take, and legacy names never reused. */
export const RESERVED_TOOLS: readonly string[] = Object.freeze([]);
/**
 * Standalone lookups a provider may declare under their original name, but
 * only bound to the same planner operation, so the name keeps its meaning.
 */
export const STANDALONE_TOOLS: Readonly<Record<string, string>> = Object.freeze({});

/** A host-approved planner. REST plugins list operations automatically. */
export interface Planner<Operation extends string = string> {
  id: string;
  operations?: readonly Operation[];
}

export interface ToolOptions<Input extends z.ZodObject, Operation extends string> {
  /** Local name. The advertised name is `<provider>_<name>`. */
  name: string;
  /** When the model should choose this tool, and which tool to use instead. */
  description: string;
  /** A strict Zod object. Every field needs `.describe()`. */
  input: Input;
  access: Access;
  /** Host capabilities, such as a connection or write permission, that enable this tool. */
  capabilities: readonly string[];
  /** The planner operation that runs this tool. Stable when the name changes. */
  operation: Operation;
  /** Valid arguments. Hoot appends them to the description the model receives. */
  example: z.input<Input>;
  /**
   * The result the plugin returns. Required for tools without a Rust host
   * binding: Hoot rejects any result that does not match before the model
   * sees it. Objects, arrays, strings, numbers, booleans and nullable values.
   */
  minutesCommand?: boolean;
  preview?: z.ZodObject;
  output?: z.ZodObject;
}

export interface ToolDeclaration<Operation extends string = string> {
  readonly name: string;
  readonly description: string;
  readonly input: z.ZodObject;
  readonly access: Access;
  readonly capabilities: readonly string[];
  readonly operation: Operation;
  readonly example: Record<string, unknown>;
  readonly minutesCommand?: boolean;
  readonly preview?: z.ZodObject;
  readonly output?: z.ZodObject;
}

export interface ProviderOptions<Operation extends string> {
  plugin: Planner<Operation>;
  displayName: string;
  description: string;
  /** Short guidance added to the model instructions when this provider's tools are enabled. */
  instructions?: string;
  /**
   * Guidance about this provider's write tools. Hoot adds it only when at
   * least one write tool is enabled, so read-only connections never see it.
   */
  writeInstructions?: string;
  tools: readonly ToolDeclaration<NoInfer<Operation>>[];
  /**
   * Former advertised names mapped to a current local tool name. They are
   * accepted from stored proposals and replays but never advertised.
   */
  legacy?: Readonly<Record<string, string>>;
}

export interface ProviderTools {
  readonly id: string;
  readonly displayName: string;
  readonly description: string;
  readonly instructions?: string;
  readonly writeInstructions?: string;
  readonly operations: readonly string[];
  readonly tools: readonly ToolDeclaration[];
  readonly legacy: Readonly<Record<string, string>>;
}

function fail(message: string): never {
  throw new Error(`Invalid tool declaration: ${message}`);
}

function plain(value: unknown): value is Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return false;
  const proto = Object.getPrototypeOf(value);
  return proto === Object.prototype || proto === null;
}

/** Visible prose: not blank, bounded and free of control characters except newlines. */
function prose(value: unknown, max: number, what: string): string {
  if (typeof value !== "string" || !value.trim()) fail(`missing ${what}`);
  if (value.length > max) fail(`${what} exceeds ${max} characters`);
  if (/[\p{Cc}]/u.test(value.replaceAll("\n", ""))) fail(`${what} contains control characters`);
  return value;
}

/** Declare one model-facing tool bound to a planner operation. */
export function tool<
  Input extends z.ZodObject,
  const Operation extends string,
  const Name extends string = string,
>(
  options: ToolOptions<Input, Operation> & { name: Name },
): ToolDeclaration<Operation> & { readonly name: Name } {
  if (!plain(options)) fail("expected an object");
  const { name, description, input, access, capabilities, operation, example, output } = options;
  if (typeof name !== "string" || !NAME.test(name)) fail(`name ${JSON.stringify(name)}`);
  prose(description, LIMITS.toolDescription, `description for ${name}`);
  if (/\bexample arguments\b/i.test(description))
    fail(`${name} description must not embed its own example`);
  if (!(input instanceof z.ZodObject)) fail(`${name} input must be a Zod object`);
  if (typeof access !== "string" || !ACCESS.includes(access))
    fail(`${name} access mode ${JSON.stringify(access)}`);
  if (
    !Array.isArray(capabilities) ||
    !capabilities.length ||
    capabilities.length > LIMITS.capabilities ||
    capabilities.some((c) => typeof c !== "string" || !NAME.test(c)) ||
    new Set(capabilities).size !== capabilities.length
  )
    fail(`${name} capabilities`);
  if (typeof operation !== "string" || !OPERATION.test(operation)) fail(`${name} operation`);
  if (!plain(example)) fail(`${name} example must be an object`);
  if (output !== undefined && !(output instanceof z.ZodObject))
    fail(`${name} output must be a Zod object`);
  return Object.freeze({
    name,
    description,
    input,
    access,
    capabilities: Object.freeze([...capabilities]),
    operation,
    example: example as Record<string, unknown>,
    ...(options.minutesCommand ? { minutesCommand: true } : {}),
    ...(options.preview && { preview: options.preview }),
    ...(output === undefined ? {} : { output }),
  });
}

/** Validate a provider's tools against its planner operations. */
export function defineTools<const Operation extends string, const Name extends string = string>(
  options: ProviderOptions<Operation> & { tools: readonly { readonly name: Name }[] },
): ProviderTools & { readonly tools: readonly (ToolDeclaration & { readonly name: Name })[] } {
  if (!plain(options)) fail("expected an object");
  const {
    plugin,
    displayName,
    description,
    instructions,
    writeInstructions,
    tools,
    legacy = {},
  } = options;
  if (!plugin || typeof plugin.id !== "string" || !PLUGIN_ID.test(plugin.id)) fail("provider id");
  const id = plugin.id;
  if (RESERVED_PROVIDERS.includes(id)) fail(`provider id ${id} is reserved`);
  if (!Array.isArray(plugin.operations)) fail(`${id} planner must list its operations`);
  const operations = new Set<string>(plugin.operations);
  prose(displayName, LIMITS.displayName, "display name");
  if (displayName.includes("\n")) fail("display name must be one line");
  prose(description, LIMITS.providerDescription, "provider description");
  if (instructions !== undefined) prose(instructions, LIMITS.instructions, "instructions");
  if (writeInstructions !== undefined)
    prose(writeInstructions, LIMITS.instructions, "write instructions");
  if (
    !Array.isArray(tools) ||
    tools.length > LIMITS.tools ||
    (tools.length === 0 &&
      ([...operations].some((operation) => !operation.startsWith("setup_")) ||
        instructions !== undefined ||
        writeInstructions !== undefined)) ||
    (tools.length > 0 && operations.size === 0)
  )
    fail(`${id} tool list`);
  if (writeInstructions !== undefined && !tools.some((t) => t?.access === "write"))
    fail(`${id} write instructions need a write tool`);

  const names = new Set<string>();
  for (const t of tools) {
    if (!t || !Object.isFrozen(t) || typeof t.name !== "string")
      fail(`${id} tools must come from tool()`);
    const advertised = `${id}_${t.name}`;
    if (!ADVERTISED.test(advertised)) fail(`name ${advertised} is too long`);
    if (RESERVED_TOOLS.includes(advertised)) fail(`name ${advertised} is reserved`);
    const standalone = Object.hasOwn(STANDALONE_TOOLS, advertised)
      ? STANDALONE_TOOLS[advertised]
      : undefined;
    if (standalone !== undefined && standalone !== `${id}/${t.operation}`)
      fail(`name ${advertised} is reserved for ${standalone}`);
    if (names.has(t.name)) fail(`duplicate tool ${advertised}`);
    names.add(t.name);
    if (!operations.has(t.operation)) fail(`${advertised} binds unknown operation ${t.operation}`);
  }
  if (!plain(legacy)) fail("legacy names");
  const advertisedNames = new Set([...names].map((n) => `${id}_${n}`));
  for (const [old, current] of Object.entries(legacy)) {
    if (
      !ADVERTISED.test(old) ||
      RESERVED_TOOLS.includes(old) ||
      Object.hasOwn(STANDALONE_TOOLS, old)
    )
      fail(`legacy name ${old}`);
    if (advertisedNames.has(old)) fail(`legacy name ${old} is still advertised`);
    if (typeof current !== "string" || !names.has(current))
      fail(`legacy name ${old} maps to unknown tool`);
  }
  // Generate every schema now so a broken declaration fails where it is written.
  for (const t of tools) entry(id, t);
  return Object.freeze({
    id,
    displayName,
    description,
    ...(instructions === undefined ? {} : { instructions }),
    ...(writeInstructions === undefined ? {} : { writeInstructions }),
    operations: Object.freeze([...operations]),
    tools: Object.freeze([...tools]) as readonly (ToolDeclaration & { readonly name: Name })[],
    legacy: Object.freeze({ ...legacy }),
  });
}

/** JSON Schema for one tool. Rejects schemas the host cannot enforce. */
function parameters(advertised: string, t: ToolDeclaration): Record<string, any> {
  let schema: Record<string, any>;
  let output: unknown;
  try {
    schema = z.toJSONSchema(t.input, { io: "input", unrepresentable: "throw" }) as Record<
      string,
      any
    >;
    output = z.toJSONSchema(t.input, { io: "output", unrepresentable: "throw" });
  } catch {
    fail(`${advertised} input schema cannot be represented as JSON Schema`);
  }
  // The host checks raw JSON arguments, so a schema must not transform or default values.
  if (JSON.stringify(schema) !== JSON.stringify(output))
    fail(`${advertised} input must not use transforms, defaults or pipes`);
  delete schema.$schema;
  if (schema.type !== "object" || !plain(schema.properties))
    fail(`${advertised} input must be an object`);
  if (schema.additionalProperties !== false) fail(`${advertised} input must use z.strictObject`);
  if ("$defs" in schema || "$ref" in schema || "definitions" in schema)
    fail(`${advertised} input must not use references`);
  const fields = Object.entries(schema.properties as Record<string, any>);
  if (fields.length > LIMITS.fields) fail(`${advertised} has too many fields`);
  for (const [field, spec] of fields) {
    if (!NAME.test(field)) fail(`${advertised} field name ${field}`);
    prose(spec?.description, LIMITS.fieldDescription, `description for ${advertised}.${field}`);
  }
  const parsed = t.input.safeParse(t.example);
  if (!parsed.success) fail(`${advertised} example does not match its input schema`);
  return { ...schema, examples: [t.example] };
}

const OUTPUT_KEYS: Record<string, readonly string[]> = {
  object: ["type", "properties", "required", "additionalProperties", "description"],
  array: ["type", "items", "minItems", "maxItems", "description"],
  string: ["type", "minLength", "maxLength", "enum", "description"],
  integer: ["type", "minimum", "maximum", "description"],
  number: ["type", "minimum", "maximum", "description"],
  boolean: ["type", "description"],
};

/** Check one output schema node against the subset the Rust host enforces. */
function outputNode(name: string, node: any, depth: number) {
  if (!plain(node) || depth > 6) fail(`${name} output schema is too deep or invalid`);
  // Zod emits constrained nullable scalars as anyOf instead of a type pair.
  if (Object.keys(node).length === 1 && Array.isArray(node.anyOf) && node.anyOf.length === 2) {
    const [value, empty] = node.anyOf;
    if (
      typeof value.type === "string" &&
      empty.type === "null" &&
      Object.keys(empty).length === 1
    ) {
      delete node.anyOf;
      Object.assign(node, value, { type: [value.type, "null"] });
    }
  }
  const types = Array.isArray(node.type) ? node.type : [node.type];
  const kinds = types.filter((t: unknown) => t !== "null");
  if (kinds.length !== 1 || types.length > 2 || !(kinds[0] in OUTPUT_KEYS))
    fail(`${name} output uses an unsupported type`);
  const kind = kinds[0] as string;
  for (const key of Object.keys(node))
    if (!OUTPUT_KEYS[kind].includes(key)) fail(`${name} output uses unsupported keyword ${key}`);
  if (kind === "object") {
    if (node.additionalProperties !== false || !plain(node.properties))
      fail(`${name} output objects must be strict`);
    for (const child of Object.values(node.properties)) outputNode(name, child, depth + 1);
  }
  if (kind === "array") {
    if (typeof node.maxItems !== "number") fail(`${name} output arrays need a maximum length`);
    outputNode(name, node.items, depth + 1);
  }
}

/** JSON Schema for a tool result, or undefined when the tool has none. */
function outputSchema(advertised: string, t: ToolDeclaration) {
  if (t.output === undefined) return undefined;
  let schema: Record<string, any>;
  try {
    schema = z.toJSONSchema(t.output, { io: "output", unrepresentable: "throw" }) as Record<
      string,
      any
    >;
  } catch {
    fail(`${advertised} output schema cannot be represented as JSON Schema`);
  }
  delete schema.$schema;
  if (schema.type !== "object") fail(`${advertised} output must be an object`);
  outputNode(advertised, schema, 0);
  return schema;
}

/** Strings, finite numbers, booleans, null, arrays and plain objects only. */
function json(value: unknown): boolean {
  if (value === null || typeof value === "string" || typeof value === "boolean") return true;
  if (typeof value === "number") return Number.isFinite(value);
  if (Array.isArray(value)) return value.every(json);
  return plain(value) && Object.values(value).every(json);
}

function entry(provider: string, t: ToolDeclaration) {
  const name = `${provider}_${t.name}`;
  if (!json(t.example)) fail(`${name} example must be plain JSON`);
  const example = JSON.stringify(canonical(t.example));
  if (example.length > LIMITS.example) fail(`${name} example is too large`);
  return {
    name,
    local_name: t.name,
    operation: t.operation,
    access: t.access,
    capabilities: [...t.capabilities].sort(),
    // The description Rig sends. Models often ignore JSON Schema examples.
    description: `${t.description} Example arguments: ${example}`,
    example: t.example,
    parameters: parameters(name, t),
    ...(t.minutesCommand ? { minutes_command: true } : {}),
    ...(t.preview && { preview: outputSchema(name, { ...t, output: t.preview }) }),
    ...(t.output === undefined ? {} : { output: outputSchema(name, t) }),
  };
}

/** Recursively sort object keys so equal declarations serialize identically. */
function canonical(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(canonical);
  if (value && typeof value === "object") {
    const out: Record<string, unknown> = {};
    for (const key of Object.keys(value).sort()) out[key] = canonical((value as any)[key]);
    return out;
  }
  return value;
}

export function defineRepositoryTools<const Operation extends string>(
  options: Omit<ProviderOptions<Operation>, "tools">,
): ProviderTools & { readonly skills: readonly [] } {
  return Object.freeze({ ...defineTools({ ...options, tools: [] }), skills: [] as const });
}

/**
 * The versioned, deterministic tool manifest. It holds names, prose, schemas
 * and bindings only. Credentials, runtime data and functions are never copied.
 */
export function toolManifest(providers: readonly ProviderTools[]): string {
  const seen = new Set<string>();
  const advertised = new Set<string>();
  const sorted = [...providers].sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  const out = sorted.map((p) => {
    if (!Object.isFrozen(p) || !Array.isArray(p.tools))
      fail("providers must come from defineTools()");
    if (seen.has(p.id)) fail(`duplicate provider ${p.id}`);
    seen.add(p.id);
    const tools = p.tools.map((t) => entry(p.id, t)).sort((a, b) => (a.name < b.name ? -1 : 1));
    for (const t of tools) {
      if (advertised.has(t.name)) fail(`duplicate tool ${t.name}`);
      advertised.add(t.name);
    }
    const legacy = Object.entries(p.legacy)
      .map(([name, local]) => ({ name, tool: `${p.id}_${local}` }))
      .sort((a, b) => (a.name < b.name ? -1 : 1));
    return {
      id: p.id,
      display_name: p.displayName,
      description: p.description,
      ...(p.instructions === undefined ? {} : { instructions: p.instructions }),
      ...(p.writeInstructions === undefined ? {} : { write_instructions: p.writeInstructions }),
      operations: [...p.operations].sort(),
      tools,
      legacy,
    };
  });
  for (const p of out)
    for (const l of p.legacy)
      if (advertised.has(l.name)) fail(`legacy name ${l.name} is advertised`);
  return JSON.stringify(canonical({ version: MANIFEST_VERSION, providers: out }), null, 2) + "\n";
}
