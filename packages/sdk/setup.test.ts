import { expect, test } from "bun:test";
import { resolve } from "node:path";
import { auth, authManifest } from "./auth";
import {
  defineSetup,
  field,
  section,
  operationRefs,
  setupManifest,
  setupRevision,
  source,
  SETUP_MANIFEST_VERSION,
} from "./setup";
import { parseOperationKey, operationKey } from "./identity";
import { authForms, formsOf } from "./auth-discovery";
import sample, { key } from "./fixtures/setup/setup";
import github from "./fixtures/setup/github";
import plugin from "./fixtures/setup/index";
import options from "./fixtures/setup/options.json";
import { installation, user } from "../../plugins/github/auth";

// A legacy-style OAuth app registration: comma-separated scopes, an extra
// authorize parameter and no PKCE.
const legacy = auth.oauth2({
  id: "legacy_app",
  provider: "legacy",
  label: "Legacy OAuth",
  authorizationUrl: "https://legacy.example.org/oauth/authorize",
  tokenUrl: "https://api.legacy.example.org/oauth/token",
  scopes: ["read"],
  writeScopes: ["write"],
  separator: ",",
  params: { actor: "app" },
  pkce: false,
});

const dir = import.meta.dir;
const root = resolve(dir, "../..");
const manifest = () => JSON.parse(setupManifest([sample, github]));
const entry = (id: string) => manifest().plugins.find((p: any) => p.id === id);

test("the checked-in fixture manifest matches the build output byte for byte", async () => {
  const out = `${Bun.env.TMPDIR ?? "/tmp"}/hoot-setup-fixtures-${process.pid}.json`;
  const run = Bun.spawnSync(["bun", "packages/sdk/setup-build.ts", out, "--fixtures"], {
    cwd: root,
  });
  expect(run.exitCode).toBe(0);
  const built = await Bun.file(out).text();
  expect(built).toBe(await Bun.file(`${dir}/fixtures/setup/manifest.json`).text());
  // Input order never changes the output.
  expect(setupManifest([github, sample])).toBe(built);
  expect(setupManifest([sample, github])).toBe(built);
});

test("bundled plugins produce an empty, valid manifest until they declare setup.ts", async () => {
  const out = `${Bun.env.TMPDIR ?? "/tmp"}/hoot-setup-${process.pid}.json`;
  const run = Bun.spawnSync(["bun", "packages/sdk/setup-build.ts", out], { cwd: root });
  expect(run.exitCode).toBe(0);
  const parsed = await Bun.file(out).json();
  expect(parsed.version).toBe(SETUP_MANIFEST_VERSION);
  expect(Array.isArray(parsed.plugins)).toBe(true);
});

test("the sample plugin describes an API key, a dependent repository dropdown and autoCreatePR", () => {
  const p = entry("sample_agent");
  expect(p.display_name).toBe("Sample Agent");
  expect(p.category).toBe("agents");
  expect(p.auth).toEqual([
    {
      id: "sample_agent_key",
      kind: "apiKey",
      label: "Sample Agent API key",
      description: "A scoped key. Hoot stores it encrypted and never shows it again.",
      fields: [{ name: "api_key", label: "API key", kind: "secret", max_bytes: 512 }],
    },
  ]);
  expect(p.sections.map((s: any) => s.id)).toEqual(["target", "behavior", "access"]);
  const fields = Object.fromEntries(
    p.sections.flatMap((s: any) => s.fields).map((f: any) => [f.id, f]),
  );
  expect(fields.repository).toEqual({
    id: "repository",
    kind: "dynamicSelect",
    label: "Repository",
    help: "Search repositories the key can reach.",
    required: true,
    source: "repositories",
    inputs: { organization: "organization" },
    multiple: false,
  });
  expect(fields.autoCreatePR).toEqual({
    id: "autoCreatePR",
    kind: "boolean",
    label: "Open a pull request when a task finishes",
    required: false,
    default: false,
  });
  expect(fields.prTitlePrefix.visible_when).toEqual({ field: "autoCreatePR", equals: true });
  expect(fields.channel).toMatchObject({ source: "slack_channels", host: true, inputs: {} });
  expect(fields.webhookSecret).not.toHaveProperty("default");
  expect(p.sources.find((s: any) => s.id === "repositories")).toEqual({
    id: "repositories",
    operation: "repositories",
    inputs: ["organization"],
    search: true,
    page_size: 25,
    item: { value: "full_name", label: "full_name", detail: "description" },
    value_pattern: "[A-Za-z0-9_.-]{1,39}/[A-Za-z0-9_.-]{1,100}",
  });
  expect(p.actions.map((a: any) => a.id)).toEqual(["connect", "test", "rotate", "disconnect"]);
  expect(p.actions[1]).toEqual({ id: "test", operation: "account", label: "Test connection" });
});

test("existing OAuth, GitHub App and file declarations carry over unchanged", () => {
  const p = entry("github");
  expect(p.auth.map((a: any) => [a.id, a.kind])).toEqual([
    ["github_app", "githubApp"],
    ["github_oauth", "oauth2"],
  ]);
  expect(p.auth[0].fields).toEqual(installation.fields);
  expect(p.auth[1].fields).toEqual(user.fields);
  // auth.json is unchanged for the host: same forms, same order, no API keys yet.
  expect(JSON.parse(authManifest([legacy, user, installation])).map((f: any) => f.id)).toEqual([
    "legacy_app",
    "github_oauth",
    "github_app",
  ]);
});

test("the manifest holds no endpoints, scopes, code, markup or values", () => {
  const text = setupManifest([sample, github]);
  for (const banned of [
    "authorization_url",
    "token_url",
    "scopes",
    "https:",
    "<",
    "=>",
    "function",
  ])
    expect(text).not.toContain(banned);
  const p = entry("github");
  expect(Object.keys(p.auth[1]).sort()).toEqual(["fields", "id", "kind", "label"]);
});

test("option exchanges match the sample planner and the source contract", () => {
  const sources = Object.fromEntries(entry("sample_agent").sources.map((s: any) => [s.id, s]));
  for (const x of options.exchanges) {
    const s = sources[x.source];
    const step = plugin.run({ operation: s.operation, args: x.args, results: [] }) as any;
    expect(step.read.operation).toBe(s.operation);
    expect(step.read.options.limit).toBe(x.args.limit);
    const done = plugin.run({ operation: s.operation, args: x.args, results: [x.result] }) as any;
    expect(done.done.data).toEqual(x.result);
    const valid = new RegExp(`^(?:${s.value_pattern ?? ".+"})$`, "u");
    const shown = (x.result.items as any[])
      .filter((item) => typeof item[s.item.value] === "string" && valid.test(item[s.item.value]))
      .map((item) => ({
        value: item[s.item.value],
        label: item[s.item.label],
        ...(s.item.detail && item[s.item.detail] ? { detail: item[s.item.detail] } : {}),
      }));
    expect(shown).toEqual(x.options);
  }
});

test("apiKey forms are write-only secrets with bounded size", () => {
  expect(key.auth).toEqual({ kind: "apiKey" });
  expect(key.fields).toEqual([
    { name: "api_key", label: "API key", kind: "secret", max_bytes: 512 },
  ]);
  const form = auth.apiKey({ id: "x", provider: "x", label: "X", keyLabel: "Token" });
  expect(form.fields[0]).toEqual({
    name: "api_key",
    label: "Token",
    kind: "secret",
    max_bytes: 4096,
  });
  for (const maxBytes of [0, 15, 8193, 1.5])
    expect(() => auth.apiKey({ id: "x", provider: "x", label: "X", maxBytes })).toThrow();
  expect(() => auth.apiKey({ id: "x", provider: "x", label: "X", keyLabel: "" })).toThrow();
  expect(() => auth.apiKey({ id: "X!", provider: "x", label: "X" })).toThrow();
});

// Spawning tsc takes several seconds on a cold or busy runner.
test("the type fixture compiles under tsc --strict with every expected error", () => {
  const run = Bun.spawnSync(
    [
      `${dir}/node_modules/.bin/tsc`,
      "--noEmit",
      "--strict",
      "--target",
      "ES2022",
      "--module",
      "NodeNext",
      "--skipLibCheck",
      "fixtures/setup/types.ts",
    ],
    { cwd: dir },
  );
  expect(run.stdout.toString() + run.stderr.toString()).toBe("");
  expect(run.exitCode).toBe(0);
}, 30_000);

// ---------------------------------------------------------------------------
// Invalid declarations

const planner = { id: "bad", operations: ["account", "orgs", "repos"] as const };
const apiKey = auth.apiKey({ id: "bad_key", provider: "bad", label: "Bad key" });
const base = {
  plugin: planner,
  displayName: "Bad",
  summary: "Bad fixture.",
  guide: ["Paste a key."],
  auth: [apiKey],
};
const fields = (...f: any[]) => ({
  ...base,
  sections: [section({ id: "main", title: "Main", fields: f })],
});
const sources = {
  orgs: source({ operation: "orgs", item: { value: "id", label: "name" } }),
  repos: source({ operation: "repos", inputs: ["org"], item: { value: "id", label: "name" } }),
};
const t = (id: string, extra: object = {}) => field.text({ id, label: id, ...extra });
const bad = (options: any) => () => defineSetup(options);

test("notification setup is declarative and names an operation, not a URL", () => {
  const notificationSetup = {
    protocol: "paws_project_webhook_v1",
    originOperation: "account",
    title: "Queue updates",
    description: "Receive workflow updates.",
    instructions: "Paste the code from Queue.",
  } as const;
  const setup = defineSetup({ ...base, notificationSetup });
  expect(setup.entry.notification_setup).toEqual({
    protocol: "paws_project_webhook_v1",
    origin_operation: "account",
    title: "Queue updates",
    description: "Receive workflow updates.",
    instructions: "Paste the code from Queue.",
  });
  for (const invalid of [
    { ...notificationSetup, originOperation: "unreviewed" },
    { ...notificationSetup, url: "https://unreviewed.example" },
    { ...notificationSetup, protocol: "custom_script" },
    { ...notificationSetup, title: "<b>unsafe</b>" },
  ])
    expect(bad({ ...base, notificationSetup: invalid })).toThrow();
});

test("setup carries only bounded inline path icons", () => {
  const icon = { path: "M2 2H22V22H2Z", color: "#7c3aed" };
  const setup = defineSetup({ ...base, icon });
  expect(setup.entry.icon).toEqual(icon);
  expect(setup.entry.revision).not.toEqual(defineSetup(base).entry.revision);
  expect(defineSetup(base).entry).not.toHaveProperty("icon");
  for (const invalid of [
    null,
    "https://example.org/icon.svg",
    { ...icon, path: "<svg/>" },
    { ...icon, path: "M" + "0".repeat(4096) },
    { ...icon, color: "url(https://example.org)" },
    { ...icon, href: "link" },
  ]) {
    expect(bad({ ...base, icon: invalid })).toThrow();
  }
});
test("a minimal valid declaration passes", () => {
  expect(defineSetup(fields(t("a"))).id).toBe("bad");
  expect(defineSetup(base).entry.actions).toHaveLength(2);
});

test.each([
  ["duplicate field ids", fields(t("a"), t("a"))],
  [
    "duplicate field ids across sections",
    {
      ...base,
      sections: [
        section({ id: "x", title: "X", fields: [t("a")] }),
        section({ id: "y", title: "Y", fields: [t("a")] }),
      ],
    },
  ],
  [
    "duplicate section ids",
    {
      ...base,
      sections: [
        section({ id: "x", title: "X", fields: [t("a")] }),
        section({ id: "x", title: "X", fields: [t("b")] }),
      ],
    },
  ],
  ["duplicate auth choices", { ...base, auth: [apiKey, apiKey] }],
  ["an auth choice for another provider", { ...base, auth: [legacy] }],
  ["an unsupported field kind", fields({ kind: "color", id: "c", label: "C" })],
  ["an unsupported field property", fields(t("a", { component: "Picker" }))],
  ["an unsupported top-level property", { ...base, html: "<b>x</b>" }],
  ["a function value", fields(t("a", { default: () => "x" }))],
  ["a secret default", fields(field.secret({ id: "s", label: "S", default: "hunter2" } as any))],
  [
    "a file default",
    fields(field.file({ id: "f", label: "F", accept: [".pem"], maxBytes: 9, default: "x" } as any)),
  ],
  [
    "a dynamic select default",
    {
      ...fields(field.dynamicSelect({ id: "o", label: "O", source: "orgs", default: "a" } as any)),
      sources,
    },
  ],
  [
    "a default multiple select",
    fields(
      field.select({
        id: "s",
        label: "S",
        choices: [{ value: "a", label: "A" }],
        multiple: true,
        default: "a",
      }),
    ),
  ],
  [
    "a select default outside its choices",
    fields(
      field.select({ id: "s", label: "S", choices: [{ value: "a", label: "A" }], default: "b" }),
    ),
  ],
  [
    "duplicate select choices",
    fields(
      field.select({
        id: "s",
        label: "S",
        choices: [
          { value: "a", label: "A" },
          { value: "a", label: "B" },
        ],
      }),
    ),
  ],
  ["a text default violating its pattern", fields(t("a", { pattern: "[a-z]+", default: "ABC" }))],
  ["a text default above maxLength", fields(t("a", { maxLength: 2, default: "abc" }))],
  [
    "a number default out of range",
    fields(field.number({ id: "n", label: "N", min: 1, max: 5, default: 6 })),
  ],
  [
    "a fractional integer default",
    fields(field.number({ id: "n", label: "N", min: 1, max: 5, integer: true, default: 1.5 })),
  ],
  ["inverted number bounds", fields(field.number({ id: "n", label: "N", min: 5, max: 1 }))],
  ["a lookahead pattern", fields(t("a", { pattern: "(?=a)a" }))],
  ["a backreference pattern", fields(t("a", { pattern: "(a)\\1" }))],
  ["an invalid pattern", fields(t("a", { pattern: "[" }))],
  [
    "a file without extensions",
    fields(field.file({ id: "f", label: "F", accept: ["pem"], maxBytes: 9 })),
  ],
  [
    "an oversized file",
    fields(field.file({ id: "f", label: "F", accept: [".pem"], maxBytes: 2_000_000 })),
  ],
  ["an unknown source", fields(field.dynamicSelect({ id: "o", label: "O", source: "missing" }))],
  [
    "a source on an unknown operation",
    { ...base, sources: { x: { operation: "launch", item: { value: "id", label: "id" } } } },
  ],
  [
    "a plugin source named like a host source",
    { ...base, sources: { slack_channels: sources.orgs } },
  ],
  [
    "a source input named cursor",
    {
      ...base,
      sources: {
        x: source({ operation: "orgs", inputs: ["cursor"], item: { value: "id", label: "id" } }),
      },
    },
  ],
  [
    "missing source input bindings",
    { ...fields(field.dynamicSelect({ id: "r", label: "R", source: "repos" })), sources },
  ],
  [
    "extra source input bindings",
    {
      ...fields(
        t("o"),
        field.dynamicSelect({ id: "r", label: "R", source: "orgs", inputs: { org: "o" } }),
      ),
      sources,
    },
  ],
  [
    "an input bound to an unknown field",
    {
      ...fields(
        field.dynamicSelect({ id: "r", label: "R", source: "repos", inputs: { org: "missing" } }),
      ),
      sources,
    },
  ],
  [
    "an input bound to a secret",
    {
      ...fields(
        field.secret({ id: "s", label: "S" }),
        field.dynamicSelect({ id: "r", label: "R", source: "repos", inputs: { org: "s" } }),
      ),
      sources,
    },
  ],
  [
    "a condition on an unknown field",
    fields(t("a", { visibleWhen: { field: "missing", equals: "x" } })),
  ],
  [
    "a condition on a secret",
    fields(
      field.secret({ id: "s", label: "S" }),
      t("a", { visibleWhen: { field: "s", equals: "x" } }),
    ),
  ],
  [
    "a condition value outside the choices",
    fields(
      field.select({ id: "s", label: "S", choices: [{ value: "a", label: "A" }] }),
      t("a", { visibleWhen: { field: "s", equals: "b" } }),
    ),
  ],
  [
    "a boolean condition with a string",
    fields(
      field.boolean({ id: "b", label: "B" }),
      t("a", { visibleWhen: { field: "b", equals: "true" } }),
    ),
  ],
  ["a condition on an unknown auth choice", fields(t("a", { visibleWhen: { auth: ["missing"] } }))],
  ["a self dependency", fields(t("a", { visibleWhen: { field: "a", equals: "x" } }))],
  [
    "a visibility cycle",
    fields(
      t("a", { visibleWhen: { field: "b", equals: "x" } }),
      t("b", { visibleWhen: { field: "a", equals: "x" } }),
    ),
  ],
  [
    "a cycle through source inputs",
    {
      ...fields(
        field.dynamicSelect({ id: "r", label: "R", source: "repos", inputs: { org: "o" } }),
        field.dynamicSelect({ id: "o", label: "O", source: "repos", inputs: { org: "r" } }),
      ),
      sources,
    },
  ],
  ["markup in help", fields(t("a", { help: "<img src=x onerror=alert(1)>" }))],
  ["a URL in the guide", { ...base, guide: ["Open https://example.org/keys"] }],
  ["a javascript: link", { ...base, summary: "javascript:alert(1)" }],
  ["control characters in a label", fields(t("a", { label: "A\u0007" }))],
  ["an empty guide", { ...base, guide: [] }],
  ["an unknown category", { ...base, category: "games" }],
  ["a field id with dashes", fields(t("auto-create"))],
  ["no auth and no fields", { ...base, auth: [] }],
  [
    "a test action on an unknown operation",
    { ...base, actions: { test: { operation: "launch" } } },
  ],
  ["rotate without secrets", { ...fields(t("a")), auth: [], actions: { rotate: {} } }],
  ["connect without auth", { ...fields(t("a")), auth: [], actions: { connect: {} } }],
  [
    "a hand-built auth field with extra keys",
    { ...base, auth: [{ ...apiKey, fields: [{ ...apiKey.fields[0], token_url: "x" }] }] },
  ],
  ["a hand-built auth form with markup", { ...base, auth: [{ ...apiKey, label: "<b>Key</b>" }] }],
  ["a planner without operations", { ...base, plugin: { id: "bad" } }],
])("rejects %s", (_, options) => {
  expect(bad(options)).toThrow(/Invalid setup declaration/);
});

test("setupManifest accepts only validated, unique declarations", () => {
  expect(() => setupManifest([sample, sample])).toThrow(/duplicate plugin/);
  expect(() => setupManifest([{ id: "x", entry: { id: "x" } }])).toThrow(/defineSetup/);
  expect(JSON.parse(setupManifest([])).plugins).toEqual([]);
});

test("each entry has a deterministic revision that changes with the schema", () => {
  const sampleEntry = entry("sample_agent");
  expect(sampleEntry.revision).toMatch(/^[0-9a-f]{64}$/);
  expect(setupRevision(sampleEntry)).toBe(sampleEntry.revision);
  expect(entry("github").revision).not.toBe(sampleEntry.revision);
  const edited = { ...sampleEntry, summary: `${sampleEntry.summary} Edited.` };
  expect(setupRevision(edited)).not.toBe(sampleEntry.revision);
  // A forged or edited entry no longer matches its revision.
  const forged = Object.freeze({ id: "sample_agent", entry: Object.freeze(edited) });
  expect(() => setupManifest([forged])).toThrow(/defineSetup/);
});

test("option sources and tests reference planner operations like tool calls do", () => {
  const sampleEntry = entry("sample_agent");
  const refs = operationRefs(sampleEntry);
  expect(refs).toEqual(
    ["account", "organizations", "repositories"].map((operation) => ({
      plugin: "sample_agent",
      revision: sampleEntry.revision,
      operation,
    })),
  );
  for (const ref of refs) {
    expect(plugin.operations).toContain(ref.operation);
    expect(parseOperationKey(operationKey(ref.plugin, ref.operation))).toEqual({
      plugin: ref.plugin,
      operation: ref.operation,
    });
  }
  expect(operationRefs(entry("github"))).toEqual([]);
});

test("credential forms are discovered from reviewed plugins/<id>/auth.ts files", async () => {
  const forms = await authForms();
  expect(forms.map((f) => f.id)).toEqual(["github_oauth", "github_app"]);
  expect(forms).toContain(user);
  expect(forms).toContain(installation);
  // The build script writes exactly what discovery finds.
  const out = `${Bun.env.TMPDIR ?? "/tmp"}/hoot-auth-${process.pid}.json`;
  const run = Bun.spawnSync(["bun", "packages/sdk/auth-build.ts", out], { cwd: root });
  expect(run.exitCode).toBe(0);
  expect(await Bun.file(out).text()).toBe(authManifest(forms));
});

test("auth discovery rejects missing, foreign and unlisted forms", () => {
  const sampleKey = auth.apiKey({ id: "s_key", provider: "s", label: "S key" });
  const other = auth.apiKey({ id: "o_key", provider: "s", label: "O key" });
  expect(formsOf("p", "s", { default: sampleKey })).toEqual([sampleKey]);
  expect(formsOf("p", "s", { default: [other, sampleKey], other, sampleKey })).toEqual([
    other,
    sampleKey,
  ]);
  expect(() => formsOf("p", "s", {})).toThrow(/default-export/);
  expect(() => formsOf("p", "s", { default: [] })).toThrow(/default-export/);
  expect(() => formsOf("p", "s", { default: { id: "x" } })).toThrow(/default-export/);
  expect(() => formsOf("p", "t", { default: sampleKey })).toThrow(/expected t/);
  expect(() => formsOf("p", "s", { default: sampleKey, other })).toThrow(/does not list it/);
});
