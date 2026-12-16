import { expect, test } from "bun:test";
import plugin from "./index";
import tools from "./tools";

const now = Date.parse("2026-12-01T15:30:00Z");
const resource = { org: "shops", project: "checkout", project_id: "21", environment: "prod" };
const issue = {
  id: "345",
  project: { slug: "checkout", id: "21" },
  title: "TimeoutError: private@example.com",
  count: "7",
  lifetime: { count: "546" },
  permalink: "https://wrong.invalid",
};
const run = (operation: string, args: Record<string, unknown>, results: unknown[] = []) =>
  plugin.run({ operation, args, resource, now, results });
const envelope = (value: unknown) => ({
  jsonrpc: "2.0",
  id: 1,
  result: { content: [{ type: "text", text: JSON.stringify(value) }] },
});

test("scoped issues request one short window and expose only five generic categories", () => {
  const args = { minutes: 25 };
  expect(run("issues", args)).toEqual({
    call: {
      operation: "issues",
      params: { org: "shops" },
      query: {
        project: "21",
        environment: "prod",
        start: "2026-12-01T15:05:00Z",
        end: "2026-12-01T15:30:00Z",
        query: "",
        sort: "date",
        limit: 5,
      },
      body: null,
    },
  });
  const result = run("issues", args, [Array(8).fill(issue)]);
  if (!("done" in result)) throw new Error("expected evidence");
  const output = tools.tools.find((t) => t.name === "list_issues")!.output!.parse(result.done.data);
  expect(output.issues).toEqual(
    Array(5).fill({
      id: "345",
      title: "Timeout",
      count: "7",
      citation: "https://shops.sentry.io/issues/345/?project=21&environment=prod",
    }),
  );
});

test("wrong targets, invalid counts and malformed identifiers fail closed", () => {
  for (const bad of [
    { project: { slug: "checkout", id: "45" } },
    { project: { slug: "api", id: "21" } },
    { id: "../../admin" },
    { id: "0345" },
    { id: "18446744073709551616" },
    { environment: "dev" },
    ...[null, undefined, "-1", "+7", "18446744073709551616", 7.5].map((count) => ({ count })),
  ]) {
    expect(() => run("issues", { minutes: 10 }, [[{ ...issue, ...bad }]])).toThrow();
  }
  for (const after of ["01:0", "0:01", "0:2001", "2:0"])
    expect(() => run("projects", { after })).toThrow();
  expect(() => run("details", { issue_id: "345" }, [{ ...issue, environment: "dev" }])).toThrow();
  expect(() =>
    run("events", { minutes: 30, query: "" }, [{ data: [{ environment: "dev" }] }]),
  ).toThrow();
});

test("verification pins the stable ID and requires environment and issue access", () => {
  const input = { operation: "verify", resource: {}, args: resource, now };
  const project = { slug: "checkout", organization: { slug: "shops" }, id: "21" };
  for (const wrong of [
    { ...project, id: "22" },
    { ...project, organization: { slug: "other" } },
  ]) {
    expect(() => plugin.run({ ...input, results: [wrong] })).toThrow();
  }
  expect(() => plugin.run({ ...input, results: [project, { name: "other" }] })).toThrow();
  expect(plugin.run({ ...input, results: [project, { name: "prod" }] })).toMatchObject({
    call: { operation: "issues" },
  });
  expect(plugin.run({ ...input, results: [project, { name: "prod" }, []] })).toEqual({
    done: { data: { project_id: "21" }, link: "" },
  });
});

test("setup returns ambiguous choices before testing a complete target", () => {
  const input = { operation: "configure", resource: {}, now, args: {} };
  const orgs = envelope({ organizations: [{ slug: "shops" }], hasMore: false, nextCursor: null });
  const projects = envelope({
    projects: [{ slug: "checkout" }, { slug: "billing" }],
    hasMore: false,
    nextCursor: null,
  });
  expect(plugin.run({ ...input, results: [orgs, projects] })).toEqual({
    done: {
      data: { choose: "project", options: ["billing", "checkout"], scope: { org: "shops" } },
      link: "",
    },
  });
  expect(
    plugin.run({ ...input, args: { target: "all" }, results: [orgs, projects] }),
  ).toMatchObject({ done: { data: { project_id: "*" } } });
  expect(() =>
    plugin.run({ ...input, args: { target: "all", project: "checkout" }, results: [] }),
  ).toThrow();
  expect(
    plugin.run({
      ...input,
      results: [
        orgs,
        envelope({ projects: [{ slug: "checkout" }], hasMore: false, nextCursor: null }),
        [{ name: "prod" }],
        { slug: "checkout", id: "21", organization: { slug: "shops" } },
        { name: "prod" },
        [],
      ],
    }),
  ).toEqual({ done: { data: resource, link: "" } });
});

test("directory pagination reuses only the bounded cursor, never the supplied URL", () => {
  const cursor = "a".repeat(511) + "=";
  const page = (nextCursor: unknown) =>
    plugin.run({
      operation: "configure",
      resource: {},
      now,
      args: {},
      results: [envelope({ organizations: [], hasMore: true, nextCursor })],
    });
  expect(page(cursor)).toMatchObject({
    call: {
      operation: "organizations",
      params: {},
      query: {},
      body: { params: { name: "find_organizations", arguments: { cursor } } },
    },
  });
  for (const bad of [null, "", cursor + "x", "bad\u0000cursor", 4])
    expect(() => page(bad)).toThrow();
});

test("generated setup projects only the next cursor from the MCP response", () => {
  const page = (value: unknown) =>
    plugin.run({
      operation: "setup_organizations",
      args: {},
      results: [envelope(value)],
    });
  expect(
    page({ organizations: [{ slug: "northstar" }], hasMore: true, nextCursor: "next=" }),
  ).toEqual({
    done: {
      data: {
        items: [{ slug: "northstar", name: "northstar" }],
        complete: false,
        cursor: "next=",
      },
      link: "",
    },
  });
  expect(() => page({ organizations: [], hasMore: true, nextCursor: null })).toThrow();
});

const version = "checkout@1.2.3";
const finished = "2026-12-01T14:00:00Z";
const deploy = { environment: "prod", dateFinished: finished };
const release = {
  version,
  lastCommit: { id: "abc1234", repository: { name: "shops/checkout" } },
  lastDeploy: deploy,
  commitCount: 2,
  dateReleased: finished,
};

test("release evidence binds the repository and hides out-of-scope deploys", () => {
  const step = run("release", { version }, [release]);
  if (!("done" in step)) throw new Error("expected release");
  expect(
    tools.tools.find((t) => t.name === "get_release")!.output!.parse(step.done.data),
  ).toMatchObject({
    version,
    last_commit: { sha: "abc1234", repository: "shops/checkout" },
    revision_unknown: false,
    last_deploy: { environment: "prod", finished },
    commit_count: 2,
    released: finished,
  });
  const missing = { version, lastCommit: null, lastDeploy: { environment: "dev" } };
  expect(run("release", { version }, [missing])).toMatchObject({
    done: { data: { last_commit: null, revision_unknown: true, last_deploy: null } },
  });
});

test("verify the project release before reading and filtering organization deploys", () => {
  const args = { version };
  expect(run("deploys", args)).toMatchObject({
    call: { operation: "release", params: { org: "shops", project: "checkout", version } },
  });
  for (const bad of [null, { detail: "unavailable" }, { version: "other" }])
    expect(() => run("deploys", args, [bad])).toThrow();
  expect(run("deploys", args, [release])).toMatchObject({
    call: { operation: "deploys", params: { org: "shops", version } },
  });
  const dev = { environment: "dev", dateFinished: finished };
  const rows = [dev, ...Array(12).fill(deploy)];
  expect(run("deploys", args, [release, rows])).toMatchObject({
    done: {
      data: {
        deploys: Array(10).fill({ environment: "prod", started: null, finished }),
        deployment_unknown: false,
      },
    },
  });
  for (const empty of [[], [dev]])
    expect(run("deploys", args, [release, empty])).toMatchObject({
      done: { data: { deploys: [], deployment_unknown: true } },
    });
});

test("all-project release reads resolve the chosen project first", () => {
  const input = {
    operation: "deploys",
    args: { project: "shops/checkout", version },
    resource: { project_id: "*" },
    now,
  };
  expect(plugin.run({ ...input, results: [] })).toMatchObject({ call: { operation: "resolve" } });
  const target = { slug: "checkout", organization: { slug: "shops" }, id: "21" };
  expect(
    plugin.run({ ...input, results: [target, release, [deploy, { environment: "dev" }]] }),
  ).toMatchObject({
    done: { data: { deploys: [{ environment: "prod" }, { environment: "dev" }] } },
  });
});
