// Cloud agent planners. A plugin shapes the launch body and projects the
// provider's responses. The Rust host owns the endpoint, the API key, the
// requester-only confirmation, idempotency, persistence and every recheck.
// Plugins never see the key, never choose a URL and cannot launch anything.
import { definePlugin, type Invocation, type Plugin } from "./index.js";

/** Normalized task states. The host rejects any other value. */
export const STATUSES = Object.freeze([
  "queued",
  "running",
  // The provider waits for input or an approval. Hoot never answers it.
  "waiting",
  "completed",
  "failed",
  "cancelled",
] as const);
export type TaskStatus = (typeof STATUSES)[number];

export const AGENT_LIMITS = Object.freeze({
  prompt: 4000,
  body: 16 * 1024,
  summary: 1500,
  link: 512,
});

/** What the person confirmed. `target` is the connection's configured target. */
export interface LaunchArgs {
  prompt: string;
  target: string;
  /**
   * Hoot's ID for this approval, a lowercase UUID. It stays the same for every
   * delivery of the approval and is also sent as `Idempotency-Key`. Use it as
   * a client-chosen task or agent ID where the provider supports one.
   */
  request_id: string;
}

export interface Projection {
  status: TaskStatus;
  /** Plain text for the thread. The host bounds and sanitizes it again. */
  summary?: string;
  /** A provider web link. The host keeps it only under its reviewed origin. */
  link?: string;
}

/** Remote IDs keyed by the placeholder names of the contract's status paths. */
export type RemoteIds = Record<string, string>;

export interface Launched extends Projection {
  /**
   * Every ID the status paths need, such as `{ agent: "a1", run: "r1" }`.
   * Each value is letters, digits, `_` and `-`, up to 128 characters. The
   * host checks that the keys are exactly the contract's placeholders.
   */
  ids: RemoteIds;
}

export interface AgentHandlers {
  start: {
    /** Build the JSON body. It must carry the exact prompt and target as string values. */
    plan: (args: LaunchArgs) => Record<string, unknown>;
    /** Reduce the start response. */
    project: (data: any, args: LaunchArgs) => Launched;
  };
  status: {
    /**
     * Reduce the status reads, one response per declared status path in
     * order, such as a run and then its recent items.
     */
    project: (responses: any[], args: { ids: RemoteIds }) => Projection;
  };
}

export type AgentOperation = "start" | "status";
const TASK_ID = /^[A-Za-z0-9_-]{1,128}$/;
const ID_NAME = /^[a-z][a-z0-9_]{0,31}$/;
const REQUEST_ID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
/** At most this many status reads and remote IDs per task. */
export const MAX_STATUS_READS = 3;
export const MAX_IDS = 4;

function remoteIds(value: unknown): value is RemoteIds {
  if (!plain(value)) return false;
  const entries = Object.entries(value);
  return (
    entries.length >= 1 &&
    entries.length <= MAX_IDS &&
    entries.every(([k, v]) => ID_NAME.test(k) && typeof v === "string" && TASK_ID.test(v))
  );
}

function plain(value: unknown): value is Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return false;
  const proto = Object.getPrototypeOf(value);
  return proto === Object.prototype || proto === null;
}

function json(value: unknown): boolean {
  if (value === null || typeof value === "string" || typeof value === "boolean") return true;
  if (typeof value === "number") return Number.isFinite(value);
  if (Array.isArray(value)) return value.every(json);
  return plain(value) && Object.values(value).every(json);
}

function carries(value: unknown, text: string): boolean {
  if (value === text) return true;
  if (Array.isArray(value)) return value.some((v) => carries(v, text));
  return plain(value) && Object.values(value).some((v) => carries(v, text));
}

function text(value: unknown, max: number): value is string {
  return typeof value === "string" && !!value.trim() && value.length <= max;
}

function projection(value: unknown): Projection {
  if (!plain(value) || !STATUSES.includes(value.status as TaskStatus))
    throw new Error("Invalid agent result");
  if (value.summary !== undefined && !text(value.summary, AGENT_LIMITS.summary))
    throw new Error("Invalid agent result");
  if (
    value.link !== undefined &&
    (!text(value.link, AGENT_LIMITS.link) || !value.link.startsWith("https://"))
  )
    throw new Error("Invalid agent result");
  return value as unknown as Projection;
}

function launchArgs(args: Invocation["args"]): LaunchArgs {
  if (
    !plain(args) ||
    !text(args.prompt, AGENT_LIMITS.prompt) ||
    !text(args.target, 256) ||
    typeof args.request_id !== "string" ||
    !REQUEST_ID.test(args.request_id) ||
    Object.keys(args).length !== 3
  )
    throw new Error("Invalid agent step");
  return { prompt: args.prompt, target: args.target, request_id: args.request_id };
}

/**
 * Declare a cloud agent planner with exactly two operations:
 * `start` plans one launch body and projects the response, and `status`
 * projects the declared status reads. Each step returns `{ launch }` or `{ done }`.
 */
export function defineAgentPlugin(id: string, handlers: AgentHandlers): Plugin<AgentOperation> {
  if (
    !plain(handlers) ||
    !plain(handlers.start) ||
    !plain(handlers.status) ||
    typeof handlers.start.plan !== "function" ||
    typeof handlers.start.project !== "function" ||
    typeof handlers.status.project !== "function"
  )
    throw new Error("Invalid plugin registration");
  return definePlugin({
    id,
    operations: ["start", "status"] as const,
    run({ operation, args, results }) {
      if (!Array.isArray(results) || results.length > MAX_STATUS_READS)
        throw new Error("Invalid agent step");
      if (operation === "start") {
        const input = launchArgs(args);
        if (!results.length) {
          const body = handlers.start.plan(input);
          if (
            !plain(body) ||
            !json(body) ||
            JSON.stringify(body).length > AGENT_LIMITS.body ||
            !carries(body, input.prompt) ||
            !carries(body, input.target)
          )
            throw new Error("Invalid launch body");
          return { launch: { body } };
        }
        if (results.length !== 1) throw new Error("Invalid agent step");
        const data = handlers.start.project(results[0], input);
        projection(data);
        if (!remoteIds(data.ids)) throw new Error("Invalid agent result");
        return { done: { data, link: "" } };
      }
      if (operation === "status") {
        if (
          !plain(args) ||
          !remoteIds(args.ids) ||
          Object.keys(args).length !== 1 ||
          results.length < 1
        )
          throw new Error("Invalid agent step");
        const data = projection(handlers.status.project([...results], { ids: { ...args.ids } }));
        return { done: { data: { ...data }, link: "" } };
      }
      throw new Error("Unknown agent operation");
    },
  });
}

// ---------------------------------------------------------------------------
// The reviewed contract of a cloud agent plugin, in `plugins/<id>/agent.ts`.
// Configuration (the API key, the Slack channel, the target and an optional
// expiry) stays in the plugin's shared `defineSetup` entry. The contract only
// names which setup fields the host binds and fixes the provider's endpoints.

/** Host-checked target formats. Each run uses the connection's one target. */
export const TARGET_FORMATS = Object.freeze(["repository", "slug"] as const);
export type TargetFormat = (typeof TARGET_FORMATS)[number];

/** Setup entry, as `defineSetup` returns it. */
interface SetupLike {
  readonly id: string;
  readonly entry: Readonly<Record<string, any>>;
}

export interface AgentOptions {
  /** The `defineAgentPlugin` planner. */
  plugin: Plugin<AgentOperation>;
  /** The plugin's `defineSetup` entry with one `auth.apiKey` choice. */
  setup: SetupLike;
  /** Provider name shown in confirmations and replies. */
  name: string;
  /** HTTPS API origin without a path, such as `https://api.example.com`. */
  api: string;
  /** Fixed launch path, such as `/v1/tasks`. One POST per confirmation. */
  start: string;
  /**
   * One to three fixed GET paths read in order for a status update, such as
   * `["/v1/agents/{agent}/runs/{run}"]` or a session and then its items.
   * Each `{name}` placeholder fills one whole path segment with the remote
   * ID of that name from the start projection. The first placeholder of the
   * first path is the task ID people see.
   */
  status: readonly string[];
  /**
   * Fixed, non-secret request headers sent with every launch and status
   * read, such as an API version. At most four. The host adds the key,
   * `Content-Type` and `Idempotency-Key` itself and refuses names that could
   * carry credentials or change routing.
   */
  headers?: Readonly<Record<string, string>>;
  /** HTTPS prefix that every provider link shown in Slack must start with. */
  web: string;
  /** What a launch can change, shown in the confirmation. */
  sideEffects: string;
  /** Setup field ids the host binds to each connection. */
  fields: {
    /** A required `field.slackChannel`: the one channel that may run tasks. */
    channel: string;
    /** A required single-value text or dynamic select field. */
    target: string;
    /** Optional text field holding the key's expiry date as YYYY-MM-DD. */
    expires?: string;
  };
  /** How the host checks the target value: `owner/name` or one slug. */
  targetFormat: TargetFormat;
}

export interface AgentContract {
  readonly id: string;
  readonly name: string;
  readonly api: string;
  readonly start: string;
  readonly status: readonly string[];
  readonly headers: Readonly<Record<string, string>>;
  readonly web: string;
  readonly side_effects: string;
  readonly target_format: TargetFormat;
  /** The `auth.apiKey` form id holding the key. */
  readonly auth: string;
  readonly fields: { readonly channel: string; readonly target: string; readonly expires?: string };
}

const PATH = /^\/[A-Za-z0-9._~/-]{0,127}$/;
const SEGMENT = /^[A-Za-z0-9._~-]{1,64}$/;
const HEADER = /^[A-Za-z][A-Za-z0-9-]{0,63}$/;
const HEADER_VALUE = /^[\x21-\x7e](?:[\x20-\x7e]{0,126}[\x21-\x7e])?$/;
/** Header names the host owns or that could carry credentials or reroute a request. */
const RESERVED_HEADER =
  /^(?:host|content-.*|transfer-encoding|connection|keep-alive|te|trailer|upgrade|expect|idempotency-key|forwarded|via|origin|referer|cookie|set-cookie|accept-encoding|x-forwarded-.*|x-real-ip|proxy-.*|sec-.*|x-http-method.*)$|auth|key|token|secret|session|cookie|signature|password/;

function invalid(): never {
  throw new Error("Invalid agent contract");
}

function prose(value: unknown, max: number): string {
  if (typeof value !== "string" || !value.trim() || value.length > max || /\p{Cc}/u.test(value))
    invalid();
  return value;
}

function origin(raw: unknown): string {
  if (typeof raw !== "string") invalid();
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    invalid();
  }
  if (url.protocol !== "https:" || url.origin !== raw) invalid();
  return raw;
}

function path(raw: unknown): string {
  if (typeof raw !== "string" || !PATH.test(raw) || raw.includes("..") || raw.endsWith("/"))
    invalid();
  return raw;
}

/** Placeholder names of one status path, or a thrown error. */
function template(raw: unknown): string[] {
  if (typeof raw !== "string" || raw.length > 160 || !raw.startsWith("/")) invalid();
  const names: string[] = [];
  for (const segment of raw.slice(1).split("/")) {
    const name = /^\{([a-z][a-z0-9_]{0,31})\}$/.exec(segment)?.[1];
    if (name) {
      if (names.includes(name)) invalid();
      names.push(name);
    } else if (!SEGMENT.test(segment) || segment === "." || segment === "..") invalid();
  }
  if (!names.length) invalid();
  return names;
}

function statusPaths(raw: unknown): string[] {
  if (!Array.isArray(raw) || raw.length < 1 || raw.length > MAX_STATUS_READS) invalid();
  const all = new Set<string>();
  for (const path of raw) for (const name of template(path)) all.add(name);
  if (all.size > MAX_IDS || new Set(raw).size !== raw.length) invalid();
  return [...raw];
}

function headers(raw: unknown): Record<string, string> {
  if (raw === undefined) return {};
  if (!plain(raw)) invalid();
  const entries = Object.entries(raw);
  if (entries.length > 4) invalid();
  const seen = new Set<string>();
  const out: [string, string][] = [];
  for (const [name, value] of entries) {
    const lower = name.toLowerCase();
    if (!HEADER.test(name) || RESERVED_HEADER.test(lower) || seen.has(lower)) invalid();
    if (typeof value !== "string" || !HEADER_VALUE.test(value)) invalid();
    seen.add(lower);
    out.push([name, value]);
  }
  return Object.fromEntries(out.sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)));
}

function setupField(entry: Readonly<Record<string, any>>, id: unknown) {
  if (typeof id !== "string") invalid();
  for (const section of entry.sections ?? [])
    for (const f of section.fields ?? []) if (f.id === id) return f;
  invalid();
}

/**
 * Declare the reviewed endpoints of a cloud agent plugin and bind its setup
 * fields. The host rechecks everything here and refuses unknown keys.
 */
export function defineAgent(options: AgentOptions): AgentContract {
  if (!plain(options)) invalid();
  const allowed = [
    "plugin",
    "setup",
    "name",
    "api",
    "start",
    "status",
    "headers",
    "web",
    "sideEffects",
    "fields",
    "targetFormat",
  ];
  if (Object.keys(options).some((k) => !allowed.includes(k))) invalid();
  const { plugin, setup, fields } = options;
  if (
    !plugin ||
    typeof plugin.id !== "string" ||
    JSON.stringify(plugin.operations) !== JSON.stringify(["start", "status"])
  )
    invalid();
  if (!setup || setup.id !== plugin.id || !plain(fields)) invalid();
  if (Object.keys(fields).some((k) => !["channel", "target", "expires"].includes(k))) invalid();
  const entry = setup.entry;
  // Exactly one auth choice, a write-only API key. OAuth and App installs
  // belong to read plugins and are never sent to an agent endpoint.
  if (!Array.isArray(entry.auth) || entry.auth.length !== 1 || entry.auth[0].kind !== "apiKey")
    invalid();
  const always = (f: any) => f.required === true && f.visible_when === undefined;
  const channel = setupField(entry, fields.channel);
  if (
    channel.kind !== "dynamicSelect" ||
    channel.source !== "slack_channels" ||
    channel.host !== true ||
    channel.multiple ||
    !always(channel)
  )
    invalid();
  const target = setupField(entry, fields.target);
  if (
    !always(target) ||
    !(target.kind === "text" || (target.kind === "dynamicSelect" && !target.multiple))
  )
    invalid();
  if (target.kind === "text" && target.multiline) invalid();
  if (fields.expires !== undefined) {
    const expires = setupField(entry, fields.expires);
    if (expires.kind !== "text" || expires.visible_when !== undefined || expires.multiline)
      invalid();
  }
  if (new Set([fields.channel, fields.target, fields.expires]).size !== 3) invalid();
  if (!TARGET_FORMATS.includes(options.targetFormat)) invalid();
  const web = options.web;
  if (typeof web !== "string" || web.length > 256) invalid();
  let webOrigin: string;
  try {
    webOrigin = new URL(web).origin;
  } catch {
    invalid();
  }
  if (!web.startsWith(origin(webOrigin) + "/")) invalid();
  return Object.freeze({
    id: plugin.id,
    name: prose(options.name, 48),
    api: origin(options.api),
    start: path(options.start),
    status: Object.freeze(statusPaths(options.status)),
    headers: Object.freeze(headers(options.headers)),
    web,
    side_effects: prose(options.sideEffects, 300),
    target_format: options.targetFormat,
    auth: String(entry.auth[0].id),
    fields: Object.freeze({
      channel: fields.channel,
      target: fields.target,
      ...(fields.expires === undefined ? {} : { expires: fields.expires }),
    }),
  });
}

/** Deterministic `agents.json` for the Rust host, sorted by plugin id. */
export function agentManifest(contracts: readonly AgentContract[]): string {
  const sorted = [...contracts].sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  if (new Set(sorted.map((c) => c.id)).size !== sorted.length)
    throw new Error("Duplicate agent contract");
  return JSON.stringify({ version: 1, agents: sorted }, null, 2) + "\n";
}
