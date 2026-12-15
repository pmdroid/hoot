import { expect, test } from "bun:test";
import { toolManifest } from "../../packages/sdk/tools";
import sentry from "./tools";

const byName = Object.fromEntries(sentry.tools.map((t) => [`sentry_${t.name}`, t]));
const manifest = JSON.parse(toolManifest([sentry])).providers[0];

test("declares the public Sentry tools on the existing handlers", () => {
  expect(Object.keys(byName).sort()).toEqual([
    "sentry_get_issue",
    "sentry_get_release",
    "sentry_get_stack_trace",
    "sentry_list_deploys",
    "sentry_list_environments",
    "sentry_list_issues",
    "sentry_list_project_issues",
    "sentry_list_projects",
    "sentry_list_releases",
    "sentry_list_releases_range",
    "sentry_search_events",
    "sentry_search_events_range",
  ]);
  for (const t of sentry.tools) {
    expect(sentry.operations).toContain(t.operation);
    expect(t.access).toBe("read");
  }
  // Both issue lookups run the same handler behind distinct host gates.
  expect(byName.sentry_list_issues!.operation).toBe("issues");
  expect(byName.sentry_list_project_issues!.operation).toBe("issues");
  expect(byName.sentry_list_issues!.capabilities).toEqual(["sentry_fixed"]);
  expect(byName.sentry_list_project_issues!.capabilities).toEqual(["sentry_all"]);
});

test("every example satisfies its own schema", () => {
  for (const t of sentry.tools) expect(t.input.safeParse(t.example).success).toBe(true);
  for (const t of manifest.tools) expect(t.description).toContain("Example arguments: {");
});

test("schemas reject calls the host would refuse", () => {
  const rejects: [string, unknown][] = [
    ["sentry_list_issues", { minutes: 61 }],
    ["sentry_list_issues", { minutes: 5, project: "acme/api" }],
    ["sentry_list_project_issues", { project: "api", environment: "production", minutes: 5 }],
    ["sentry_list_project_issues", { project: "acme/api", minutes: 5 }],
    ["sentry_get_issue", { issue_id: "API-1A3" }],
    ["sentry_get_stack_trace", { issue_id: "1", event_id: "../other" }],
    ["sentry_search_events", { query: "is:unresolved", minutes: 5 }],
    ["sentry_search_events", { query: "", minutes: 1441 }],
    ["sentry_list_releases", { minutes: 43201 }],
    ["sentry_list_releases", { minutes: 60, environment: "production" }],
    ["sentry_list_projects", { after: "next" }],
  ];
  for (const [name, args] of rejects)
    expect([name, byName[name]!.input.safeParse(args).success]).toEqual([name, false]);
});

test("instructions explain discovery, identifiers and windows once", () => {
  const text = sentry.instructions!;
  for (const part of [
    "sentry_list_projects",
    "sentry_list_environments",
    "org/project",
    "Event IDs are 32 hex characters",
    "1 to 60 minutes",
    "Releases apply to the whole project",
  ])
    expect(text).toContain(part);
});

test("group IDs stay exact through the unsigned 64-bit boundary", () => {
  const input = byName.sentry_get_issue!.input;
  for (const [issue_id, valid] of [
    ["18446744073709551615", true],
    ["18446744073709551616", false],
    ["099", false],
    ["0", false],
  ] as const) {
    expect(input.safeParse({ issue_id }).success).toBe(valid);
  }
});

test("release versions must be a single bounded segment", () => {
  for (const tool of [byName.sentry_get_release!, byName.sentry_list_deploys!]) {
    for (const version of ["", ".", "..", "a/b", "a\\b", "a\n", "a".repeat(201)])
      expect(tool.input.safeParse({ version }).success).toBe(false);
    expect(tool.input.safeParse({ version: "a".repeat(200) }).success).toBe(true);
  }
});
