// Build-time Apps metadata. `setup-build.ts` turns reviewed declarations into
// a versioned JSON manifest that the Rust host serves and one generic React
// renderer draws. The manifest is data only: ids, plain-text prose, field
// constraints and references to host-approved operations. It never holds
// code, HTML, component names, credential values or secret defaults.
import { validateRegistration, type CredentialField, type CredentialForm } from "./auth.js";
import type { Planner } from "./tools.js";
import { sha256 } from "./sha256.js";
import { OPERATION, PLUGIN_ID } from "./identity.js";
import type { OperationRef } from "./identity.js";

export type { OperationRef } from "./identity.js";
export { operationKey, parseOperationKey } from "./identity.js";

export const SETUP_MANIFEST_VERSION = 1;

/** Option sources the host owns. A plugin cannot define or replace them. */
export const HOST_SOURCES = Object.freeze(["slack_channels"] as const);
export type HostSource = (typeof HOST_SOURCES)[number];

/** Apps card groups. The renderer may show unknown future values as `other`. */
export const CATEGORIES = Object.freeze([
  "agents",
  "code",
  "issues",
  "observability",
  "other",
] as const);
export type Category = (typeof CATEGORIES)[number];

export const SETUP_LIMITS = Object.freeze({
  displayName: 80,
  summary: 300,
  guideSteps: 8,
  guideStep: 400,
  label: 80,
  help: 300,
  placeholder: 120,
  confirm: 300,
  authChoices: 4,
  sections: 12,
  fields: 48,
  choices: 100,
  sources: 16,
  oneOf: 32,
  pattern: 200,
  textBytes: 4096,
  secretBytes: 65536,
  fileBytes: 1048576,
  multiple: 50,
  pageSize: 100,
});

/** Section, source, auth and credential field ids. */
const NAME = /^[a-z][a-z0-9_]{0,47}$/;
const FIELD = /^[a-z][A-Za-z0-9_]{0,47}$/;
const ITEM_KEY = /^[A-Za-z][A-Za-z0-9_]{0,47}$/;
const EXTENSION = /^\.[a-z0-9]{1,15}$/;

// ---------------------------------------------------------------------------
// Declaration types

/** Show a field only when another field or the chosen auth method matches. */
export type Condition =
  | { field: string; equals: string | number | boolean }
  | { field: string; oneOf: readonly (string | number)[] }
  | { auth: readonly string[] };

interface Base {
  /** Stable settings key. Never rename it: stored values are keyed by it. */
  id: string;
  label: string;
  /** Plain text shown under the control. */
  help?: string;
  /** Required only while the field is visible. */
  required?: boolean;
  visibleWhen?: Condition;
}

export interface TextOptions extends Base {
  default?: string;
  placeholder?: string;
  minLength?: number;
  /** Characters, at most 4096. Defaults to 256. */
  maxLength?: number;
  /** A regular expression the whole value must match. No lookaround or backreferences. */
  pattern?: string;
  multiline?: boolean;
}

export interface NumberOptions extends Base {
  default?: number;
  min: number;
  max: number;
  integer?: boolean;
}

export interface SecretOptions extends Base {
  /** Largest value in bytes. Defaults to 4096. Secrets never have defaults. */
  maxBytes?: number;
}

export interface FileOptions extends Base {
  /** Allowed extensions, such as `[".pem"]`. */
  accept: readonly string[];
  maxBytes: number;
}

export interface BooleanOptions extends Omit<Base, "required"> {
  /** Defaults to false. */
  default?: boolean;
}

export interface Choice {
  value: string;
  label: string;
  help?: string;
}

export interface SelectOptions extends Base {
  choices: readonly Choice[];
  default?: string;
  multiple?: boolean;
}

export interface DynamicSelectOptions extends Base {
  /** A source id from `defineSetup({ sources })`. */
  source: string;
  /** Source input name → id of the field that supplies it. */
  inputs?: Readonly<Record<string, string>>;
  multiple?: boolean;
}

export interface ChannelOptions extends Base {
  multiple?: boolean;
}

type Kind = "text" | "number" | "secret" | "file" | "boolean" | "select" | "dynamicSelect";

export type FieldDeclaration =
  | ({ kind: "text" } & TextOptions)
  | ({ kind: "number" } & NumberOptions)
  | ({ kind: "secret" } & SecretOptions)
  | ({ kind: "file" } & FileOptions)
  | ({ kind: "boolean" } & BooleanOptions)
  | ({ kind: "select" } & SelectOptions)
  | ({ kind: "dynamicSelect" } & DynamicSelectOptions);

export interface Section {
  id: string;
  title: string;
  description?: string;
  fields: readonly FieldDeclaration[];
}

/**
 * Dynamic options from one approved, read-only planner operation. The host
 * runs the operation with the bound inputs, `query` when searchable and an
 * opaque `cursor`, and expects `{ items: [...], cursor?: string }` back.
 */
export interface SourceOptions<Operation extends string = string> {
  operation: Operation;
  /** Names of required inputs. Each dynamic select binds every one to a field. */
  inputs?: readonly string[];
  /** Whether the host passes the user's search text as `query`. */
  search?: boolean;
  /** Items per page, 1 to 100. Defaults to 50. */
  pageSize?: number;
  /** Item keys holding the stored value, the visible label and optional detail. */
  item: { value: string; label: string; detail?: string };
  /** The host rejects saved or returned values that do not match. */
  valuePattern?: string;
}

export interface AuthChoice {
  form: CredentialForm;
  description?: string;
}

export interface Actions<Operation extends string = string> {
  connect?: { label?: string };
  /** A read-only operation that proves the saved credentials work. */
  test?: { operation: Operation; label?: string };
  /** Replace the stored secret and file fields of the active auth method. */
  rotate?: { label?: string; confirm?: string };
  disconnect?: { label?: string; confirm?: string };
}

export interface NotificationSetup<Operation extends string> {
  /** An implemented host handshake, not a URL or planner action. */
  protocol: "paws_project_webhook_v1";
  /** Legacy action-capable apps pin the origin to this operation. Omit for origin-only access. */
  originOperation?: Operation;
  title: string;
  description: string;
  instructions: string;
  /** Optional label for existing, separate action credentials. */
  actionCredentialsLabel?: string;
}

export interface SetupOptions<Operation extends string> {
  plugin: Planner<Operation>;
  displayName: string;
  /** Single filled SVG path on a 24 by 24 canvas. No markup or image URL. */
  icon?: { path: string; color: string };
  summary: string;
  category?: Category;
  /** Ordered plain-text steps. No links or markup. */
  guide: readonly string[];
  /** Supported auth methods, in display order. Omit for plugins without credentials. */
  auth?: readonly (CredentialForm | AuthChoice)[];
  sections?: readonly Section[];
  sources?: Readonly<Record<string, SourceOptions<NoInfer<Operation>>>>;
  actions?: Actions<NoInfer<Operation>>;
  notificationSetup?: NotificationSetup<NoInfer<Operation>>;
}

export interface PluginSetup {
  readonly id: string;
  /** The manifest entry, already validated and canonical. */
  readonly entry: Readonly<Record<string, unknown>>;
}

// ---------------------------------------------------------------------------
// Builders. They only tag the kind; defineSetup validates everything.

const tag =
  <K extends Kind, O>(kind: K) =>
  (options: O) =>
    ({ ...options, kind }) as { kind: K } & O;

export const field = Object.freeze({
  text: tag<"text", TextOptions>("text"),
  number: tag<"number", NumberOptions>("number"),
  secret: tag<"secret", SecretOptions>("secret"),
  file: tag<"file", FileOptions>("file"),
  boolean: tag<"boolean", BooleanOptions>("boolean"),
  select: tag<"select", SelectOptions>("select"),
  dynamicSelect: tag<"dynamicSelect", DynamicSelectOptions>("dynamicSelect"),
  /** The host's picker of approved Slack channels. */
  slackChannel: (options: ChannelOptions) =>
    ({ ...options, kind: "dynamicSelect", source: "slack_channels" }) as {
      kind: "dynamicSelect";
    } & DynamicSelectOptions,
});

export function section(options: Section): Section {
  return options;
}

export function source<const Operation extends string>(
  options: SourceOptions<Operation>,
): SourceOptions<Operation> {
  return options;
}

// ---------------------------------------------------------------------------
// Validation

function fail(message: string): never {
  throw new Error(`Invalid setup declaration: ${message}`);
}

function plain(value: unknown): value is Record<string, any> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return false;
  const proto = Object.getPrototypeOf(value);
  return proto === Object.prototype || proto === null;
}

/** Reject properties the manifest does not support instead of dropping them. */
function only(value: unknown, keys: readonly string[], what: string): Record<string, any> {
  if (!plain(value)) fail(`${what} must be a plain object`);
  for (const key of Object.keys(value))
    if (!keys.includes(key)) fail(`${what} has unsupported property ${key}`);
  for (const sym of Object.getOwnPropertySymbols(value)) fail(`${what} has ${String(sym)}`);
  return value;
}

/** Plain text: bounded, no control characters, markup or URLs. */
function prose(value: unknown, max: number, what: string, multiline = false): string {
  if (typeof value !== "string" || !value.trim()) fail(`missing ${what}`);
  if (value.length > max) fail(`${what} exceeds ${max} characters`);
  const body = multiline ? value.replaceAll("\n", "") : value;
  if (/\p{Cc}/u.test(body)) fail(`${what} contains control characters`);
  if (/<\/?[A-Za-z!?]/.test(value)) fail(`${what} must be plain text, not markup`);
  if (/[A-Za-z][A-Za-z0-9+.-]*:\/\//.test(value) || /\bjavascript:/i.test(value))
    fail(`${what} must not contain URLs`);
  return value;
}

function optionalProse(value: unknown, max: number, what: string) {
  return value === undefined ? undefined : prose(value, max, what);
}

function int(value: unknown, min: number, max: number, what: string): number {
  if (!Number.isSafeInteger(value) || (value as number) < min || (value as number) > max)
    fail(`${what} must be an integer from ${min} to ${max}`);
  return value as number;
}

function bool(value: unknown, what: string): boolean | undefined {
  if (value !== undefined && typeof value !== "boolean") fail(`${what} must be a boolean`);
  return value as boolean | undefined;
}

/** A regular expression both JavaScript and Rust's `regex` crate accept the same way. */
function pattern(value: unknown, what: string): RegExp {
  if (typeof value !== "string" || !value || value.length > SETUP_LIMITS.pattern)
    fail(`${what} pattern`);
  if (/\(\?<?[=!]|\\[1-9]|\\k</.test(value))
    fail(`${what} pattern must not use lookaround or backreferences`);
  try {
    return new RegExp(`^(?:${value})$`, "u");
  } catch {
    fail(`${what} pattern does not compile`);
  }
}

const BASE = ["kind", "id", "label", "help", "required", "visibleWhen"];
const KEYS: Record<Kind, string[]> = {
  text: [...BASE, "default", "placeholder", "minLength", "maxLength", "pattern", "multiline"],
  number: [...BASE, "default", "min", "max", "integer"],
  secret: [...BASE, "maxBytes"],
  file: [...BASE, "accept", "maxBytes"],
  boolean: ["kind", "id", "label", "help", "visibleWhen", "default"],
  select: [...BASE, "choices", "default", "multiple"],
  dynamicSelect: [...BASE, "source", "inputs", "multiple"],
};

type Out = Record<string, unknown>;

function compileField(raw: unknown, sources: Map<string, Out>): Out {
  const kind = plain(raw) ? raw.kind : undefined;
  if (typeof kind !== "string" || !Object.hasOwn(KEYS, kind))
    fail(`field kind ${JSON.stringify(kind)} is not supported`);
  const f = only(raw, KEYS[kind as Kind], `field ${JSON.stringify((raw as Out).id)}`);
  if (typeof f.id !== "string" || !FIELD.test(f.id)) fail(`field id ${JSON.stringify(f.id)}`);
  const what = `field ${f.id}`;
  const out: Out = {
    id: f.id,
    kind,
    label: prose(f.label, SETUP_LIMITS.label, `${what} label`),
    required: kind === "boolean" ? false : (bool(f.required, `${what} required`) ?? false),
  };
  const help = optionalProse(f.help, SETUP_LIMITS.help, `${what} help`);
  if (help !== undefined) out.help = help;
  const noDefault = (reason: string) => {
    if (f.default !== undefined) fail(`${what} must not have a default: ${reason}`);
  };
  switch (kind) {
    case "text": {
      const max =
        f.maxLength === undefined
          ? 256
          : int(f.maxLength, 1, SETUP_LIMITS.textBytes, `${what} maxLength`);
      const min = f.minLength === undefined ? 0 : int(f.minLength, 0, max, `${what} minLength`);
      Object.assign(out, {
        max_length: max,
        min_length: min,
        multiline: bool(f.multiline, `${what} multiline`) ?? false,
      });
      const re = f.pattern === undefined ? undefined : pattern(f.pattern, what);
      if (re) out.pattern = f.pattern;
      if (f.placeholder !== undefined)
        out.placeholder = prose(f.placeholder, SETUP_LIMITS.placeholder, `${what} placeholder`);
      if (f.default !== undefined) {
        const d = f.default;
        if (
          typeof d !== "string" ||
          [...d].length < min ||
          [...d].length > max ||
          (re && !re.test(d)) ||
          /\p{Cc}/u.test(out.multiline ? d.replaceAll("\n", "") : d)
        )
          fail(`${what} default violates its constraints`);
        out.default = d;
      }
      break;
    }
    case "number": {
      if (
        typeof f.min !== "number" ||
        typeof f.max !== "number" ||
        !Number.isFinite(f.min) ||
        !Number.isFinite(f.max) ||
        f.min > f.max
      )
        fail(`${what} needs a finite min and max`);
      const integer = bool(f.integer, `${what} integer`) ?? false;
      if (integer && (!Number.isSafeInteger(f.min) || !Number.isSafeInteger(f.max)))
        fail(`${what} integer bounds must be safe integers`);
      Object.assign(out, { min: f.min, max: f.max, integer });
      if (f.default !== undefined) {
        const d = f.default;
        if (
          typeof d !== "number" ||
          !Number.isFinite(d) ||
          d < f.min ||
          d > f.max ||
          (integer && !Number.isSafeInteger(d))
        )
          fail(`${what} default violates its constraints`);
        out.default = d;
      }
      break;
    }
    case "secret":
      noDefault("secrets are write-only");
      out.max_bytes =
        f.maxBytes === undefined
          ? 4096
          : int(f.maxBytes, 1, SETUP_LIMITS.secretBytes, `${what} maxBytes`);
      break;
    case "file": {
      noDefault("files are write-only");
      out.max_bytes = int(f.maxBytes, 1, SETUP_LIMITS.fileBytes, `${what} maxBytes`);
      const accept = f.accept;
      if (
        !Array.isArray(accept) ||
        !accept.length ||
        accept.length > 8 ||
        accept.some((a) => typeof a !== "string" || !EXTENSION.test(a)) ||
        new Set(accept).size !== accept.length
      )
        fail(`${what} accept must list lowercase extensions such as .pem`);
      out.accept = [...accept];
      break;
    }
    case "boolean":
      out.default = bool(f.default, `${what} default`) ?? false;
      break;
    case "select": {
      const choices = f.choices;
      if (!Array.isArray(choices) || !choices.length || choices.length > SETUP_LIMITS.choices)
        fail(`${what} needs 1 to ${SETUP_LIMITS.choices} choices`);
      out.choices = choices.map((c: unknown, i: number) => {
        const choice = only(c, ["value", "label", "help"], `${what} choice ${i}`);
        if (
          typeof choice.value !== "string" ||
          !choice.value ||
          choice.value.length > 128 ||
          /\p{Cc}/u.test(choice.value)
        )
          fail(`${what} choice value ${JSON.stringify(choice.value)}`);
        const entry: Out = {
          value: choice.value,
          label: prose(choice.label, SETUP_LIMITS.label, `${what} choice label`),
        };
        const h = optionalProse(choice.help, SETUP_LIMITS.help, `${what} choice help`);
        if (h !== undefined) entry.help = h;
        return entry;
      });
      const values = (out.choices as Out[]).map((c) => c.value);
      if (new Set(values).size !== values.length) fail(`${what} has duplicate choices`);
      out.multiple = bool(f.multiple, `${what} multiple`) ?? false;
      if (f.default !== undefined) {
        if (out.multiple) fail(`${what} must not have a default: multiple selects start empty`);
        if (!values.includes(f.default)) fail(`${what} default is not one of its choices`);
        out.default = f.default;
      }
      break;
    }
    case "dynamicSelect": {
      noDefault("dynamic options are only known at runtime");
      const id = f.source;
      const host = (HOST_SOURCES as readonly string[]).includes(id);
      if (typeof id !== "string" || (!host && !sources.has(id)))
        fail(`${what} references unknown source ${JSON.stringify(id)}`);
      const inputs = only(f.inputs ?? {}, Object.keys(f.inputs ?? {}), `${what} inputs`);
      const expected = host ? [] : (sources.get(id)!.inputs as string[]);
      const given = Object.keys(inputs).sort();
      if (JSON.stringify(given) !== JSON.stringify([...expected].sort()))
        fail(
          `${what} must bind exactly the inputs of source ${id}: ${expected.join(", ") || "none"}`,
        );
      for (const [name, ref] of Object.entries(inputs))
        if (typeof ref !== "string" || !FIELD.test(ref)) fail(`${what} input ${name}`);
      Object.assign(out, {
        source: id,
        ...(host ? { host: true } : {}),
        inputs: Object.fromEntries(given.map((k) => [k, inputs[k]])),
        multiple: bool(f.multiple, `${what} multiple`) ?? false,
      });
      break;
    }
  }
  if (f.visibleWhen !== undefined) out.visible_when = condition(f.visibleWhen, what);
  return out;
}

function condition(raw: unknown, what: string): Out {
  if (plain(raw) && "auth" in raw) {
    const c = only(raw, ["auth"], `${what} visibleWhen`);
    if (
      !Array.isArray(c.auth) ||
      !c.auth.length ||
      c.auth.some((a: unknown) => typeof a !== "string" || !NAME.test(a)) ||
      new Set(c.auth).size !== c.auth.length
    )
      fail(`${what} visibleWhen.auth`);
    return { auth: [...c.auth] };
  }
  if (plain(raw) && "oneOf" in raw) {
    const c = only(raw, ["field", "oneOf"], `${what} visibleWhen`);
    if (
      !Array.isArray(c.oneOf) ||
      !c.oneOf.length ||
      c.oneOf.length > SETUP_LIMITS.oneOf ||
      c.oneOf.some(
        (v: unknown) => typeof v !== "string" && !(typeof v === "number" && Number.isFinite(v)),
      )
    )
      fail(`${what} visibleWhen.oneOf`);
    return { field: c.field, one_of: [...c.oneOf] };
  }
  const c = only(raw, ["field", "equals"], `${what} visibleWhen`);
  const v = c.equals;
  if (!(
    typeof v === "string" ||
    typeof v === "boolean" ||
    (typeof v === "number" && Number.isFinite(v))
  ))
    fail(`${what} visibleWhen needs equals, oneOf or auth`);
  return { field: c.field, equals: v };
}

function compileSource(id: string, raw: unknown, operations: ReadonlySet<string>): Out {
  if (!NAME.test(id) || (HOST_SOURCES as readonly string[]).includes(id)) fail(`source id ${id}`);
  const s = only(
    raw,
    ["operation", "inputs", "search", "pageSize", "item", "valuePattern"],
    `source ${id}`,
  );
  if (
    typeof s.operation !== "string" ||
    !OPERATION.test(s.operation) ||
    !operations.has(s.operation)
  )
    fail(`source ${id} binds unknown operation ${s.operation}`);
  const inputs = s.inputs ?? [];
  if (
    !Array.isArray(inputs) ||
    inputs.length > 8 ||
    inputs.some(
      (i: unknown) =>
        typeof i !== "string" || !NAME.test(i) || ["query", "cursor", "limit"].includes(i),
    ) ||
    new Set(inputs).size !== inputs.length
  )
    fail(`source ${id} inputs must be unique names other than query, cursor and limit`);
  const item = only(s.item, ["value", "label", "detail"], `source ${id} item`);
  for (const key of ["value", "label"])
    if (typeof item[key] !== "string" || !ITEM_KEY.test(item[key]))
      fail(`source ${id} item.${key}`);
  if (item.detail !== undefined && (typeof item.detail !== "string" || !ITEM_KEY.test(item.detail)))
    fail(`source ${id} item.detail`);
  const out: Out = {
    id,
    operation: s.operation,
    inputs: [...inputs],
    search: bool(s.search, `source ${id} search`) ?? false,
    page_size:
      s.pageSize === undefined
        ? 50
        : int(s.pageSize, 1, SETUP_LIMITS.pageSize, `source ${id} pageSize`),
    item: { ...item },
  };
  if (s.valuePattern !== undefined) {
    pattern(s.valuePattern, `source ${id}`);
    out.value_pattern = s.valuePattern;
  }
  return out;
}

function compileAuth(raw: unknown, provider: string): Out {
  const choice =
    plain(raw) && "form" in raw ? only(raw, ["form", "description"], "auth choice") : { form: raw };
  const form = choice.form as CredentialForm;
  if (
    !plain(form) ||
    typeof form.id !== "string" ||
    !plain(form.auth) ||
    !Array.isArray(form.fields)
  )
    fail("auth choices must come from auth.oauth2, auth.githubApp or auth.apiKey");
  if (form.provider !== provider)
    fail(`auth choice ${form.id} belongs to provider ${form.provider}`);
  const kind = form.auth.kind;
  if (!["oauth2", "githubApp", "apiKey"].includes(kind)) fail(`auth kind ${kind}`);
  // Only opt-in registration destinations and scopes are public.
  // Copy only the known input keys, so a hand-built form cannot add others.
  const fields = form.fields.map((raw: CredentialField) => {
    const f = only(raw, ["name", "label", "kind", "max_bytes", "accept"], `auth ${form.id} field`);
    if (
      typeof f.name !== "string" ||
      !NAME.test(f.name) ||
      !["text", "secret", "file"].includes(f.kind)
    )
      fail(`auth ${form.id} field ${JSON.stringify(f.name)}`);
    const out: Out = {
      name: f.name,
      label: prose(f.label, SETUP_LIMITS.label, `auth ${form.id} field label`),
      kind: f.kind,
      max_bytes: int(f.max_bytes, 1, SETUP_LIMITS.secretBytes, `auth ${form.id} field max_bytes`),
    };
    if (f.kind === "file") {
      if (typeof f.accept !== "string" || !EXTENSION.test(f.accept))
        fail(`auth ${form.id} field accept`);
      out.accept = f.accept;
    } else if (f.accept !== undefined) fail(`auth ${form.id} field accept`);
    return out;
  });
  const out: Out = {
    id: form.id,
    kind,
    label: prose(form.label, SETUP_LIMITS.label, `auth ${form.id} label`),
    fields,
  };
  if (form.auth.kind === "oauth2" && form.auth.registration !== undefined) {
    const { registration, public_client, pkce, scopes, write_scopes } = form.auth;
    out.oauth = {
      registration: validateRegistration(registration, public_client, pkce),
      scopes,
      write_scopes,
    };
  }
  const description = optionalProse(
    choice.description,
    SETUP_LIMITS.help,
    `auth ${form.id} description`,
  );
  if (description !== undefined) out.description = description;
  return out;
}

/** Fail on any dependency cycle among visibility conditions and source inputs. */
function acyclic(edges: Map<string, string[]>) {
  const state = new Map<string, 1 | 2>();
  const visit = (node: string, path: string[]) => {
    if (state.get(node) === 2) return;
    if (state.get(node) === 1) fail(`dependency cycle ${[...path, node].join(" → ")}`);
    state.set(node, 1);
    for (const next of edges.get(node) ?? []) visit(next, [...path, node]);
    state.set(node, 2);
  };
  for (const node of [...edges.keys()].sort()) visit(node, []);
}

/** Validate a plugin's Apps entry, auth choices and settings. */
export function defineSetup<const Operation extends string>(
  options: SetupOptions<Operation>,
): PluginSetup {
  const o = only(
    options,
    [
      "plugin",
      "displayName",
      "icon",
      "summary",
      "category",
      "guide",
      "auth",
      "sections",
      "sources",
      "actions",
      "notificationSetup",
    ],
    "setup",
  );
  const plugin = o.plugin;
  if (!plugin || typeof plugin.id !== "string" || !PLUGIN_ID.test(plugin.id)) fail("plugin id");
  const id: string = plugin.id;
  if (!Array.isArray(plugin.operations)) fail(`${id} planner must list its operations`);
  const operations = new Set<string>(plugin.operations);

  const displayName = prose(o.displayName, SETUP_LIMITS.displayName, "display name");
  let icon: SetupOptions<Operation>["icon"];
  if (o.icon !== undefined) {
    const { path, color } = only(o.icon, ["path", "color"], "icon");
    if (
      typeof path !== "string" ||
      path.length > 4096 ||
      !/^[Mm][0-9MmLlHhVvCcSsQqTtAaZz., +-]+$/.test(path) ||
      !/[0-9]/.test(path)
    )
      fail("icon path");
    if (typeof color !== "string" || !/^#[0-9a-fA-F]{6}$/.test(color)) fail("icon color");
    icon = { path, color };
  }
  const summary = prose(o.summary, SETUP_LIMITS.summary, "summary");
  const category = o.category ?? "other";
  if (!(CATEGORIES as readonly string[]).includes(category)) fail(`category ${category}`);
  if (!Array.isArray(o.guide) || !o.guide.length || o.guide.length > SETUP_LIMITS.guideSteps)
    fail(`guide needs 1 to ${SETUP_LIMITS.guideSteps} steps`);
  const guide = o.guide.map((step: unknown, i: number) =>
    prose(step, SETUP_LIMITS.guideStep, `guide step ${i + 1}`),
  );

  const authRaw = o.auth ?? [];
  if (!Array.isArray(authRaw) || authRaw.length > SETUP_LIMITS.authChoices) fail("auth choices");
  const auth = authRaw.map((a: unknown) => compileAuth(a, id));
  const authIds = new Set(auth.map((a) => a.id as string));
  if (authIds.size !== auth.length) fail("duplicate auth choice");

  const sources = new Map<string, Out>();
  for (const [sid, raw] of Object.entries(
    only(o.sources ?? {}, Object.keys(o.sources ?? {}), "sources"),
  ).sort(([a], [b]) => (a < b ? -1 : 1)))
    sources.set(sid, compileSource(sid, raw, operations));
  if (sources.size > SETUP_LIMITS.sources) fail("too many sources");

  const sectionsRaw = o.sections ?? [];
  if (!Array.isArray(sectionsRaw) || sectionsRaw.length > SETUP_LIMITS.sections) fail("sections");
  const fields = new Map<string, Out>();
  const sectionIds = new Set<string>();
  const sections = sectionsRaw.map((raw: unknown) => {
    const s = only(raw, ["id", "title", "description", "fields"], "section");
    if (typeof s.id !== "string" || !NAME.test(s.id)) fail(`section id ${JSON.stringify(s.id)}`);
    if (sectionIds.has(s.id)) fail(`duplicate section ${s.id}`);
    sectionIds.add(s.id);
    if (!Array.isArray(s.fields) || !s.fields.length) fail(`section ${s.id} needs fields`);
    const out: Out = {
      id: s.id,
      title: prose(s.title, SETUP_LIMITS.label, `section ${s.id} title`),
    };
    const description = optionalProse(
      s.description,
      SETUP_LIMITS.help,
      `section ${s.id} description`,
    );
    if (description !== undefined) out.description = description;
    out.fields = s.fields.map((f: unknown) => {
      const compiled = compileField(f, sources);
      if (fields.has(compiled.id as string)) fail(`duplicate field ${compiled.id}`);
      fields.set(compiled.id as string, compiled);
      return compiled;
    });
    return out;
  });
  if (fields.size > SETUP_LIMITS.fields) fail("too many fields");
  if (!auth.length && !fields.size && o.notificationSetup === undefined)
    fail(`${id} needs an auth choice, a settings field or notification setup`);

  // References: conditions and source inputs must name existing, readable fields.
  const edges = new Map<string, string[]>();
  for (const f of fields.values()) {
    const deps: string[] = [];
    const when = f.visible_when as Out | undefined;
    if (when && "auth" in when) {
      for (const a of when.auth as string[])
        if (!authIds.has(a)) fail(`field ${f.id} shows for unknown auth choice ${a}`);
    } else if (when) {
      const target = fields.get(when.field as string);
      if (!target) fail(`field ${f.id} depends on unknown field ${JSON.stringify(when.field)}`);
      if (
        !["text", "number", "boolean", "select", "dynamicSelect"].includes(target.kind as string) ||
        target.multiple
      )
        fail(`field ${f.id} cannot depend on ${target.kind} field ${target.id}`);
      const values = "one_of" in when ? (when.one_of as unknown[]) : [when.equals];
      for (const v of values) {
        const ok =
          target.kind === "boolean"
            ? typeof v === "boolean" && !("one_of" in when)
            : target.kind === "number"
              ? typeof v === "number"
              : target.kind === "select"
                ? (target.choices as Out[]).some((c) => c.value === v)
                : typeof v === "string";
        if (!ok)
          fail(`field ${f.id} condition value ${JSON.stringify(v)} cannot match ${target.id}`);
      }
      deps.push(target.id as string);
    }
    for (const ref of Object.values((f.inputs ?? {}) as Record<string, string>)) {
      const target = fields.get(ref);
      if (!target) fail(`field ${f.id} input references unknown field ${ref}`);
      if (["secret", "file", "boolean"].includes(target.kind as string) || target.multiple)
        fail(`field ${f.id} input cannot come from ${target.kind} field ${target.id}`);
      deps.push(ref);
    }
    if (deps.includes(f.id as string)) fail(`field ${f.id} depends on itself`);
    edges.set(f.id as string, deps);
  }
  acyclic(edges);

  const a = only(o.actions ?? {}, ["connect", "test", "rotate", "disconnect"], "actions");
  const actions: Out[] = [];
  const label = (value: unknown, fallback: string, what: string) =>
    value === undefined ? fallback : prose(value, SETUP_LIMITS.label, `${what} label`);
  if (auth.length) {
    const c = only(a.connect ?? {}, ["label"], "connect action");
    actions.push({ id: "connect", label: label(c.label, "Connect", "connect") });
  } else if (a.connect !== undefined) fail("connect needs an auth choice");
  if (a.test !== undefined) {
    const t = only(a.test, ["operation", "label"], "test action");
    if (typeof t.operation !== "string" || !operations.has(t.operation))
      fail(`test action binds unknown operation ${t.operation}`);
    actions.push({
      id: "test",
      operation: t.operation,
      label: label(t.label, "Test connection", "test"),
    });
  }
  if (a.rotate !== undefined) {
    const r = only(a.rotate, ["label", "confirm"], "rotate action");
    const rotatable =
      auth.some((c) => (c.fields as CredentialField[]).some((f) => f.kind !== "text")) ||
      [...fields.values()].some((f) => f.kind === "secret" || f.kind === "file");
    if (!rotatable) fail("rotate needs a secret or file field");
    const out: Out = { id: "rotate", label: label(r.label, "Rotate credentials", "rotate") };
    if (r.confirm !== undefined)
      out.confirm = prose(r.confirm, SETUP_LIMITS.confirm, "rotate confirmation");
    actions.push(out);
  }
  let notification_setup: Out | undefined;
  if (o.notificationSetup !== undefined) {
    const n = only(
      o.notificationSetup,
      [
        "protocol",
        "originOperation",
        "title",
        "description",
        "instructions",
        "actionCredentialsLabel",
      ],
      "notification setup",
    );
    if (
      n.protocol !== "paws_project_webhook_v1" ||
      (n.originOperation !== undefined && !operations.has(n.originOperation))
    )
      fail("unsupported notification setup protocol or origin operation");
    notification_setup = {
      protocol: n.protocol,
      ...(n.originOperation === undefined ? {} : { origin_operation: n.originOperation }),
      title: prose(n.title, SETUP_LIMITS.label, "notification title"),
      description: prose(n.description, SETUP_LIMITS.help, "notification description"),
      instructions: prose(n.instructions, SETUP_LIMITS.help, "notification instructions"),
      ...(n.actionCredentialsLabel !== undefined && {
        action_credentials_label: prose(
          n.actionCredentialsLabel,
          SETUP_LIMITS.label,
          "action credential label",
        ),
      }),
    };
  }
  const d = only(a.disconnect ?? {}, ["label", "confirm"], "disconnect action");
  const hasActionSetup =
    auth.length ||
    fields.size ||
    notification_setup === undefined ||
    notification_setup.origin_operation !== undefined;
  if (hasActionSetup) {
    actions.push({
      id: "disconnect",
      label: label(d.label, "Disconnect", "disconnect"),
      confirm:
        d.confirm === undefined
          ? `Disconnect ${displayName}? Hoot deletes its saved credentials and settings.`
          : prose(d.confirm, SETUP_LIMITS.confirm, "disconnect confirmation"),
    });
  } else if (a.disconnect !== undefined) {
    fail("notification-only setup cannot declare a disconnect action");
  }

  const entry = canonical({
    id,
    display_name: displayName,
    ...(icon && { icon }),
    summary,
    category,
    guide,
    auth,
    sections,
    sources: [...sources.values()],
    actions,
    ...(notification_setup && { notification_setup }),
  }) as Out;
  // The schema revision: the same entry always has the same revision on every
  // build and replica. Option reads and tests carry it in their OperationRef,
  // and saved settings record it, so the host can refuse stale references.
  entry.revision = setupRevision(entry);
  return Object.freeze({ id, entry: deepFreeze(canonical(entry) as Out) });
}

/** SHA-256 of the canonical entry without its `revision` key, as lowercase hex. */
export function setupRevision(entry: Readonly<Record<string, unknown>>): string {
  const { revision: _, ...rest } = entry;
  return sha256(JSON.stringify(canonical(rest)));
}

/**
 * Every operation reference an entry makes: its option sources and its test
 * action. Each one names a planner operation of the same plugin revision.
 */
export function operationRefs(entry: Readonly<Record<string, any>>): OperationRef[] {
  const ops = new Set<string>();
  for (const s of entry.sources ?? []) if (s.operation) ops.add(s.operation);
  for (const a of entry.actions ?? []) if (a.operation) ops.add(a.operation);
  if (entry.notification_setup?.origin_operation)
    ops.add(entry.notification_setup.origin_operation);
  return [...ops]
    .sort()
    .map((operation) => ({ plugin: entry.id, revision: entry.revision, operation }));
}

function deepFreeze<T>(value: T): T {
  if (value && typeof value === "object") {
    for (const v of Object.values(value)) deepFreeze(v);
    Object.freeze(value);
  }
  return value;
}

/** Recursively sort object keys. Arrays keep their declared order. */
function canonical(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(canonical);
  if (value && typeof value === "object") {
    const out: Record<string, unknown> = {};
    for (const key of Object.keys(value).sort()) out[key] = canonical((value as any)[key]);
    return out;
  }
  return value;
}

/**
 * The versioned, deterministic Apps manifest: plugins sorted by id, object
 * keys sorted, arrays in declared order and a trailing newline.
 */
export function setupManifest(plugins: readonly PluginSetup[]): string {
  const seen = new Set<string>();
  const sorted = [...plugins].sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  for (const p of sorted) {
    if (
      !p ||
      !Object.isFrozen(p) ||
      !Object.isFrozen(p.entry) ||
      p.entry.id !== p.id ||
      p.entry.revision !== setupRevision(p.entry)
    )
      fail("plugins must come from defineSetup()");
    if (seen.has(p.id)) fail(`duplicate plugin ${p.id}`);
    seen.add(p.id);
  }
  return (
    JSON.stringify(
      canonical({ version: SETUP_MANIFEST_VERSION, plugins: sorted.map((p) => p.entry) }),
      null,
      2,
    ) + "\n"
  );
}
