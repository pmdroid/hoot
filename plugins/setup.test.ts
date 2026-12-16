// Parity checks for the bundled providers' Apps declarations (PAS-3918). Each
// case below is one row of the parity matrix in docs/apps.md: what the legacy
// setup screen offered, and the SDK declaration that now carries it. The
// option sources and connection tests are replayed against each planner with
// recorded provider responses, the same way the Rust settings host runs them.
import { expect, test } from "bun:test";
import { operationRefs, type PluginSetup } from "../packages/sdk/setup";
import datadog from "./datadog/setup";
import github from "./github/setup";
import linear from "./linear/setup";
import sentry from "./sentry/setup";
import datadogPlanner from "./datadog/index";
import githubPlanner from "./github/index";
import linearPlanner from "./linear/index";
import sentryPlanner from "./sentry/index";
import linearOAuth from "./linear/auth";
import { installation, user } from "./github/auth";

type Entry = Record<string, any>;
const entry = (setup: PluginSetup) => setup.entry as Entry;
const fields = (setup: PluginSetup): Entry[] =>
  entry(setup).sections.flatMap((s: Entry) => s.fields);
const field = (setup: PluginSetup, id: string) => fields(setup).find((f) => f.id === id)!;
const auth = (setup: PluginSetup) => entry(setup).auth.map((a: Entry) => [a.id, a.kind]);
const action = (setup: PluginSetup, id: string) =>
  entry(setup).actions.find((a: Entry) => a.id === id);

/** Plan, then project one recorded response, as the settings host does. */
function read(planner: any, operation: string, args: Entry, response: unknown) {
  const step = planner.run({ operation, args, results: [] });
  if (step.call) expect(Object.keys(step)).toEqual(["call"]);
  else expect(Object.keys(step)).toEqual(["read"]);
  expect((step.call ?? step.read).operation).toBe(operation);
  const done = planner.run({ operation, args, results: [response] });
  expect(done.done.link).toBe("");
  return { options: step.read?.options, data: done.done.data };
}

test("every bundled provider declares its Apps entry from the SDK", () => {
  expect([datadog, github, linear, sentry].map((s) => s.id)).toEqual([
    "datadog",
    "github",
    "linear",
    "sentry",
  ]);
  for (const setup of [datadog, github, linear, sentry]) {
    for (const ref of operationRefs(setup.entry))
      expect(
        (
          {
            datadog: datadogPlanner,
            github: githubPlanner,
            linear: linearPlanner,
            sentry: sentryPlanner,
          } as Entry
        )[setup.id].operations,
      ).toContain(ref.operation);
    expect(action(setup, "disconnect").confirm).toBeString();
    expect(action(setup, "rotate")).toBeDefined();
  }
});

test("Datadog and Sentry declare their plugin icons", () => {
  expect(entry(datadog).icon).toEqual({
    path: expect.stringContaining("M19.57 17.04"),
    color: "#632CA6",
  });
  expect(entry(sentry).icon).toEqual({
    path: expect.stringContaining("M13.91 2.505"),
    color: "#362D59",
  });
});

test("Linear keeps OAuth, the API key path and write consent", () => {
  expect(entry(linear).icon).toEqual({
    path: expect.stringContaining("M2.886 4.18"),
    color: "#5E6AD2",
  });
  expect(auth(linear)).toEqual([
    ["linear", "oauth2"],
    ["linear_api_key", "apiKey"],
  ]);
  // The OAuth choice is the existing auth.ts form, so grants and the callback carry over.
  expect(entry(linear).auth[0].label).toBe(linearOAuth.label);
  expect(field(linear, "writes")).toMatchObject({
    kind: "boolean",
    default: false,
    visible_when: { auth: ["linear"] },
  });
  expect(field(linear, "writeKey")).toMatchObject({
    kind: "secret",
    required: false,
    visible_when: { auth: ["linear_api_key"] },
  });
  expect(action(linear, "test").operation).toBe("setup_teams");
});

test("Linear team discovery pages through the saved grant", () => {
  const team = { id: "3f2b8a1e-5c6d-4e7f-8a9b-0c1d2e3f4a5b", name: "Platform", key: "PLT" };
  const first = read(
    linearPlanner,
    "setup_teams",
    { limit: 50 },
    {
      teams: { nodes: [team], pageInfo: { hasNextPage: true, endCursor: "c2" } },
    },
  );
  expect(first.options).toEqual({ limit: 50 });
  expect(first.data).toEqual({ items: [team], cursor: "c2" });
  const last = read(
    linearPlanner,
    "setup_teams",
    { limit: 50, cursor: "c2" },
    {
      teams: { nodes: [], pageInfo: { hasNextPage: false, endCursor: null } },
    },
  );
  expect(last.options).toEqual({ limit: 50, after: "c2" });
  expect(last.data).toEqual({ items: [] });
  expect(() =>
    read(
      linearPlanner,
      "setup_teams",
      {},
      {
        teams: { nodes: [{ ...team, id: "not-a-uuid" }], pageInfo: { hasNextPage: false } },
      },
    ),
  ).toThrow();
});

test("GitHub keeps the App with its PEM upload, installation and user OAuth", () => {
  expect(entry(github).icon).toEqual({
    path: expect.stringContaining("M12 .297c-6.63"),
    color: "#181717",
  });
  expect(auth(github)).toEqual([
    ["github_app", "githubApp"],
    ["github_oauth", "oauth2"],
  ]);
  const app = entry(github).auth[0];
  expect(app.label).toBe(installation.label);
  expect(entry(github).auth[1].label).toBe(user.label);
  expect(app.fields.find((f: Entry) => f.kind === "file")).toMatchObject({ accept: ".pem" });
  expect(field(github, "owner")).toMatchObject({
    required: true,
    visible_when: { auth: ["github_oauth"] },
  });
  expect(action(github, "test").operation).toBe("setup_repositories");
});

test("GitHub repository access lists what the installation reaches", () => {
  const repositories = [
    { full_name: "acme/api", description: "Public API", private: true, owner: { id: 1 } },
    { full_name: "acme/web", description: null },
  ];
  const { options, data } = read(
    githubPlanner,
    "setup_repositories",
    { limit: 2 },
    {
      repositories,
    },
  );
  expect(options).toEqual({ limit: 2 });
  expect(data).toEqual({
    items: [
      { full_name: "acme/api", description: "Public API" },
      { full_name: "acme/web", description: null },
    ],
    cursor: "2",
  });
  expect(
    read(githubPlanner, "setup_repositories", { limit: 2, cursor: "2" }, { repositories: [] })
      .options,
  ).toEqual({ limit: 2, page: 2 });
});

test("Datadog keeps the site and both keys, with no monitor ID", () => {
  expect(auth(datadog)).toEqual([["datadog_api_key", "apiKey"]]);
  expect(field(datadog, "site")).toMatchObject({
    kind: "select",
    required: true,
    default: "datadoghq.com",
  });
  expect(
    field(datadog, "site")
      .choices.map((c: Entry) => c.value)
      .sort(),
  ).toEqual([
    "ap1.datadoghq.com",
    "ap2.datadoghq.com",
    "datadoghq.com",
    "datadoghq.eu",
    "us3.datadoghq.com",
    "us5.datadoghq.com",
  ]);
  expect(field(datadog, "applicationKey")).toMatchObject({ kind: "secret", required: true });
  expect(fields(datadog).map((f) => f.id)).toEqual(["site", "applicationKey"]);
  expect(read(datadogPlanner, "setup_validate", {}, { status: "ok" }).data).toEqual({
    valid: true,
  });
  expect(() => read(datadogPlanner, "setup_validate", {}, { status: "error" })).toThrow();
});

test("Sentry discovers organizations, projects and environments with no required IDs", () => {
  expect(auth(sentry)).toEqual([["sentry_token", "apiKey"]]);
  // Nothing an admin must type: every ID comes from a discovery source.
  for (const f of fields(sentry)) expect(["select", "dynamicSelect"]).toContain(f.kind);
  // All projects needs no choice at all.
  const required = (scope: string) =>
    fields(sentry)
      .filter((f) => f.required)
      .filter((f) => !f.visible_when || f.visible_when.equals === scope)
      .map((f) => f.id);
  expect(required("all")).toEqual(["scope"]);
  expect(required("one")).toEqual(["scope", "project", "environment"]);
  expect(field(sentry, "scope").default).toBe("all");

  const envelope = (value: unknown) => ({
    jsonrpc: "2.0",
    id: 1,
    result: { content: [{ type: "text", text: JSON.stringify(value) }] },
  });
  const orgs = read(
    sentryPlanner,
    "setup_organizations",
    { limit: 50 },
    envelope({
      organizations: [
        { slug: "acme", name: "Acme", id: "1", features: ["x"] },
        { slug: "../evil", name: "Bad" },
      ],
      hasMore: false,
      nextCursor: null,
    }),
  );
  expect(orgs.options).toBeUndefined();
  expect(orgs.data).toEqual({
    items: [{ slug: "acme", name: "acme" }],
    complete: true,
  });

  const projects = read(
    sentryPlanner,
    "setup_projects",
    { organization: "acme", query: "AP", limit: 50 },
    envelope({
      projects: [
        { slug: "api", name: "API" },
        { slug: "web", name: "Web" },
      ],
      hasMore: false,
      nextCursor: null,
    }),
  );
  expect(projects.options).toBeUndefined();
  expect(projects.data).toEqual({
    items: [{ slug: "api", name: "api" }],
    complete: true,
  });

  const environments = read(
    sentryPlanner,
    "setup_environments",
    { organization: "acme", project: "api" },
    [{ name: "production" }, { name: "has space" }, { name: 3 }],
  );
  expect(environments.options).toEqual({ org: "acme", project: "api" });
  expect(environments.data).toEqual({ items: [{ name: "production" }] });
});
