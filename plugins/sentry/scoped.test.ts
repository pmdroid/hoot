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
  const orgs = [{ slug: "shops" }];
  const projects = [{ slug: "checkout" }, { slug: "billing" }];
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
        [projects[0]],
        [{ name: "prod" }],
        { slug: "checkout", id: "21", organization: { slug: "shops" } },
        { name: "prod" },
        [],
      ],
    }),
  ).toEqual({ done: { data: resource, link: "" } });
});

test("directory pagination reuses only the bounded cursor, never the supplied URL", () => {
  const page = (header: string) =>
    plugin.run({
      operation: "configure",
      resource: {},
      now,
      args: {},
      results: [[]],
      links: [header],
    });
  const cursor = "a".repeat(511) + "=";
  for (const quote of ["", '"']) {
    expect(
      page(`<https://wrong.invalid/>; rel=next; results=true; cursor=${quote}${cursor}${quote}`),
    ).toEqual({
      call: { operation: "organizations", params: {}, query: { cursor }, body: null },
    });
  }
  expect(() =>
    page(`<https://wrong.invalid/>; rel=next; results=true; cursor=${cursor}x`),
  ).toThrow();
});

test("generated setup projects only the next cursor from broker Link headers", () => {
  const page = (links: string) =>
    plugin.run({
      operation: "setup_organizations",
      args: {},
      results: [{ rows: [{ slug: "northstar" }], links }],
    });
  expect(
    page(
      '<https://other.invalid/>; rel="previous"; cursor="old",<https://other.invalid/>; rel="next"; results="true"; cursor="next="',
    ),
  ).toEqual({
    done: {
      data: { items: [{ slug: "northstar", name: "northstar" }], complete: true, cursor: "next=" },
      link: "",
    },
  });
  expect(() => page('<https://other.invalid/>; rel="next"; results="true"')).toThrow();
});
