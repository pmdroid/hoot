import { Buffer } from "node:buffer";
import { expect, test } from "bun:test";
import plugin from "./index";
import githubTools from "./tools";

const membership = {
  repositories: [{ owner: { login: "acme" }, name: "hoot", default_branch: "main" }],
};
const repo = "hoot";
const schema = (name: string) => githubTools.tools.find((t) => t.name === name)!.output!;
function run(
  operation: string,
  args: Record<string, unknown>,
  results: unknown[],
  mode: "oauth" | "exchange" = "exchange",
) {
  return plugin.run({
    operation,
    args,
    results,
    connection: { resource: { owner: "acme" }, mode },
  });
}
function done(operation: string, tool: string, args: Record<string, unknown>, results: unknown[]) {
  const step = run(operation, args, [membership, ...results]);
  if (!("done" in step)) throw new Error(`expected ${operation} result`);
  expect(schema(tool).safeParse(step.done.data).success).toBe(true);
  return step.done.data as any;
}
function call(operation: string, args: Record<string, unknown>, results: unknown[] = []) {
  const step = run(operation, args, [membership, ...results]);
  if (!("call" in step)) throw new Error(`expected ${operation} call`);
  return step.call as any;
}

const tip = "4f0c2a1d9e8b7a6c5d4e3f2a1b0c9d8e7f6a5b4c";
const parent = "1111111111111111111111111111111111111111";
const older = "2222222222222222222222222222222222222222";
const row = (
  sha: string,
  committed: string,
  authored: string,
  over: Record<string, unknown> = {},
) => ({
  sha,
  parents: [{ sha: parent }],
  commit: {
    message: `Title ${sha.slice(0, 7)}\nbody`,
    author: { date: authored, name: "Octo" },
    committer: { date: committed, name: "Octo" },
  },
  author: { login: "octo" },
  ...over,
});

test("commits pins a branch tip, filters a bounded commit-time window, and keeps history order", () => {
  const args = {
    repo,
    git_ref: "main",
    since: "2026-12-10T00:00:00Z",
    until: "2026-12-15T00:00:00Z",
    path: "src/main.rs",
  };
  const first = call("commits", args);
  expect(first).toMatchObject({
    operation: "commits",
    params: { owner: "acme", repo },
    query: { sha: "main", per_page: 1 },
  });
  const second = call("commits", args, [
    [row(tip, "2026-12-13T00:00:00Z", "2026-12-12T00:00:00Z")],
  ]);
  expect(second).toMatchObject({
    operation: "commits",
    params: { owner: "acme", repo },
    query: {
      sha: tip,
      per_page: 30,
      page: 1,
      since: "2026-12-10T00:00:00Z",
      until: "2026-12-15T00:00:00Z",
      path: "src/main.rs",
    },
  });
  const rows = [
    row(tip, "2026-12-14T00:00:00Z", "2026-12-15T00:00:00Z"),
    row(older, "2026-12-11T00:00:00Z", "2026-12-10T00:00:00Z", {
      parents: Array.from({ length: 6 }, (_, i) => ({ sha: `${i}`.repeat(40) })),
      author: {},
      commit: {
        message: "Second\nbody",
        author: { date: "2026-12-10T00:00:00Z" },
        committer: { date: "2026-12-11T00:00:00Z" },
      },
    }),
  ];
  const data = done("commits", "list_commits", args, [
    [row(tip, "2026-12-14T00:00:00Z", "2026-12-15T00:00:00Z")],
    rows,
  ]);
  expect(data).toMatchObject({
    tip_sha: tip,
    since: "2026-12-10T00:00:00Z",
    until: "2026-12-15T00:00:00Z",
    time_field: "commit",
    path: "src/main.rs",
    partial: false,
  });
  expect(data.coverage.reason).toBeNull();
  expect(data.coverage.scope).toContain(tip);
  expect(data.coverage.scope).toContain("src/main.rs");
  expect(data.coverage.scope).toContain("2026-12-10T00:00:00Z..2026-12-15T00:00:00Z");
  expect(data.commits.map((c: any) => c.sha)).toEqual([tip, older]);
  expect(data.commits[0]).toMatchObject({
    authored: "2026-12-15T00:00:00Z",
    committed: "2026-12-14T00:00:00Z",
    author: "octo",
  });
  expect(data.commits[1].parents).toHaveLength(4);
  expect(data.commits[1].author).toBeNull();
  expect(data.commits[0].title).toBe(`Title ${tip.slice(0, 7)}`);
});

test("commits uses one request for a full SHA, requires a SHA after page one, and flags a full page", () => {
  const args = { repo, git_ref: tip, page: 1 };
  expect(call("commits", args).query).toEqual({ sha: tip, per_page: 30, page: 1 });
  expect(
    done("commits", "list_commits", { repo, git_ref: tip, page: 2 }, [rows(30, tip)]).page,
  ).toBe(2);
  expect(() => run("commits", { repo, git_ref: "main", page: 2 }, [membership])).toThrow();
  const full = done("commits", "list_commits", args, [rows(30, tip)]);
  expect(full.partial).toBe(true);
  expect(full.coverage.reason).toBe("more_pages");
  expect(full.commits).toHaveLength(30);
});

function rows(count: number, sha: string) {
  return Array.from({ length: count }, (_, i) =>
    row((i + 1).toString(16).padStart(40, "0"), "2026-12-12T00:00:00Z", sha),
  );
}

test("commits rejects invalid windows and secret paths", () => {
  for (const args of [
    { repo, git_ref: "main", since: "2026-12-10T00:00:00Z", until: "2026-12-18T00:00:00Z" },
    { repo, git_ref: "main", since: "2026-12-10T00:00:00Z" },
    { repo, git_ref: "main", until: "2026-12-15T00:00:00Z" },
    { repo, git_ref: "main", since: "2026-12-10T00:00:00", until: "2026-12-15T00:00:00Z" },
    { repo, git_ref: "main", path: "deploy/.env.production" },
  ])
    expect(() => run("commits", args, [membership])).toThrow();
});

const merge = "3333333333333333333333333333333333333333";
function pull(over: Record<string, unknown> = {}) {
  return {
    number: 42,
    title: "Fix cart",
    state: "closed",
    merged: true,
    merged_at: "2026-12-12T00:00:00Z",
    merge_commit_sha: merge,
    base: { ref: "main", repo: { full_name: "acme/hoot" } },
    head: { ref: "fix", repo: { full_name: "acme/hoot" } },
    ...over,
  };
}
function pulls(args: Record<string, unknown>, data: unknown[]) {
  return done("commit_pulls", "list_commit_pull_requests", { repo, ...args }, [data]);
}

test("commit pull requests keep squash merges, forks and multiple PRs without guessing", () => {
  const none = pulls({ sha: merge }, []);
  expect(none).toMatchObject({
    pull_requests: [],
    other_repository: 0,
    partial: false,
  });
  expect(none.coverage).toMatchObject({ pages: 1, seen: 0, total: 0, reason: null });

  const squash = pulls({ sha: merge }, [pull()]);
  expect(squash.pull_requests[0]).toMatchObject({
    number: 42,
    base: "main",
    merge_commit_sha: merge,
    from_fork: false,
    relation: "merge_commit",
  });

  const two = pulls({ sha: "abc1234" }, [
    pull(),
    pull({ number: 43, title: "Second", merge_commit_sha: null }),
  ]);
  expect(two.pull_requests.map((p: any) => p.number)).toEqual([42, 43]);
  expect(two.pull_requests[1].relation).toBe("contained");

  const fork = pulls({ sha: merge }, [
    pull({ head: { ref: "fork", repo: { full_name: "someone/hoot" } } }),
  ]);
  expect(fork.pull_requests[0].from_fork).toBe(true);

  const other = pulls({ sha: merge }, [
    pull({ base: { ref: "main", repo: { full_name: "acme/other" } } }),
    pull({ number: 44 }),
  ]);
  expect(other.other_repository).toBe(1);
  expect(other.pull_requests.map((p: any) => p.number)).toEqual([44]);
  expect(other.partial).toBe(false);
});

test("a failing SHA from a recorded run row resolves to its PR number without a supplied PR number", () => {
  const failed = "5555555555555555555555555555555555555555";
  const runRow = {
    id: 49170469580,
    workflow_id: 454547110,
    name: "CI",
    run_number: 12,
    run_attempt: 1,
    event: "push",
    head_branch: "main",
    head_sha: failed,
    pull_requests: [],
    status: "completed",
    conclusion: "failure",
    created_at: "2026-12-12T00:00:00Z",
    run_started_at: "2026-12-12T00:00:00Z",
    updated_at: "2026-12-12T00:10:00Z",
  };
  const runs = done(
    "runs",
    "list_workflow_runs",
    { repo, start: "2026-12-12T00:00:00Z", end: "2026-12-13T00:00:00Z" },
    [{ total_count: 1, workflow_runs: [runRow] }],
  );
  const sha = runs.runs[0].sha;
  expect(sha).toBe(failed);
  const prs = pulls({ sha }, [
    pull({
      number: 77,
      merge_commit_sha: failed,
      base: { ref: "main", repo: { full_name: "acme/hoot" } },
    }),
  ]);
  expect(prs.pull_requests[0].number).toBe(77);
  expect(prs.pull_requests[0].relation).toBe("merge_commit");
});

test("line history recordings compare a range at each commit and first parent", () => {
  const c3 = "a".repeat(40),
    c2 = "b".repeat(40),
    c1 = "c".repeat(40);
  const commits = done("commits", "list_commits", { repo, git_ref: c3, path: "src/main.rs" }, [
    [
      row(c3, "2026-12-03T00:00:00Z", "2026-12-03T00:00:00Z", {
        parents: [{ sha: c2 }],
      }),
      row(c2, "2026-12-02T00:00:00Z", "2026-12-02T00:00:00Z", {
        parents: [{ sha: c1 }],
      }),
      row(c1, "2026-12-01T00:00:00Z", "2026-12-01T00:00:00Z", { parents: [] }),
    ],
  ]);
  expect(commits.commits.map((commit: any) => commit.sha)).toEqual([c3, c2, c1]);
  const file = (value: string) => {
    const lines = Array.from({ length: 12 }, (_, i) =>
      i + 1 === 10 ? value : `line ${i + 1}`,
    ).join("\n");
    return {
      path: "src/main.rs",
      sha: "f".repeat(40),
      type: "file",
      encoding: "base64",
      content: Buffer.from(lines).toString("base64"),
    };
  };
  const read = (sha: string, value: string) =>
    done("contents", "read_file", { repo, path: "src/main.rs", start_line: 10, git_ref: sha }, [
      file(value),
    ]).text as string;
  const parent = read(c1, "old line");
  const changed = read(c2, "new line");
  const tip = read(c3, "new line");
  const tipParent = read(c2, "new line");
  expect(changed).not.toBe(parent);
  expect(changed).toContain("new line");
  expect(parent).toContain("old line");
  expect(tip).toBe(tipParent);
  for (const path of [".env", "deploy/.env.production", "certs/server.pem"]) {
    expect(() => run("contents", { repo, path, git_ref: c2 }, [membership])).toThrow();
  }
});
