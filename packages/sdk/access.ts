// Build-time network and credential declarations (access manifest v1).
//
// A plugin declares which HTTPS origins it talks to, the exact operations it
// may perform there, and where the host places its credential. The Rust host
// accepts a declaration only when an independently reviewed approval covers
// it, so editing this file can never widen a plugin's access. Plugin code in
// QuickJS never sees keys, tokens or URLs: it names an operation and supplies
// validated parameters, and the host performs the request.
import { mcp } from "./mcp.js";
import {
  oauthFields,
  validateRegistration,
  type OAuthClient,
  type CredentialField,
} from "./auth.js";

export const ACCESS_VERSION = 1;
export const DESTINATION_ORIGIN = "https://plugin-destination.invalid";

const NAME = /^[a-z][a-z0-9_]{0,47}$/;
const OPERATION = /^[A-Za-z][A-Za-z0-9_]{0,47}$/;
const HEADER = /^[A-Za-z][A-Za-z0-9-]{0,63}$/;
const PLACEHOLDER = /\{([a-z][a-z0-9_]{0,47})\}/g;
// Headers the host owns. A credential can never be placed into them.
const RESERVED = new Set([
  "host",
  "content-length",
  "content-type",
  "transfer-encoding",
  "connection",
  "cookie",
  "proxy-authorization",
  "user-agent",
  "accept-encoding",
  "accept",
  "mcp-protocol-version",
  "mcp-method",
  "mcp-name",
  "mcp-session-id",
]);
/** Largest response the host hands to a plugin, and largest request body. */
export const MAX_RESPONSE = 1024 * 1024;
export const MAX_BODY = 64 * 1024;
export const MAX_TIMEOUT_MS = 30_000;

export type Access = "read" | "write";

/** Fixed authorization scheme prefixes a reviewed credential placement may use. */
export const CREDENTIAL_PREFIXES = ["", "Bearer ", "Token ", "Basic "] as const;
export type CredentialPrefix = (typeof CREDENTIAL_PREFIXES)[number];

function validPrefix(value: unknown): value is Exclude<CredentialPrefix, ""> {
  return (
    typeof value === "string" &&
    value !== "" &&
    (CREDENTIAL_PREFIXES as readonly string[]).includes(value)
  );
}

export interface TextReadOptions {
  /** Exact hosts or `*.suffix` hosts allowed for one follow-up redirect. */
  redirect_hosts: string[];
  /** Bytes of the text tail to keep, 1 to 65,536. */
  tail_bytes: number;
}

export interface OperationOptions {
  /** Select the SDK protocol or a host-managed Streamable HTTP session. */
  mcp?: typeof mcp.version | "auto";
  /** Bind tools/call to one reviewed remote tool. Unbound reads only list tools. */
  mcpTool?: string;
  /** Override the credential header prefix for this operation only. */
  credentialPrefix?: Exclude<CredentialPrefix, "">;
  /** Exact regional destinations selected by the approved site grant. */
  regions?: Record<string, { origin: string; link: string }>;
  /** Allow the bare plugin name to select this no-argument read in text-only mode. */
  defaultRead?: boolean;
  /** Supply a host snapshot of Unix seconds in args.now throughout a read. */
  clock?: boolean;
  /** Query parameter names the plan may set. Values are scalars. */
  query?: string[];
  /** Bind each route placeholder to the same-named ID in the tool input. */
  argumentPath?: boolean;
  /** Largest accepted response in bytes. Defaults to 256 KiB. */
  maxBytes?: number;
  /** Whole-request deadline. Defaults to 12 seconds. */
  timeoutMs?: number;
  /** Read a plain-text tail, optionally following one redirect to a listed host. */
  text?: TextReadOptions;
}

function fail(message: string): never {
  throw new Error(`Invalid access declaration: ${message}`);
}

function object(value: unknown): value is Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return false;
  const proto = Object.getPrototypeOf(value);
  return proto === Object.prototype || proto === null;
}

function checkExchangeExtra(base: Record<string, unknown>, extra: Record<string, unknown>) {
  for (const [key, value] of Object.entries(extra)) {
    if (!Object.hasOwn(base, key)) continue;
    const current = base[key];
    if (object(current) && object(value)) checkExchangeExtra(current, value);
    else fail(`exchange extra changes ${key}`);
  }
}

function origin(raw: string) {
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    fail(`origin ${raw}`);
  }
  if (url.protocol !== "https:" || url.origin !== raw || url.username || url.password)
    fail(`origin ${raw} must be https://host[:port] without a path`);
  return raw;
}

function route(raw: string) {
  if (
    typeof raw !== "string" ||
    !raw.startsWith("/") ||
    raw.length > 256 ||
    raw.includes("//") ||
    raw.split("/").some((part) => part === "." || part === "..") ||
    !/^[A-Za-z0-9/_.~{}-]+$/.test(raw)
  )
    fail(`route ${raw}`);
  const names = [...raw.matchAll(PLACEHOLDER)].map((m) => m[1]);
  // Each placeholder must fill a whole path segment, never part of the origin.
  const segments = raw.split("/").filter((s) => s.includes("{") || s.includes("}"));
  if (
    segments.some((s) => !/^\{[a-z][a-z0-9_]{0,47}\}$/.test(s)) ||
    new Set(names).size !== names.length
  )
    fail(`route ${raw} placeholders must be whole segments`);
  return raw;
}

function limits({ query = [], maxBytes = 256 * 1024, timeoutMs = 12_000 }: OperationOptions) {
  if (
    !Array.isArray(query) ||
    query.some((q) => typeof q !== "string" || !NAME.test(q)) ||
    new Set(query).size !== query.length ||
    !Number.isSafeInteger(maxBytes) ||
    maxBytes < 1 ||
    maxBytes > MAX_RESPONSE ||
    !Number.isSafeInteger(timeoutMs) ||
    timeoutMs < 100 ||
    timeoutMs > MAX_TIMEOUT_MS
  )
    fail("operation options");
  return { query: [...query], max_bytes: maxBytes, timeout_ms: timeoutMs };
}

const HOST_LABEL = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;

function redirectHost(raw: unknown) {
  if (typeof raw !== "string" || !raw || raw.length > 253) return false;
  const wildcard = raw.startsWith("*.");
  const host = wildcard ? raw.slice(2) : raw;
  if (!host || host.includes("*") || host.length > 253) return false;
  const labels = host.split(".");
  if (wildcard && labels.length < 2) return false;
  if (!labels.every((label) => HOST_LABEL.test(label))) return false;
  return !/^\d+(?:\.\d+){3}$/.test(host);
}

function textOptions(method: Method, access: Access, options: OperationOptions) {
  if (options.text === undefined) return {};
  if (method !== "GET" || access !== "read") fail("text requires a GET read operation");
  const text = options.text as unknown;
  if (
    !object(text) ||
    Object.keys(text).some((key) => key !== "redirect_hosts" && key !== "tail_bytes") ||
    !Object.hasOwn(text, "redirect_hosts") ||
    !Object.hasOwn(text, "tail_bytes")
  )
    fail("text options");
  const hosts = text.redirect_hosts;
  if (!Array.isArray(hosts) || hosts.length < 1 || hosts.length > 4 || !hosts.every(redirectHost))
    fail("text redirect hosts");
  const tail = text.tail_bytes;
  if (!Number.isSafeInteger(tail) || (tail as number) < 1 || (tail as number) > 65_536)
    fail("text tail size");
  return { text: { redirect_hosts: [...hosts], tail_bytes: tail as number } };
}

type Method = "GET" | "POST" | "PUT" | "PATCH" | "DELETE";

function rest(
  method: Method,
  access: Access,
  base: string,
  path: string,
  options: OperationOptions,
) {
  if (
    options.mcpTool !== undefined &&
    (!options.mcp || !/^[a-zA-Z0-9_.-]{1,128}$/.test(options.mcpTool))
  )
    fail("Invalid MCP tool");
  if (options.credentialPrefix !== undefined && !validPrefix(options.credentialPrefix))
    fail("Invalid credential prefix");
  if (
    options.mcp !== undefined &&
    ((options.mcp !== mcp.version && options.mcp !== "auto") || method !== "POST")
  )
    fail("MCP requires a supported version and POST");
  return {
    access,
    method,
    ...(options.argumentPath && { argument_path: true }),
    ...(options.mcpTool && { mcp_tool: options.mcpTool }),
    ...(options.mcp && { mcp: options.mcp }),
    ...(options.credentialPrefix && { credential_prefix: options.credentialPrefix }),
    origin: origin(base),
    route: route(path),
    body: method !== "GET" && method !== "DELETE",
    graphql: null as string | null,
    ...(options.regions && { regions: options.regions }),
    ...(options.clock && { clock: true }),
    ...(options.defaultRead && { default_read: true }),
    ...textOptions(method, access, options),
    ...limits(options),
  };
}

/** Classify a fixed GraphQL document. Reads hold one query and no mutation. */
function document(raw: string): Access {
  if (
    typeof raw !== "string" ||
    !raw.trim() ||
    raw.length > 8192 ||
    /\p{Cc}/u.test(raw.replace(/[\n\t]/g, ""))
  )
    fail("GraphQL document");
  const text = raw.trim();
  const words: string[] = text.match(/\b(query|mutation|subscription)\b/g) ?? [];
  if (words.includes("subscription") || words.length !== 1)
    fail("GraphQL document must hold one query or mutation");
  if (text.startsWith("query")) return "read";
  if (text.startsWith("mutation")) return "write";
  return fail("GraphQL document must start with query or mutation");
}

/**
 * Operation builders. `get` and `del` take no body. `post` and the other
 * body methods state whether they read or write: a read-only search API that
 * only accepts POST is declared `http.post("read", ...)`. GraphQL operations
 * carry a fixed, reviewed document; plans only supply variables.
 */
export const http = {
  /** Hoot negotiates the latest or previous MCP revision at the approved endpoint. */
  mcp: (
    access: Access,
    base: string,
    path: string,
    options: Omit<OperationOptions, "mcp"> & {
      /** Only for bundled workflows with a host-owned reader/writer pair. */
      steps?: Record<string, number[]>;
      lookup?: { tool: string; argument: string };
    } = {},
  ) => ({
    ...rest("POST", access, base, path, { ...options, mcp: "auto" }),
    ...(options.steps && { steps: options.steps }),
    ...(options.lookup && { lookup: options.lookup }),
  }),
  get: (base: string, path: string, options: OperationOptions = {}) =>
    rest("GET", "read", base, path, options),
  post: (access: Access, base: string, path: string, options: OperationOptions = {}) =>
    rest("POST", access, base, path, options),
  put: (base: string, path: string, options: OperationOptions = {}) =>
    rest("PUT", "write", base, path, options),
  patch: (base: string, path: string, options: OperationOptions = {}) =>
    rest("PATCH", "write", base, path, options),
  del: (base: string, path: string, options: OperationOptions = {}) =>
    rest("DELETE", "write", base, path, options),
  graphql: (
    base: string,
    path: string,
    query: string,
    options: Omit<OperationOptions, "query"> & {
      /** Planner operations and zero-based request positions allowed to use this document. */
      steps?: Record<string, number[]>;
      /** Boolean receipt field on the named mutation result. */
      successField?: string;
      /** Standalone read through an existing connection. */
      lookup?: { tool: string; argument: string };
    } = {},
  ) => ({
    ...rest("POST", document(query), base, path, { ...options, query: [] }),
    graphql: query.trim(),
    ...(options.lookup ? { lookup: options.lookup } : {}),
    ...(options.steps ? { steps: options.steps } : {}),
    ...(options.successField ? { success_field: options.successField } : {}),
  }),
};

export type Operation = ReturnType<typeof rest>;

function field(spec: CredentialField): CredentialField {
  if (
    !NAME.test(spec.name) ||
    typeof spec.label !== "string" ||
    !spec.label.trim() ||
    spec.label.length > 80 ||
    !Number.isSafeInteger(spec.max_bytes) ||
    spec.max_bytes < 1 ||
    spec.max_bytes > 8192 ||
    !["text", "secret", "file"].includes(spec.kind)
  )
    fail(`field ${spec.name}`);
  return { ...spec };
}

export interface HeaderPlacement {
  /** Header name, for example `DD-API-KEY` or `Authorization`. */
  name: string;
  /** Credential field whose value fills the header. */
  field: string;
  /** Optional fixed prefix such as `Bearer ` or `Token `. */
  prefix?: CredentialPrefix;
}

function placement(headers: HeaderPlacement[], fields: CredentialField[]) {
  if (!Array.isArray(headers) || !headers.length || headers.length > 4) fail("credential headers");
  const names = headers.map((h) => h.name.toLowerCase());
  if (new Set(names).size !== names.length) fail("duplicate credential header");
  return headers.map(({ name, field: source, prefix = "" }) => {
    const target = fields.find((f) => f.name === source);
    if (
      !HEADER.test(name) ||
      RESERVED.has(name.toLowerCase()) ||
      !target ||
      target.kind === "file" ||
      !CREDENTIAL_PREFIXES.includes(prefix)
    )
      fail(`credential header ${name}`);
    return { name, field: source, prefix };
  });
}

function endpoint(raw: string) {
  const url = new URL(raw);
  if (
    url.protocol !== "https:" ||
    url.username ||
    url.password ||
    raw !== url.origin + url.pathname
  )
    fail(`endpoint ${raw}`);
  return raw;
}

const SCOPE = /^[\x21-\x7e]+$/;

/** Credential kinds the host knows how to broker. */
export const credential = {
  /** One reviewed origin for a host-owned setup handshake, not HTTP access. */
  originOnly() {
    return { kind: "origin_only" as const, fields: [] };
  },
  /** Existing connection loader supplies the complete Authorization header. */
  hostAuthorization: (resource: Record<string, string>, pairIdentity?: string) => ({
    pair_identity: pairIdentity,
    kind: "host_authorization" as const,
    fields: [],
    resource,
  }),
  /** One or more static secrets placed into request headers. */
  apiKey(options: { fields: CredentialField[]; headers: HeaderPlacement[] }) {
    const fields = options.fields.map(field);
    if (!fields.length || new Set(fields.map((f) => f.name)).size !== fields.length) fail("fields");
    return { kind: "api_key" as const, fields, headers: placement(options.headers, fields) };
  },
  /**
   * Authorization-code OAuth with refresh. The host owns state, PKCE, the
   * redirect URI and token storage, and sends `Authorization: Bearer`.
   */
  oauth2(
    options: OAuthClient & {
      authorizationUrl: string;
      tokenUrl: string;
      scopes: string[];
      writeScopes?: string[];
      separator?: " " | ",";
      allowWriteWithoutScope?: boolean;
      /** RFC 8707 indicator. Must match the approved operation URL template. */
      resource?: string;
    },
  ) {
    const { scopes, writeScopes = [], pkce = true, separator = " " } = options;
    const all = [...scopes, ...writeScopes];
    if (
      typeof pkce !== "boolean" ||
      (options.publicClient !== undefined && typeof options.publicClient !== "boolean") ||
      (options.publicClient && !pkce) ||
      (options.allowWriteWithoutScope !== undefined &&
        typeof options.allowWriteWithoutScope !== "boolean") ||
      (options.allowWriteWithoutScope && writeScopes.length > 0) ||
      all.some((s) => typeof s !== "string" || !SCOPE.test(s) || /[,"\\]/.test(s)) ||
      new Set(all).size !== all.length ||
      ![" ", ","].includes(separator)
    )
      fail("OAuth scopes");
    return {
      kind: "oauth2" as const,
      fields: oauthFields(options.publicClient),
      ...(options.publicClient && { public_client: true }),
      ...(options.allowWriteWithoutScope && { allow_write_without_scope: true }),
      ...(options.resource !== undefined && { resource: options.resource }),
      ...(options.registration !== undefined && {
        registration: validateRegistration(options.registration, options.publicClient, pkce),
      }),
      authorization_url: endpoint(options.authorizationUrl),
      token_url: endpoint(options.tokenUrl),
      scopes: [...scopes],
      write_scopes: [...writeScopes],
      pkce,
      separator,
    };
  },
  /**
   * A private key the host keeps and signs with (RS256 JWT, `iss` from
   * `issuer`). With `exchange`, the host trades the JWT for a short-lived
   * token at a declared route, filling placeholders from text fields such as
   * an installation ID. The key and both tokens never reach plugin code.
   */
  privateKey(options: {
    issuerLabel: string;
    extraFields?: CredentialField[];
    lifetimeSeconds?: number;
    exchange?: { origin: string; route: string; tokenField: string };
  }) {
    const { lifetimeSeconds = 540 } = options;
    const extra = (options.extraFields ?? []).map(field);
    const fields = [
      { name: "issuer", label: options.issuerLabel, kind: "text", max_bytes: 256 },
      { name: "private_key", label: "Private key", kind: "file", accept: ".pem", max_bytes: 8192 },
      ...extra,
    ] as CredentialField[];
    if (new Set(fields.map((f) => f.name)).size !== fields.length) fail("fields");
    if (!Number.isSafeInteger(lifetimeSeconds) || lifetimeSeconds < 60 || lifetimeSeconds > 600)
      fail("signature lifetime");
    let exchange = null;
    if (options.exchange) {
      const path = route(options.exchange.route);
      for (const [, name] of path.matchAll(PLACEHOLDER))
        if (!extra.some((f) => f.name === name && f.kind === "text"))
          fail(`exchange placeholder ${name}`);
      if (!NAME.test(options.exchange.tokenField)) fail("exchange token field");
      exchange = {
        origin: origin(options.exchange.origin),
        route: path,
        token_field: options.exchange.tokenField,
      };
    }
    return {
      kind: "private_key" as const,
      fields,
      algorithm: "RS256" as const,
      lifetime_seconds: lifetimeSeconds,
      exchange,
    };
  },
};

export type Credential = ReturnType<(typeof credential)[keyof typeof credential]>;

export interface RepositorySource {
  origin: string;
  revisionRoute: string;
  archiveRoute: string;
  revisionPointer?: string;
  revisionAccept?: string;
  redirectOrigin?: string;
  listing?: { route: string; itemsPointer?: string; namePointer: string };
}

export interface AccessDeclaration<
  Ops extends Record<string, Operation> = Record<string, Operation>,
> {
  plugin: string;
  origins: string[];
  /** One administrator-supplied HTTPS origin, shared by the fixed HTTP operations. */
  destination?: { label: string };
  credential: Credential;
  repository?: RepositorySource;
  operations: Ops;
  /** Required public setup fields bound by the host to same-named path segments. */
  routeFields?: string[];
  /** Display-only note URL templates and plain labels. Never HTTP permissions. */
  noteLinks?: Record<string, string>;
  /** Reviewed sequence for an existing shared connection. The host supplies
   * the resource and authorization mode, never the secret. */
  connection?: {
    resource: string;
    oauth: string;
    discovery: string;
    prerequisites: string[];
    headers: Record<string, string>;
    exchange_body: Record<string, unknown>;
    exchange_extra?: Record<string, Record<string, unknown>>;
    exhausted_header?: string;
    omit: string[];
    paths: Record<string, string>;
    citations: Record<string, string>;
    labels: Record<string, string>;
    patterns: Record<string, string>;
  };
}

const ACCESS_KEYS = [
  "plugin",
  "origins",
  "destination",
  "credential",
  "operations",
  "connection",
  "routeFields",
  "noteLinks",
  "repository",
];

/** Declare a plugin's network access. Every operation must use a listed origin. */
export function defineAccess<const Ops extends Record<string, Operation>>(
  declaration: AccessDeclaration<Ops>,
) {
  const { plugin, origins, operations } = declaration;
  // Access is pinned to these keys. Skills, tools and setup live in
  // other declarations and can never add origins, credentials or writes here.
  const extra = Object.keys(declaration).filter((k) => !ACCESS_KEYS.includes(k));
  if (extra.length) fail(`unknown access keys ${extra.join(", ")}`);
  if (!NAME.test(plugin)) fail("plugin id");
  if (!Array.isArray(origins) || !origins.length || new Set(origins).size !== origins.length)
    fail("origins");
  origins.forEach(origin);
  if (declaration.destination !== undefined) {
    const field = declaration.destination;
    if (
      !object(field) ||
      Object.keys(field).length !== 1 ||
      typeof field.label !== "string" ||
      !/^[a-zA-Z][a-zA-Z0-9 -]{0,59}$/.test(field.label) ||
      origins.length !== 1 ||
      origins[0] !== DESTINATION_ORIGIN ||
      !["api_key", "origin_only"].includes(declaration.credential.kind) ||
      declaration.connection !== undefined ||
      Object.keys(declaration.noteLinks ?? {}).length ||
      Object.values(operations).some(
        (op) =>
          op.origin !== DESTINATION_ORIGIN ||
          op.mcp ||
          op.graphql ||
          op.text ||
          Object.keys(op.regions ?? {}).length,
      )
    )
      fail("configurable destination");
  } else if (origins.includes(DESTINATION_ORIGIN)) fail("destination field required");
  if (declaration.noteLinks !== undefined) {
    const links = declaration.noteLinks;
    if (!object(links) || Object.keys(links).length > 24) fail("note links");
    for (const [template, label] of Object.entries(links)) {
      const [host, ...path] = template.slice(8).split("/");
      origin("https://" + host);
      if (
        !template.startsWith("https://") ||
        template.length > 384 ||
        !path.length ||
        path.some((p) => !/^(?:[a-zA-Z0-9_-]+|[a-zA-Z0-9_-]*\{[a-z_]+\})$/.test(p)) ||
        typeof label !== "string" ||
        !/^[a-zA-Z][a-zA-Z0-9 -]{0,59}$/.test(label)
      )
        fail("note link");
    }
  }
  const names = Object.keys(operations);
  if (declaration.credential.kind === "origin_only") {
    if (
      origins.length !== 1 ||
      names.length ||
      declaration.credential.fields.length ||
      declaration.connection ||
      declaration.routeFields?.length ||
      Object.keys(declaration.noteLinks ?? {}).length
    )
      fail("origin-only access cannot declare HTTP operations, credentials, or resources");
  } else if (!names.length || names.some((n) => !OPERATION.test(n))) fail("operation names");
  if (Object.values(operations).filter((op) => op.default_read).length > 1)
    fail("multiple default reads");
  const bound = declaration.routeFields ?? [];
  if (
    !Array.isArray(bound) ||
    new Set(bound).size !== bound.length ||
    bound.some((k) => typeof k !== "string" || !NAME.test(k))
  )
    fail("route fields");
  const credential = declaration.credential;
  if (credential.kind === "oauth2") {
    if (credential.registration !== undefined) {
      const r = validateRegistration(
        credential.registration,
        credential.public_client,
        credential.pkce,
      );
      for (const url of [r.issuer, r.registration_endpoint])
        if (!origins.includes(new URL(url).origin)) fail("unlisted OAuth registration origin");
    }
    if (
      !credential.pkce &&
      (credential.public_client || Object.values(operations).some((o) => o.mcp))
    )
      fail("Public clients and MCP require PKCE");
    if (
      credential.allow_write_without_scope &&
      (credential.write_scopes.length ||
        !Object.values(operations).some((o) => o.access === "write"))
    )
      fail("write consent requires a write operation without additional scopes");
  }
  for (const op of Object.values(operations)) {
    const names = [...route(op.route).matchAll(PLACEHOLDER)].map((m) => m[1]);
    if (
      op.argument_path &&
      (!names.length ||
        bound.length ||
        declaration.connection ||
        credential.kind !== "api_key" ||
        op.regions ||
        op.mcp ||
        op.graphql ||
        op.clock ||
        op.text)
    )
      fail("argument paths require an unscoped API-key REST operation with placeholders");
    if (bound.length && (names.length !== bound.length || names.some((n) => !bound.includes(n))))
      fail("route field mismatch");
    if (
      op.credential_prefix !== undefined &&
      (credential.kind !== "api_key" || !validPrefix(op.credential_prefix))
    )
      fail("credential prefix requires an API key");
    if (
      op.mcp !== undefined &&
      ((op.mcp !== mcp.version && op.mcp !== "auto") ||
        op.method !== "POST" ||
        op.graphql !== null ||
        (op.regions && op.mcp !== "auto"))
    )
      fail("MCP requires a JSON POST");
    if (
      credential.kind === "oauth2" &&
      credential.resource !== undefined &&
      (credential.resource !== op.origin + op.route ||
        names.length !== bound.length ||
        op.regions ||
        op.query.length)
    )
      fail("OAuth resource must match a bound route");
    if ((op.regions || op.clock || op.default_read) && op.access !== "read")
      fail("read-only option");
    if (op.regions && !Object.keys(op.regions).length) fail("regional route");
    for (const region of Object.values(op.regions ?? {})) {
      if (!origins.includes(region.origin)) fail("unlisted regional origin");
      if (region.link) endpoint(region.link);
    }
    if (!origins.includes(op.origin)) fail(`operation origin ${op.origin} is not listed`);
  }
  const getRead = (op?: Operation) => op?.method === "GET" && op?.access === "read";
  const sharedRead = (op: Operation) =>
    getRead(op) ||
    (op.method === "POST" && op.access === "read" && (op.graphql !== null || op.mcp === "auto"));
  const c = declaration.connection;
  if (
    c &&
    (!NAME.test(c.resource) ||
      !NAME.test(c.oauth) ||
      declaration.credential.kind !== "private_key" ||
      !declaration.credential.exchange ||
      !object(c.exchange_body) ||
      ![
        c.discovery,
        ...c.prerequisites,
        ...Object.keys(c.paths),
        ...Object.keys(c.citations),
      ].every((id) => names.includes(id)) ||
      Object.values(operations).some((op) => !sharedRead(op)) ||
      c.prerequisites.some((id) => !getRead(operations[id])) ||
      !getRead(operations[c.discovery]) ||
      (c.exhausted_header !== undefined &&
        (typeof c.exhausted_header !== "string" ||
          c.exhausted_header.length > 128 ||
          c.exhausted_header.length <= 2 ||
          !/^x-[a-z0-9-]+$/i.test(c.exhausted_header))) ||
      Object.keys(c.headers).some((key) => !/^x-[a-z0-9-]+$/i.test(key)))
  )
    fail("shared connection");
  if (c?.exchange_extra !== undefined) {
    if (!object(c.exchange_extra)) fail("exchange extra");
    for (const [operation, extra] of Object.entries(c.exchange_extra)) {
      if (
        !names.includes(operation) ||
        operation === c.discovery ||
        c.prerequisites.includes(operation) ||
        !object(extra)
      )
        fail(`exchange extra ${operation}`);
      checkExchangeExtra(c.exchange_body, extra);
    }
  }
  if (declaration.repository !== undefined)
    checkRepository(declaration.repository, declaration, origins);
  const exchange =
    declaration.credential.kind === "private_key" ? declaration.credential.exchange : null;
  if (exchange && !origins.includes(exchange.origin)) fail("exchange origin is not listed");
  return Object.freeze({ version: ACCESS_VERSION, ...declaration, origins: [...origins] });
}

function checkRepository(
  repository: RepositorySource,
  declaration: AccessDeclaration,
  origins: string[],
) {
  const fields = (route: string) => {
    if (
      typeof route !== "string" ||
      route.length > 256 ||
      !/^\/(?:[a-zA-Z0-9_.~-]+|\{[a-z][a-z0-9_]*\})(?:\/(?:[a-zA-Z0-9_.~-]+|\{[a-z][a-z0-9_]*\}))*$/.test(
        route,
      ) ||
      route.split("/").some((part) => part === "." || part === "..")
    )
      fail("repository route");
    return (route.match(/\{[a-z][a-z0-9_]*\}/g) ?? []).sort().join(",");
  };
  if (
    !object(repository) ||
    Object.keys(repository).some(
      (key) =>
        ![
          "origin",
          "revisionRoute",
          "archiveRoute",
          "revisionPointer",
          "revisionAccept",
          "redirectOrigin",
          "listing",
        ].includes(key),
    ) ||
    declaration.destination ||
    !(
      declaration.credential.kind === "api_key" ||
      (declaration.credential.kind === "private_key" && declaration.credential.exchange) ||
      (declaration.credential.kind === "oauth2" &&
        !declaration.credential.resource &&
        !declaration.credential.write_scopes.length &&
        !("allow_write_without_scope" in declaration.credential))
    ) ||
    !origins.includes(repository.origin) ||
    (repository.redirectOrigin !== undefined && !origins.includes(repository.redirectOrigin)) ||
    fields(repository.revisionRoute) !== "{owner},{repo}" ||
    fields(repository.archiveRoute) !== "{owner},{repo},{revision}" ||
    (repository.revisionPointer !== undefined &&
      (typeof repository.revisionPointer !== "string" ||
        !/^\/[a-zA-Z0-9/_~-]{0,99}$/.test(repository.revisionPointer))) ||
    (repository.revisionAccept !== undefined &&
      (typeof repository.revisionAccept !== "string" ||
        !/^application\/[a-zA-Z0-9/+._-]{0,68}$/.test(repository.revisionAccept)))
  )
    fail("repository source");
  const listing = repository.listing;
  const pointer = (value: unknown) =>
    typeof value === "string" && /^\/[a-zA-Z0-9/_~-]{0,99}$/.test(value);
  if (
    listing !== undefined &&
    (!object(listing) ||
      Object.keys(listing).some((key) => !["route", "itemsPointer", "namePointer"].includes(key)) ||
      fields(listing.route) !== "" ||
      !pointer(listing.namePointer) ||
      (listing.itemsPointer !== undefined && !pointer(listing.itemsPointer)))
  )
    fail("repository listing");
}

export type AccessManifest = ReturnType<typeof defineAccess>;

/** Deterministic JSON consumed by the Rust host. */
export function accessManifest(declarations: AccessManifest[]) {
  const ids = declarations.map((d) => d.plugin);
  if (new Set(ids).size !== ids.length) throw new Error("Duplicate access declaration");
  return JSON.stringify({ version: ACCESS_VERSION, plugins: declarations }, null, 2) + "\n";
}
