import { expect, test } from "bun:test";
import { accessManifest, credential, defineAccess, DESTINATION_ORIGIN, http } from "./access";
import { defineHttpPlugin } from "./index";
import { defineRepositoryTools, toolManifest } from "./tools";
import fixtures, { keys, oauth, signed } from "./fixtures/http/access";
import planner from "./fixtures/http/index";

const API = "https://api.fixture.example";
const declare = (operations: Record<string, any>, origins = [API]) =>
  defineAccess({
    plugin: "sample",
    origins,
    credential: credential.apiKey({
      fields: [{ name: "key", label: "Key", kind: "secret", max_bytes: 64 }],
      headers: [{ name: "X-Key", field: "key" }],
    }),
    operations,
  });

test("fixture declarations produce a versioned, deterministic manifest", () => {
  const manifest = JSON.parse(accessManifest(fixtures));
  expect(manifest.version).toBe(1);
  expect(manifest.plugins.map((p: any) => p.plugin)).toEqual([
    "http_fixture",
    "key_fixture",
    "app_fixture",
  ]);
  expect(oauth.operations.items).toEqual({
    access: "read",
    method: "GET",
    origin: API,
    route: "/v1/projects/{project}/items",
    body: false,
    graphql: null,
    query: ["limit", "state"],
    max_bytes: 262144,
    timeout_ms: 12000,
  });
  expect(oauth.operations.log).toMatchObject({
    text: {
      redirect_hosts: ["logs.fixture.example", "*.cdn.fixture.example"],
      tail_bytes: 1024,
    },
  });
  expect(oauth.operations.search).toMatchObject({ access: "read", method: "POST", body: true });
  expect(oauth.operations.create).toMatchObject({ access: "write", timeout_ms: 5000 });
  expect(oauth.operations.graph).toMatchObject({ access: "read", method: "POST", query: [] });
  expect(keys.credential).toMatchObject({
    kind: "api_key",
    headers: [{ name: "X-Api-Key" }, { name: "X-Application-Key" }],
  });
  expect(signed.credential).toMatchObject({
    kind: "private_key",
    algorithm: "RS256",
    exchange: { route: "/app/installations/{installation}/access_tokens" },
  });
  expect(signed.operations.graph).toMatchObject({
    access: "read",
    method: "POST",
    body: true,
    graphql: expect.stringContaining("query Shared"),
  });
  expect(accessManifest(fixtures)).toBe(accessManifest(fixtures));
  expect(() => accessManifest([oauth, oauth])).toThrow("Duplicate");
});

test("connection exchange_extra adds per-operation token permissions only", () => {
  const app = (exchange_extra?: Record<string, unknown>) =>
    defineAccess({
      plugin: "sample",
      origins: [API],
      credential: credential.privateKey({
        issuerLabel: "App ID",
        extraFields: [{ name: "installation", label: "Installation", kind: "text", max_bytes: 20 }],
        exchange: {
          origin: API,
          route: "/app/installations/{installation}/access_tokens",
          tokenField: "token",
        },
      }),
      operations: {
        setup: http.get(API, "/app/installations"),
        members: http.get(API, "/members/{owner}"),
        repo: http.get(API, "/repos/{owner}/{repo}"),
        extra: http.get(API, "/extra/{owner}"),
      },
      connection: {
        resource: "owner",
        oauth: "sample",
        discovery: "setup",
        prerequisites: ["members"],
        headers: { "X-Fixture": "yes" },
        exchange_body: { permissions: { contents: "read" } },
        ...(exchange_extra !== undefined && { exchange_extra }),
        omit: [],
        paths: {},
        citations: {},
        labels: {},
        patterns: { owner: "[a-z0-9-]+" },
      },
    });
  expect(app().connection?.exchange_extra).toBeUndefined();
  expect(
    app({
      repo: { permissions: { actions: "read" } },
      extra: { permissions: { deployments: "read" }, audience: "sample" },
    }).connection?.exchange_extra,
  ).toEqual({
    repo: { permissions: { actions: "read" } },
    extra: { permissions: { deployments: "read" }, audience: "sample" },
  });
  for (const bad of [
    null,
    [],
    { missing: { permissions: { actions: "read" } } },
    { members: { permissions: { actions: "read" } } },
    { setup: { permissions: { actions: "read" } } },
    { repo: null },
    { repo: [] },
    { repo: "read" },
    { repo: { permissions: { contents: "write" } } },
    { repo: { permissions: "read" } },
    { repo: { permissions: { contents: "read" } } },
  ])
    expect(() => app(bad as any)).toThrow("exchange extra");
});

test("exhausted_header must be a private x- header name", () => {
  const app = (exhausted_header?: string) =>
    defineAccess({
      plugin: "sample",
      origins: [API],
      credential: credential.privateKey({
        issuerLabel: "App ID",
        extraFields: [{ name: "installation", label: "Installation", kind: "text", max_bytes: 20 }],
        exchange: {
          origin: API,
          route: "/app/installations/{installation}/access_tokens",
          tokenField: "token",
        },
      }),
      operations: { repo: http.get(API, "/repos/{owner}/{repo}") },
      connection: {
        resource: "owner",
        oauth: "sample",
        discovery: "repo",
        prerequisites: [],
        headers: {},
        exchange_body: {},
        ...(exhausted_header !== undefined && { exhausted_header }),
        omit: [],
        paths: {},
        citations: {},
        labels: {},
        patterns: { owner: "[a-z0-9-]+" },
      },
    });
  expect(app().connection?.exhausted_header).toBeUndefined();
  expect(app("x-ratelimit-remaining").connection?.exhausted_header).toBe("x-ratelimit-remaining");
  for (const bad of ["ratelimit-remaining", "x", "x-", "x bad", "x_header"])
    expect(() => app(bad)).toThrow("shared connection");
});

test("origins must be bare HTTPS origins and cover every operation", () => {
  for (const bad of [
    "http://api.fixture.example",
    `${API}/v1`,
    "https://user:pw@api.fixture.example",
    "api.fixture.example",
  ])
    expect(() => http.get(bad, "/x")).toThrow();
  expect(() => declare({ a: http.get("https://other.example", "/x") })).toThrow("not listed");
  expect(() => declare({ a: http.get(API, "/x") }, [API, API])).toThrow("origins");
});

test("access stays pinned to its four keys, so skills or tools cannot widen it", () => {
  const { version: _, ...base } = declare({ a: http.get(API, "/x") });
  for (const key of ["skills", "tools", "writes", "headers"])
    expect(() =>
      defineAccess({ ...base, [key]: [{ name: "extra", origin: "https://other.example" }] } as any),
    ).toThrow(`unknown access keys ${key}`);
});

test("routes cannot escape their segments", () => {
  for (const bad of [
    "x",
    "/a/../b",
    "//evil.example/x",
    "/a/{b}c",
    "/a?b=1",
    "/a/{B}",
    "/a/{x}/{x}",
    "/a#b",
  ])
    expect(() => http.get(API, bad)).toThrow();
  expect(http.get(API, "/a/{b}/c").route).toBe("/a/{b}/c");
});

test("limits and GraphQL documents are bounded and classified", () => {
  expect(() => http.get(API, "/x", { maxBytes: 2 * 1024 * 1024 })).toThrow();
  expect(() => http.get(API, "/x", { timeoutMs: 60_000 })).toThrow();
  expect(() => http.get(API, "/x", { query: ["Bad"] })).toThrow();
  expect(http.graphql(API, "/g", "mutation M { a }").access).toBe("write");
  for (const bad of [
    "subscription S { a }",
    "{ a }",
    "query A { a } mutation B { b }",
    "query Q { a }\u0000",
  ])
    expect(() => http.graphql(API, "/g", bad)).toThrow();
});

test("text reads require GET, bounded redirect hosts and a bounded tail", () => {
  const text = {
    redirect_hosts: ["logs.fixture.example", "*.cdn.fixture.example"],
    tail_bytes: 1024,
  };
  const op = http.get(API, "/log", { text });
  expect(op).toMatchObject({ text });
  const access = defineAccess({
    plugin: "sample",
    origins: [API],
    credential: credential.apiKey({
      fields: [{ name: "key", label: "Key", kind: "secret", max_bytes: 64 }],
      headers: [{ name: "X-Key", field: "key" }],
    }),
    operations: { log: op },
  });
  expect(JSON.parse(accessManifest([access])).plugins[0].operations.log.text).toEqual(text);
  expect(() => http.post("read", API, "/log", { text })).toThrow();
  expect(() => http.post("write", API, "/log", { text })).toThrow();
  const badTexts = [
    null,
    {},
    { redirect_hosts: [], tail_bytes: 1024 },
    {
      redirect_hosts: ["a.example", "b.example", "c.example", "d.example", "e.example"],
      tail_bytes: 1024,
    },
    { redirect_hosts: ["*"], tail_bytes: 1024 },
    { redirect_hosts: ["*.com"], tail_bytes: 1024 },
    { redirect_hosts: ["127.0.0.1"], tail_bytes: 1024 },
    { redirect_hosts: ["https://logs.fixture.example"], tail_bytes: 1024 },
    { redirect_hosts: ["logs.fixture.example:443"], tail_bytes: 1024 },
    { redirect_hosts: ["UPPER.example"], tail_bytes: 1024 },
    { redirect_hosts: ["logs.fixture.example"], tail_bytes: 0 },
    { redirect_hosts: ["logs.fixture.example"], tail_bytes: 65537 },
    { redirect_hosts: ["logs.fixture.example"], tail_bytes: 1.5 },
    { redirect_hosts: ["logs.fixture.example"], tail_bytes: 1024, extra: true },
    { redirect_hosts: ["logs.fixture.example"] },
  ];
  for (const bad of badTexts) expect(() => http.get(API, "/log", { text: bad as never })).toThrow();
  expect(
    http.get(API, "/log", {
      text: { redirect_hosts: ["*.githubusercontent.com"], tail_bytes: 65536 },
    }).text,
  ).toEqual({
    redirect_hosts: ["*.githubusercontent.com"],
    tail_bytes: 65536,
  });
});

test("shared connections allow a reviewed GraphQL query read and refuse mutations", () => {
  const base = {
    plugin: "sample",
    origins: [API],
    credential: credential.privateKey({
      issuerLabel: "App ID",
      extraFields: [{ name: "installation", label: "Installation", kind: "text", max_bytes: 20 }],
      exchange: {
        origin: API,
        route: "/app/installations/{installation}/access_tokens",
        tokenField: "token",
      },
    }),
    operations: {
      setup: http.get(API, "/app/installations"),
      members: http.get(API, "/members/{owner}"),
      graph: http.graphql(API, "/graphql", "query Shared($owner: String!) { items { id } }"),
    },
    connection: {
      resource: "owner",
      oauth: "sample",
      discovery: "setup",
      prerequisites: ["members"],
      headers: {},
      exchange_body: {},
      omit: [],
      paths: {},
      citations: {},
      labels: {},
      patterns: { owner: "[a-z0-9-]+" },
    },
  };
  expect(defineAccess(base).operations.graph).toMatchObject({
    access: "read",
    method: "POST",
    graphql: "query Shared($owner: String!) { items { id } }",
  });
  const mutation = http.graphql(API, "/graphql", "mutation M { add { ok } }");
  expect(() =>
    defineAccess({ ...base, operations: { ...base.operations, graph: mutation } }),
  ).toThrow("shared connection");
  expect(() =>
    defineAccess({
      ...base,
      operations: { ...base.operations, graph: http.post("read", API, "/graphql") },
    }),
  ).toThrow("shared connection");
  expect(() =>
    defineAccess({
      ...base,
      connection: { ...base.connection, discovery: "graph" },
    }),
  ).toThrow("shared connection");
  expect(() =>
    defineAccess({
      ...base,
      connection: { ...base.connection, prerequisites: ["members", "graph"] },
    }),
  ).toThrow("shared connection");
});

test("credentials are placed only into declared, non-reserved headers", () => {
  const fields = [{ name: "key", label: "Key", kind: "secret" as const, max_bytes: 64 }];
  for (const name of [
    "Host",
    "Cookie",
    "Content-Type",
    "Mcp-Method",
    "MCP-NAME",
    "Mcp-Session-Id",
    "bad header",
  ])
    expect(() => credential.apiKey({ fields, headers: [{ name, field: "key" }] })).toThrow();
  expect(() =>
    credential.apiKey({ fields, headers: [{ name: "X-Key", field: "missing" }] }),
  ).toThrow();
  expect(() =>
    credential.apiKey({
      fields,
      headers: [
        { name: "X-Key", field: "key" },
        { name: "x-key", field: "key" },
      ],
    }),
  ).toThrow();
  expect(() =>
    credential.oauth2({ authorizationUrl: "http://a.example/x", tokenUrl: `${API}/t`, scopes: [] }),
  ).toThrow();
  expect(() =>
    credential.privateKey({
      issuerLabel: "App",
      exchange: { origin: API, route: "/i/{missing}/t", tokenField: "token" },
    }),
  ).toThrow("placeholder");
  expect(() => credential.privateKey({ issuerLabel: "App", lifetimeSeconds: 3600 })).toThrow();
});

test("HTTP planners emit one declared call, then project the response", () => {
  const run = (operation: string, args: any = {}, results: any[] = []) =>
    planner.run({ operation, args, results });
  expect(run("items", { project: "p1" })).toEqual({
    call: {
      operation: "items",
      params: { project: "p1" },
      query: { limit: 5, state: "open" },
      body: null,
    },
  });
  expect(run("create", { project: "p1", title: "Hi" })).toHaveProperty("call.body", {
    title: "Hi",
  });
  expect(run("items", {}, [{ items: [{ id: "a", secret: "x" }] }])).toEqual({
    done: { data: { items: [{ id: "a" }] }, link: "" },
  });
  expect(() => run("unknown")).toThrow("Unknown HTTP operation");
  const bad = (plan: any) =>
    defineHttpPlugin("s", { a: { plan: () => plan, project: () => ({}) } }).run({
      operation: "a",
      args: {},
      results: [],
    });
  for (const plan of [
    { headers: {} },
    { url: "https://evil.example" },
    { params: { a: { b: 1 } } },
    { body: [] },
    { query: { a: [1] } },
  ])
    expect(() => bad(plan)).toThrow();
});

test("regional reads only select declared API origins", () => {
  const regions = {
    eu: { origin: "https://eu.fixture.example", link: "https://app.fixture.example/logs" },
  };
  const search = http.post("read", API, "/v2/search", { regions, defaultRead: true });
  expect(() => declare({ search })).toThrow();
  expect(declare({ search }, [API, regions.eu.origin]).operations.search).toMatchObject({
    regions,
    default_read: true,
  });
});

test("stateless MCP routes bind a public setup field to the OAuth resource", async () => {
  const { auth } = await import("./auth");
  const options = {
    authorizationUrl: "https://auth.fixture.example/authorize",
    tokenUrl: "https://auth.fixture.example/token",
    scopes: ["mcp", "offline_access"],
    publicClient: true,
  };
  const form = auth.oauth2({ ...options, id: "sample", provider: "sample", label: "Sign in" });
  const oauth = credential.oauth2({
    ...options,
    resource: API + "/mcp/{gateway}",
    allowWriteWithoutScope: true,
  });
  const access = {
    plugin: "sample",
    origins: [API],
    credential: oauth,
    routeFields: ["gateway"],
    operations: {
      list: http.post("read", API, "/mcp/{gateway}", { mcp: "2026-07-28" }),
      create: http.post("write", API, "/mcp/{gateway}", { mcp: "2026-07-28" }),
    },
  };
  expect(form.fields).toEqual(oauth.fields);
  expect(form.fields.map((f) => f.name)).toEqual(["client_id"]);
  const output = JSON.parse(accessManifest([defineAccess(access)])).plugins[0];
  expect(output.credential).toMatchObject({
    public_client: true,
    pkce: true,
    write_scopes: [],
    allow_write_without_scope: true,
  });
  expect(output.operations.list.mcp).toBe("2026-07-28");
  expect(() => credential.oauth2({ ...options, pkce: false })).toThrow();
  expect(() =>
    auth.oauth2({ ...options, id: "sample", provider: "sample", label: "Sign in", pkce: false }),
  ).toThrow();
  expect(() => defineAccess({ ...access, routeFields: ["other"] })).toThrow();
  expect(() =>
    defineAccess({
      ...access,
      credential: { ...oauth, resource: "https://other.example/mcp/{gateway}" },
    }),
  ).toThrow();
  expect(() => defineAccess({ ...access, operations: { list: access.operations.list } })).toThrow();
  expect(() => http.get(API, "/", { mcp: "2026-07-28" })).toThrow();
  expect(() => http.post("read", API, "/", { mcp: "bogus" as never })).toThrow();
});

test("the MCP SDK always emits the supported version and rejects failed replies", async () => {
  const { mcp } = await import("./index");
  const op = http.mcp("read", API, "/mcp");
  expect(op.mcp).toBe("auto");
  expect(http.mcp("read", API, "/mcp", { mcpTool: "lookup" }).mcp_tool).toBe("lookup");
  expect(() => http.post("read", API, "/", { mcpTool: "lookup" })).toThrow();
  expect(() => http.mcp("read", API, "/mcp", { mcpTool: "*" })).toThrow();
  for (const request of [mcp.listTools(), mcp.callTool("lookup", { key: "one" })]) {
    expect(request.body.params._meta["io.modelcontextprotocol/protocolVersion"]).toBe(mcp.version);
    expect(request.body.params._meta["io.modelcontextprotocol/clientCapabilities"]).toEqual({});
  }
  expect(mcp.result({ jsonrpc: "2.0", id: 1, result: { tools: [] } })).toEqual({ tools: [] });
  for (const reply of [
    { id: 2, result: {} },
    { id: 1, result: { isError: true } },
    { id: 1, error: {} },
  ])
    expect(() => mcp.result({ jsonrpc: "2.0", ...reply })).toThrow();
});

test("registration pins public S256 clients to reviewed issuer and endpoint origins", () => {
  const issuer = "https://auth.fixture.example";
  const registration = {
    source: "metadata",
    issuer,
    registration_endpoint: API + "/register",
    token_endpoint_auth_method: "none",
  } as const;
  const options = {
    authorizationUrl: issuer + "/authorize",
    tokenUrl: issuer + "/token",
    scopes: ["read"],
    publicClient: true as const,
    registration,
  };
  const build = (overrides = {}, origins = [API, issuer]) =>
    defineAccess({
      plugin: "sample",
      origins,
      credential: credential.oauth2({ ...options, ...overrides }),
      operations: { list: http.get(API, "/items") },
    });
  for (const source of ["metadata", "explicit"]) {
    const r = { ...registration, source };
    expect(build({ registration: r }).credential).toMatchObject({
      pkce: true,
      registration: r,
      fields: [{ name: "client_id", label: "Client ID", kind: "text", max_bytes: 256 }],
    });
  }
  expect(() => build({}, [API])).toThrow("registration origin");
  for (const invalid of [{ publicClient: false }, { pkce: false }, { registration: null }])
    expect(() => build(invalid)).toThrow();
  for (const invalid of [
    { issuer: "http://auth.fixture.example" },
    { issuer: issuer + "?x" },
    { registration_endpoint: "https://other.example/register" },
    { registration_endpoint: API + "/register#fragment" },
    { source: "auto" },
    { token_endpoint_auth_method: "client_secret_post" },
    { client_secret: "no" },
  ])
    expect(() => build({ registration: { ...registration, ...invalid } })).toThrow();
});

test("hosted MCP pins transport, tool and regional read origins", async () => {
  const { mcp } = await import("./index");
  const eu = "https://eu.fixture.example";
  const read = http.mcp("read", API, "/mcp", {
    mcpTool: "lookup",
    regions: { eu: { origin: eu, link: "" } },
  });
  expect(() => declare({ read })).toThrow();
  expect(declare({ read }, [API, eu]).operations.read).toMatchObject({
    method: "POST",
    mcp: "auto",
    mcp_tool: "lookup",
  });
  expect(mcp.listTools("next").body.params).toMatchObject({ cursor: "next" });
  expect(mcp.listTools().body.params).not.toHaveProperty("cursor");
  // A shared connection with a host-exchanged credential takes MCP reads only.
  const { version, ...base } = signed;
  expect(version).toBe(1);
  const app = (access: "read" | "write") =>
    defineAccess({
      ...base,
      operations: {
        ...signed.operations,
        lookup: http.mcp(access, signed.origins[0], "/mcp", { mcpTool: "lookup" }),
      },
    });
  expect(app("read").operations.lookup.access).toBe("read");
  expect(() => app("write")).toThrow();
});

test("argument paths require plain REST placeholders and cannot replace setup fields", () => {
  const run = http.get(API, "/agents/{agent_id}/runs/{run_id}", { argumentPath: true });
  expect(declare({ run }).operations.run.argument_path).toBe(true);
  expect(() => declare({ run: http.get(API, "/agents", { argumentPath: true }) })).toThrow(
    "argument paths",
  );
  expect(() =>
    defineAccess({
      plugin: "sample",
      origins: [API],
      operations: { run },
      credential: declare({ run }).credential,
      routeFields: ["agent_id", "run_id"],
    }),
  ).toThrow("argument paths");
});

test("note link templates can only add display destinations", () => {
  const base = {
    plugin: "sample",
    origins: [API],
    credential: keys.credential,
    operations: { list: http.get(API, "/list") },
  };
  const noteLinks = { "https://web.example/items/{id}": "Item" };
  const access = defineAccess({ ...base, noteLinks });
  expect(access.origins).toEqual([API]);
  expect(access.noteLinks).toEqual(noteLinks);
  for (const bad of [
    "http://web.example/items",
    "https://u@web.example/x",
    "https://web.example/{id}?token=x",
    "https://web.example/../{id}",
  ]) {
    expect(() => defineAccess({ ...base, noteLinks: { [bad]: "Item" } })).toThrow();
  }
});

test("configurable HTTP destination is explicit and cannot add secondary targets", () => {
  const base = declare({ items: http.get(API, "/items") });
  const { version: _version, ...withoutVersion } = base;
  const sample = {
    ...withoutVersion,
    destination: { label: "Queue service URL" },
    origins: [DESTINATION_ORIGIN],
    operations: { items: http.get(DESTINATION_ORIGIN, "/items") },
  };
  expect(JSON.parse(accessManifest([defineAccess(sample)])).plugins[0].destination).toEqual({
    label: "Queue service URL",
  });
  expect(() => defineAccess({ ...sample, destination: undefined })).toThrow();
  expect(() => defineAccess({ ...sample, origins: [DESTINATION_ORIGIN, API] })).toThrow();
  expect(() =>
    defineAccess({ ...sample, destination: { label: "Service URL", extra: "ignored" } as any }),
  ).toThrow();
});

test("repository providers pin their revision and archive routes", () => {
  const { plugin, origins, credential, operations } = declare({
    setup_validate: http.get(API, "/user"),
  });
  const access = { plugin, origins, credential, operations };
  const repository = {
    origin: API,
    revisionRoute: "/projects/{owner}/{repo}/head",
    archiveRoute: "/projects/{owner}/{repo}/archive/{revision}",
    revisionPointer: "/commit/id",
    listing: { route: "/user/projects", itemsPointer: "/projects", namePointer: "/full_name" },
  };
  const provider = defineAccess({ ...access, repository });
  expect(JSON.parse(accessManifest([provider])).plugins[0].repository).toEqual(repository);
  expect(() =>
    defineAccess({ ...access, repository: { ...repository, archiveRoute: "/{owner}/{repo}" } }),
  ).toThrow();
  expect(() =>
    defineAccess({
      ...access,
      repository: { ...repository, redirectOrigin: "https://unapproved.example" },
    }),
  ).toThrow();
  expect(() =>
    defineAccess({
      ...access,
      repository: { ...repository, listing: { ...repository.listing, route: "/users/{owner}" } },
    }),
  ).toThrow();
  expect(() =>
    defineAccess({
      ...access,
      repository: { ...repository, listing: { ...repository.listing, namePointer: "full_name" } },
    }),
  ).toThrow();
});

test("repository-only providers can declare setup operations without agent tools", () => {
  const plugin = defineHttpPlugin("forge", {
    setup_validate: { project: () => ({ connected: true }) },
  });
  const provider = defineRepositoryTools({
    plugin,
    displayName: "Forge",
    description: "Read repository snapshots.",
  });
  expect(provider.skills).toEqual([]);
  expect(JSON.parse(toolManifest([provider])).providers[0]).toMatchObject({
    operations: ["setup_validate"],
    tools: [],
  });
});
