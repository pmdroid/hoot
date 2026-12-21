// Apps setup manifest (packages/sdk/SETUP_MANIFEST.md) and the host API the
// generic renderer calls. Nothing here names a plugin: every card, label,
// guide, field and action comes from the manifest the server sends.

export const PLUGIN_ID = /^[a-z][a-z0-9_]{0,47}$/;
export const MANIFEST_VERSION = 1;

export type Condition =
  | { field: string; equals: string | number | boolean }
  | { field: string; one_of: (string | number)[] }
  | { auth: string[] };

type FieldBase = {
  id: string;
  label: string;
  required: boolean;
  help?: string;
  visible_when?: Condition;
};
export type Choice = { value: string; label: string; help?: string };
export type TextField = FieldBase & {
  kind: "text";
  min_length: number;
  max_length: number;
  multiline: boolean;
  pattern?: string;
  placeholder?: string;
  default?: string;
};
export type NumberField = FieldBase & {
  kind: "number";
  min: number;
  max: number;
  integer: boolean;
  default?: number;
};
export type SecretField = FieldBase & { kind: "secret"; max_bytes: number };
export type FileField = FieldBase & { kind: "file"; accept: string[]; max_bytes: number };
export type BooleanField = FieldBase & { kind: "boolean"; default: boolean };
export type SelectField = FieldBase & {
  kind: "select";
  choices: Choice[];
  multiple: boolean;
  default?: string;
};
export type DynamicField = FieldBase & {
  kind: "dynamicSelect";
  source: string;
  inputs: Record<string, string>;
  multiple: boolean;
  host?: true;
};
export type SetupField =
  | TextField
  | NumberField
  | SecretField
  | FileField
  | BooleanField
  | SelectField
  | DynamicField;
export type Section = { id: string; title: string; description?: string; fields: SetupField[] };
export type CredentialInput = {
  name: string;
  label: string;
  kind: "text" | "secret" | "file";
  max_bytes: number;
  accept?: string;
};
export type RegistrationReview = {
  registration: {
    issuer: string;
    registration_endpoint: string;
    token_endpoint_auth_method: "none";
    source: "metadata" | "explicit";
  };
  scopes: string[];
  write_scopes: string[];
};
export type AuthChoice = {
  oauth?: RegistrationReview;
  id: string;
  kind: "oauth2" | "githubApp" | "apiKey";
  label: string;
  description?: string;
  fields: CredentialInput[];
};
export type OptionSource = {
  id: string;
  operation: string;
  inputs: string[];
  search: boolean;
  page_size: number;
  item: { value: string; label: string; detail?: string };
  value_pattern?: string;
};
export type ActionId = "connect" | "test" | "rotate" | "disconnect";
export type Action = { id: ActionId; label: string; operation?: string; confirm?: string };
export type PluginIcon = string | { path: string; color: string };
export type NotificationSetup = {
  protocol: "paws_project_webhook_v1";
  origin_operation?: string;
  title: string;
  description: string;
  instructions: string;
  action_credentials_label?: string;
};
export type PluginEntry = {
  id: string;
  revision: string;
  display_name: string;
  icon?: PluginIcon;
  summary: string;
  category: string;
  guide: string[];
  auth: AuthChoice[];
  sections: Section[];
  sources: OptionSource[];
  actions: Action[];
  notification_setup?: NotificationSetup;
};
export type SetupManifest = { version: number; plugins: PluginEntry[] };

// ---------------------------------------------------------------------------
// Host API: the Rust settings host's generic routes (packages/sdk/SETTINGS_API.md).
// Fixtures: packages/sdk/fixtures/setup/api.json, which the Rust tests also replay.

/** A saved, non-secret value. Numbers stay numbers and multiple selects are arrays. */
export type SavedValue = string | number | boolean | string[];
/** One plugin's saved settings, redacted. */
export type SavedSettings = {
  /** Optimistic concurrency token; 0 when nothing is saved. */
  revision: number;
  /** The setup revision the values were validated against. */
  schema_revision: string | null;
  /** The active auth choice. */
  auth: string | null;
  values: Record<string, SavedValue>;
  /** Secret and file fields: stored or not, never the value. */
  stored: Record<string, boolean>;
  /** API key auth choices: stored or not. */
  credentials: Record<string, boolean>;
};
export type AppState = {
  mcp_skill_preview?: boolean;
  mcp_tool_preview?: boolean;
  callback?: string;
  connected?: boolean;
  forms?: import("./types").CredentialForm[];
  account?: string;
  problem?: string;
  channels?: { name: string; approved: boolean; active: boolean }[];
  setup: PluginEntry;
  /** False: listed, but this Hoot server cannot configure it yet. */
  active: boolean;
  /** Saved against an older setup revision; save again. */
  needs_review: boolean;
  settings: SavedSettings;
};
export type AppsResponse = { version: number; connection: string; plugins: AppState[] };
export type Option = { value: string; label: string; detail?: string };
export type OptionsRequest = {
  schema_revision: string;
  field: string;
  /** Values of the fields bound as source inputs, keyed by field id. */
  inputs?: Record<string, string>;
  query?: string;
  cursor?: string;
  candidate?: string;
};
export type OptionsResponse = { complete?: boolean; options: Option[]; cursor?: string | null };
export type TestRequest = {
  schema_revision: string;
  auth: string;
  /** Unsaved API key fields. Omit to test the stored credentials. */
  fields?: Record<string, string>;
};
/** `candidate` is a short-lived handle to tested but unsaved credentials. */
export type TestResponse =
  | {
      ok: true;
      candidate?: string;
      expires_in?: number;
      repositories?: string[];
      possibly_more?: boolean;
    }
  | { ok: false; authorization_urls: string[] };
export type PrivateChange =
  | { action: "replace"; value: string; name?: string }
  | { action: "clear" };
export type SaveRequest = {
  revision: number;
  schema_revision: string;
  auth?: string;
  values: Record<string, SavedValue>;
  /** Section secret and file fields. An omitted field keeps its stored value. */
  private?: Record<string, PrivateChange>;
  /** Replace the API key of the chosen auth choice. Omit to keep it. */
  credentials?: { action: "replace"; fields: Record<string, string> };
  /** Or save the credentials of a passed test. */
  candidate?: string;
};
export type ConnectRequest = { revision: number; schema_revision: string; auth: string };
/** A same-origin path that starts the OAuth redirect or App installation. */
export type ConnectResponse = { location: string };

export function appPath(
  id: string,
  action: "verify-issuer" | "options" | "test" | "save" | "connect" | "disconnect",
) {
  return "apps/setup/" + id + "/" + action;
}

/** What the renderer needs from saved settings, or undefined before the first save. */
export type Connection = {
  revision: number;
  auth?: string;
  values: Record<string, SavedValue>;
  /** Credential and secret/file field names that have a stored value. */
  stored: string[];
  needs_review: boolean;
};

export function connectionOf(state: AppState): Connection | undefined {
  const saved = state.settings;
  if (state.connected === false || (!saved.revision && !state.connected)) return undefined;
  const stored = Object.keys(saved.stored).filter((id) => saved.stored[id]);
  for (const choice of state.setup.auth ?? [])
    if (saved.credentials[choice.id]) stored.push(...choice.fields.map((f) => f.name));
  return {
    revision: saved.revision,
    auth: saved.auth ?? undefined,
    values: saved.values,
    stored,
    needs_review: state.needs_review || !!state.problem,
  };
}

// ---------------------------------------------------------------------------
// Fail closed on anything this renderer does not understand.

const KINDS = new Set(["text", "number", "secret", "file", "boolean", "select", "dynamicSelect"]);
const AUTH_KINDS = new Set(["oauth2", "githubApp", "apiKey"]);
const ACTIONS = new Set(["connect", "test", "rotate", "disconnect"]);
const HOST_SOURCES = new Set(["slack_channels"]);
export const CATEGORY_LABELS: Record<string, string> = {
  agents: "Agents",
  code: "Code",
  issues: "Issues",
  observability: "Observability",
  other: "Other",
};

/** Returns why an entry cannot be rendered, or undefined when it is supported. */
export function unsupported(entry: PluginEntry): string | undefined {
  if (!PLUGIN_ID.test(entry.id)) return "invalid plugin id";
  for (const choice of entry.auth ?? [])
    if (!AUTH_KINDS.has(choice.kind)) return "auth kind " + choice.kind;
  for (const action of entry.actions ?? [])
    if (!ACTIONS.has(action.id)) return "action " + action.id;
  const ids = new Set(allFields(entry).map((f) => f.id));
  for (const field of allFields(entry)) {
    if (!KINDS.has(field.kind)) return "field kind " + field.kind;
    const when = field.visible_when as Record<string, unknown> | undefined;
    if (when) {
      const keys = Object.keys(when).sort().join(",");
      if (keys !== "auth" && keys !== "equals,field" && keys !== "field,one_of")
        return "condition on " + field.id;
      if (typeof when.field === "string" && !ids.has(when.field)) return "condition on " + field.id;
    }
    if (field.kind === "dynamicSelect") {
      if (field.host ? !HOST_SOURCES.has(field.source) : !source(entry, field.source))
        return "source " + field.source;
      if (Object.values(field.inputs).some((input) => !ids.has(input)))
        return "inputs of " + field.id;
    }
  }
  return undefined;
}

export function allFields(entry: PluginEntry): SetupField[] {
  return (entry.sections ?? []).flatMap((s) => s.fields);
}
export function source(entry: PluginEntry, id: string) {
  return entry.sources.find((s) => s.id === id);
}
/** This connection receives workspace events and does not grant channel tools. */
export function notificationOnly(entry?: PluginEntry): boolean {
  return !!entry?.notification_setup && entry.notification_setup.origin_operation === undefined;
}

export function action(entry: PluginEntry, id: ActionId) {
  return entry.actions.find((a) => a.id === id);
}

// ---------------------------------------------------------------------------
// Form state. Numbers are edited as text and converted when saved.

export type Draft = Record<string, string | boolean | string[]>;

export function initialValues(entry: PluginEntry, saved?: Connection): Draft {
  const values: Draft = {};
  for (const field of allFields(entry)) {
    const value = saved?.values[field.id];
    if (field.kind === "secret" || field.kind === "file") continue;
    if (value !== undefined) {
      values[field.id] = typeof value === "number" ? String(value) : value;
      continue;
    }
    if (saved) continue;
    if (field.kind === "boolean") values[field.id] = field.default;
    else if (field.kind === "number" && field.default !== undefined)
      values[field.id] = String(field.default);
    else if (field.kind === "text" && field.default !== undefined) values[field.id] = field.default;
    else if (field.kind === "select" && field.default !== undefined)
      values[field.id] = field.multiple ? [field.default] : field.default;
  }
  return values;
}

export function visible(field: SetupField, values: Draft, auth: string | undefined) {
  const when = field.visible_when;
  if (!when) return true;
  if ("auth" in when) return auth !== undefined && when.auth.includes(auth);
  const value = values[when.field];
  if ("equals" in when) {
    if (typeof when.equals === "boolean") return (value ?? false) === when.equals;
    return Array.isArray(value) ? value.includes(String(when.equals)) : value === when.equals;
  }
  return when.one_of.some((option) =>
    Array.isArray(value) ? value.includes(String(option)) : value === String(option),
  );
}

/** Field ids whose dynamic options depend, directly or not, on `changed`. */
export function dependents(entry: PluginEntry, changed: string): string[] {
  const out: string[] = [];
  const queue = [changed];
  while (queue.length) {
    const id = queue.shift()!;
    for (const field of allFields(entry))
      if (
        field.kind === "dynamicSelect" &&
        Object.values(field.inputs).includes(id) &&
        !out.includes(field.id)
      ) {
        out.push(field.id);
        queue.push(field.id);
      }
  }
  return out;
}

export function empty(value: Draft[string] | undefined) {
  return (
    value === undefined || (Array.isArray(value) ? !value.length : value === "" || value === false)
  );
}

export function bytes(value: string | File) {
  return typeof value === "string" ? new TextEncoder().encode(value).length : value.size;
}

export function fullMatch(pattern: string, value: string) {
  try {
    return new RegExp("^(?:" + pattern + ")$").test(value);
  } catch {
    return false;
  }
}

export type Pending = {
  /** Section secret and file fields entered in this view. */
  secrets: Record<string, string | File>;
  cleared: string[];
  /** Credential fields entered in this view, when credentials are being replaced. */
  credentials?: Record<string, string | File>;
};

/** Mirrors the host's checks so mistakes show inline. The host validates again. */
export function validate(
  entry: PluginEntry,
  auth: AuthChoice | undefined,
  values: Draft,
  pending: Pending,
  stored: string[],
): Record<string, string> {
  const errors: Record<string, string> = {};
  if (pending.credentials && auth)
    for (const input of auth.fields) {
      const value = pending.credentials[input.name];
      if (value === undefined || (typeof value === "string" ? !value.trim() : !value.size))
        errors[input.name] = input.label + " is required.";
      else if (bytes(value) > input.max_bytes)
        errors[input.name] = input.label + " must be at most " + input.max_bytes + " bytes.";
      else if (
        input.kind === "file" &&
        input.accept &&
        typeof value !== "string" &&
        !value.name.toLowerCase().endsWith(input.accept)
      )
        errors[input.name] = input.label + " must be a " + input.accept + " file.";
    }
  for (const field of allFields(entry)) {
    if (!visible(field, values, auth?.id)) continue;
    const error = check(field, values[field.id], pending, stored);
    if (error) errors[field.id] = error;
  }
  return errors;
}

function check(
  field: SetupField,
  value: Draft[string] | undefined,
  pending: Pending,
  stored: string[],
): string | undefined {
  const label = field.label;
  if (field.kind === "secret" || field.kind === "file") {
    const next = pending.secrets[field.id];
    if (next === undefined) {
      const kept = stored.includes(field.id) && !pending.cleared.includes(field.id);
      return field.required && !kept ? label + " is required." : undefined;
    }
    if (bytes(next) > field.max_bytes)
      return label + " must be at most " + field.max_bytes + " bytes.";
    if (
      field.kind === "file" &&
      typeof next !== "string" &&
      !field.accept.some((ext) => next.name.toLowerCase().endsWith(ext))
    )
      return label + " must be a " + field.accept.join(" or ") + " file.";
    return undefined;
  }
  if (field.kind === "boolean") return undefined;
  if (empty(value)) return field.required ? label + " is required." : undefined;
  if (field.kind === "text" && typeof value === "string") {
    const length = [...value].length;
    if (length < field.min_length)
      return label + " must be at least " + field.min_length + " characters.";
    if (length > field.max_length)
      return label + " must be at most " + field.max_length + " characters.";
    if (field.pattern && !fullMatch(field.pattern, value))
      return label + " is not in the expected format.";
  }
  if (field.kind === "number" && typeof value === "string") {
    const n = Number(value);
    if (!Number.isFinite(n) || (field.integer && !Number.isInteger(n)))
      return label + " must be a" + (field.integer ? " whole" : "") + " number.";
    if (n < field.min || n > field.max)
      return label + " must be between " + field.min + " and " + field.max + ".";
  }
  if (field.kind === "select") {
    const chosen = Array.isArray(value) ? value : [String(value)];
    if (chosen.some((v) => !field.choices.some((c) => c.value === v)))
      return "Choose a listed " + label.toLowerCase() + ".";
  }
  return undefined;
}

/** The saved values of visible, non-secret fields, typed as the manifest declares. */
export function serialize(entry: PluginEntry, values: Draft, auth: string | undefined) {
  const out: Record<string, SavedValue> = {};
  for (const field of allFields(entry)) {
    if (field.kind === "secret" || field.kind === "file" || !visible(field, values, auth)) continue;
    const value = values[field.id];
    if (field.kind === "boolean") out[field.id] = value === true;
    else if (empty(value)) continue;
    else if (field.kind === "number") out[field.id] = Number(value);
    else out[field.id] = value as string | string[];
  }
  return out;
}

export async function encode(value: string | File) {
  if (typeof value === "string") return value;
  const data = new Uint8Array(await value.arrayBuffer());
  let binary = "";
  for (const byte of data) binary += String.fromCharCode(byte);
  return btoa(binary);
}

/** Only a same-origin absolute path may come back from a connect action. */
export function safeLocation(location: unknown): string | undefined {
  if (typeof location !== "string" || !/^\/(?![/\\])/.test(location)) return undefined;
  const url = new URL(location, window.location.origin);
  return url.origin === window.location.origin ? url.pathname + url.search : undefined;
}
