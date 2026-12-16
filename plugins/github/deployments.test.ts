import { expect, test } from "bun:test";
import access from "./access";
import plugin from "./index";
import githubTools from "./tools";
import { mcp } from "./test-mcp";

const membership = {
  repositories: [{ owner: { login: "acme" }, name: "hoot", default_branch: "main" }],
};
const repo = "hoot";
const output = (name: string) => githubTools.tools.find((t) => t.name === name)!.output!;
function run(operation: string, args: Record<string, unknown>, results: unknown[] = []) {
  return plugin.run({
    operation,
    args: { repo, ...args },
    results: [membership, ...results],
    connection: { resource: { owner: "acme" }, mode: "exchange" },
  });
}
function done(operation: string, tool: string, args: Record<string, unknown>, results: unknown[]) {
  const step = run(operation, args, results);
  if (!("done" in step)) throw new Error(`expected ${operation} result`);
  expect(output(tool).safeParse(step.done.data).success).toBe(true);
  return step.done.data as any;
}
function call(operation: string, args: Record<string, unknown>) {
  const step = run(operation, args);
  if (!("call" in step)) throw new Error(`expected ${operation} call`);
  return step.call as any;
}

const sha = "4f0c2a1d9e8b7a6c5d4e3f2a1b0c9d8e7f6a5b4c";
const release = (over: Record<string, unknown> = {}) => ({
  id: 1001,
  tag_name: "v1.2.0",
  name: "Release 1.2.0",
  draft: false,
  prerelease: false,
  created_at: "2026-12-01T00:00:00Z",
  published_at: "2026-12-02T00:00:00Z",
  target_commitish: "main",
  body: "notes",
  assets: [{ id: 9, name: "secret.bin", url: "https://example.test/asset" }],
  ...over,
});

test("releases keep draft, prerelease and published values distinct and page with coverage", () => {
  const first = call("releases", { page: 2 });
  expect(first).toMatchObject({
    operation: "releases",
    params: { owner: "acme", repo },
    query: { per_page: 30, page: 2 },
  });
  const data = done("releases", "list_releases", { page: 2 }, [
    [
      release({
        id: 1,
        tag_name: "v1.0.0-draft",
        name: "Draft",
        draft: true,
        prerelease: false,
        published_at: null,
      }),
      release({
        id: 2,
        tag_name: "v1.1.0-rc1",
        name: "Candidate",
        draft: false,
        prerelease: true,
        published_at: null,
      }),
      release({ id: 3 }),
    ],
  ]);
  expect(data.page).toBe(2);
  expect(data.releases).toHaveLength(3);
  expect(data.releases[0]).toMatchObject({
    id: "1",
    tag: "v1.0.0-draft",
    draft: true,
    prerelease: false,
    published: null,
    target: "main",
  });
  expect(data.releases[1]).toMatchObject({ draft: false, prerelease: true, published: null });
  expect(data.releases[2]).toMatchObject({
    draft: false,
    prerelease: false,
    published: "2026-12-02T00:00:00Z",
  });
  expect(data.partial).toBe(false);
  expect(data.coverage.reason).toBeNull();
  const full = done("releases", "list_releases", {}, [
    Array.from({ length: 30 }, (_, i) => release({ id: i + 1 })),
  ]);
  expect(full.coverage.reason).toBe("more_pages");
});

test("get_release clips and redacts notes and returns no asset fields", () => {
  const data = done("release_tag", "get_release", { tag: "v1.2.0" }, [
    mcp(release({ body: "note ".repeat(220) + "ghp_abcdefghijklmnopqrstuvwxyz1234567890" })),
  ]);
  expect(data.tag).toBe("v1.2.0");
  expect(data.notes).toHaveLength(1000);
  const text = JSON.stringify(data);
  expect(text).not.toContain("secret.bin");
  expect(text).not.toContain("ghp_");
  expect(text).not.toContain("assets");
});

test("resolve_tag reads tags/<tag> for annotated and lightweight tags", () => {
  for (const tagSha of [sha, "a".repeat(40)]) {
    const request = call("tag_commit", { tag: "v1.2.0" });
    expect(request).toMatchObject({
      operation: "tag_commit",
      params: { owner: "acme", repo, ref: "tags/v1.2.0" },
    });
    const data = done("tag_commit", "resolve_tag", { tag: "v1.2.0" }, [
      {
        sha: tagSha,
        commit: { committer: { date: "2026-12-01T00:00:00Z" } },
      },
    ]);
    expect(data).toEqual({
      tag: "v1.2.0",
      sha: tagSha,
      committed: "2026-12-01T00:00:00Z",
    });
  }
});

test("tag names with a slash or .. are rejected before planning", () => {
  for (const tag of ["release/v1.2.0", "v1..2", "../main", ".."]) {
    expect(() => run("release_tag", { tag })).toThrow();
    expect(() => run("tag_commit", { tag })).toThrow();
  }
});

test("release and tag tools plan no deployment operations", () => {
  const planned = [
    ["releases", {}],
    ["release_tag", { tag: "v1.2.0" }],
    ["tag_commit", { tag: "v1.2.0" }],
  ] as const;
  for (const [operation, args] of planned) {
    const step = run(operation, args);
    expect("call" in step).toBe(true);
    if (!("call" in step)) continue;
    expect(step.call.operation).toBe(operation);
    expect(["environments", "deployments", "deployment_statuses"]).not.toContain(
      step.call.operation,
    );
  }
});

const deployment = (id: number, environment: string, commit: string, over = {}) => ({
  id,
  environment,
  sha: commit,
  ref: "main",
  created_at: `2026-12-0${id}T00:00:00Z`,
  updated_at: `2026-12-0${id}T01:00:00Z`,
  ...over,
});

test("deployments filter by environment and page back with more_pages", () => {
  const staging = call("deployments", { environment: "staging", sha, page: 2 });
  expect(staging).toMatchObject({
    operation: "deployments",
    params: { owner: "acme", repo },
    query: { per_page: 30, page: 2, environment: "staging", sha },
  });
  const stagingData = done("deployments", "list_deployments", { environment: "staging" }, [
    [deployment(1, "staging", sha)],
  ]);
  expect(stagingData.deployments).toEqual([
    {
      id: "1",
      environment: "staging",
      sha,
      ref: "main",
      created: "2026-12-01T00:00:00Z",
      updated: "2026-12-01T01:00:00Z",
    },
  ]);
  const production = call("deployments", { environment: "production" });
  expect(production.query).toMatchObject({ per_page: 30, page: 1, environment: "production" });
  const productionData = done("deployments", "list_deployments", { environment: "production" }, [
    [deployment(1, "production", "b".repeat(40))],
  ]);
  expect(productionData.deployments[0]).toMatchObject({
    environment: "production",
    sha: "b".repeat(40),
  });
  expect(productionData.deployments[0].sha).not.toBe(stagingData.deployments[0].sha);

  const full = done("deployments", "list_deployments", {}, [
    Array.from({ length: 30 }, (_, i) => deployment(30 - i, "staging", sha)),
  ]);
  expect(full.partial).toBe(true);
  expect(full.coverage).toMatchObject({ seen: 30, reason: "more_pages" });
});

test("deployment statuses return newest first with success, inactive and pending states", () => {
  const request = call("deployment_statuses", { deployment_id: "123456789" });
  expect(request).toMatchObject({
    operation: "deployment_statuses",
    params: { owner: "acme", repo, deployment_id: "123456789" },
    query: { per_page: 100 },
  });
  const data = done(
    "deployment_statuses",
    "list_deployment_statuses",
    { deployment_id: "123456789" },
    [
      [
        {
          id: 1,
          state: "success",
          created_at: "2026-12-01T00:00:00Z",
          environment: "staging",
          description: "private",
        },
        {
          id: 2,
          state: "inactive",
          created_at: "2026-12-02T00:00:00Z",
          environment: "staging",
          log_url: "https://example.test/log",
        },
      ],
    ],
  );
  expect(data.statuses).toEqual([
    { state: "inactive", created: "2026-12-02T00:00:00Z", environment: "staging" },
    { state: "success", created: "2026-12-01T00:00:00Z", environment: "staging" },
  ]);
  const pending = done(
    "deployment_statuses",
    "list_deployment_statuses",
    { deployment_id: "123456789" },
    [
      [
        { state: "pending", created_at: "2026-12-01T00:00:00Z", environment: "staging" },
        { state: "in_progress", created_at: "2026-12-02T00:00:00Z", environment: "staging" },
      ],
    ],
  );
  expect(pending.statuses.map((row: any) => row.state)).toEqual(["in_progress", "pending"]);
  expect(JSON.stringify(data)).not.toContain("private");
  expect(JSON.stringify(data)).not.toContain("log");
});

test("environments return names only and no protection fields", () => {
  const request = call("environments", {});
  expect(request).toMatchObject({
    operation: "environments",
    params: { owner: "acme", repo },
    query: { per_page: 30 },
  });
  const data = done("environments", "list_environments", {}, [
    {
      total_count: 2,
      environments: [
        { name: "staging", protection_rules: [{ type: "required_reviewers" }] },
        { name: "production", secrets: ["TOKEN"] },
      ],
    },
  ]);
  expect(data.environments).toEqual(["staging", "production"]);
  expect(JSON.stringify(data)).not.toContain("protection");
  expect(JSON.stringify(data)).not.toContain("TOKEN");
});

test("a repository outside the installation is refused before any read", () => {
  for (const [operation, args] of [
    ["releases", {}],
    ["release_tag", { tag: "v1.2.0" }],
    ["tag_commit", { tag: "v1.2.0" }],
    ["environments", {}],
    ["deployments", {}],
    ["deployment_statuses", { deployment_id: "123" }],
  ] as const) {
    expect(() => run(operation, { repo: "other", ...args }, [])).toThrow();
  }
});

test("deployment permissions are per-operation token extras", () => {
  expect(access.connection?.exchange_extra).toMatchObject({
    environments: { permissions: { actions: "read" } },
    deployments: { permissions: { deployments: "read" } },
    deployment_statuses: { permissions: { deployments: "read" } },
  });
  expect(access.connection?.paths).toMatchObject({ tag_commit: "ref" });
});
