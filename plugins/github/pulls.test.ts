import { expect, test } from "bun:test";
import plugin from "./index";
import githubTools from "./tools";
import { searchQuery } from "./query";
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

test("pull request search queries quote text and keep all PR filters", () => {
  expect(
    searchQuery("pr", "acme", "hoot", {
      text: 'fix" repo:other/private',
      base: "main",
      head: "feature/x",
      state: "merged",
      author: "octo",
      review_requested: "alice",
      reviewed_by: "bob",
      labels: ["bug", "help wanted"],
      time_field: "merged",
      start: "2026-12-01T00:00:00Z",
      end: "2026-12-15T00:00:00Z",
    }),
  ).toBe(
    'repo:acme/hoot is:pr "fix repo:other/private" is:merged author:octo base:main head:feature/x review-requested:alice reviewed-by:bob label:"bug" label:"help wanted" merged:2026-12-01T00:00:00Z..2026-12-15T00:00:00Z',
  );
});

const sha = "4f0c2a1d9e8b7a6c5d4e3f2a1b0c9d8e7f6a5b4c";
const prRow = (over: Record<string, unknown> = {}) => ({
  number: 42,
  title: "Fix cart",
  state: "closed",
  draft: false,
  user: { login: "octo" },
  created_at: "2026-12-01T00:00:00Z",
  updated_at: "2026-12-03T00:00:00Z",
  closed_at: "2026-12-04T00:00:00Z",
  pull_request: { merged_at: "2026-12-04T00:00:00Z" },
  labels: [{ name: "bug" }],
  ...over,
});

test("PR search drops rows without pull_request and separates merged from closed unmerged", () => {
  const args = {
    kind: "pr",
    text: "Fix cart",
    base: "main",
    state: "merged",
    time_field: "merged",
    start: "2026-12-01T00:00:00Z",
    end: "2026-12-15T00:00:00Z",
    page: 2,
  };
  const call = run("search_issues", args);
  if (!("call" in call)) throw new Error("expected search call");
  expect(call.call.query).toEqual({
    q: 'repo:acme/hoot is:pr "Fix cart" is:merged base:main merged:2026-12-01T00:00:00Z..2026-12-15T00:00:00Z',
    per_page: 20,
    page: 2,
  });
  const data = done("search_issues", "search_pull_requests", args, [
    {
      total_count: 3,
      incomplete_results: false,
      items: [
        prRow(),
        prRow({
          number: 43,
          state: "closed",
          pull_request: { merged_at: null },
          closed_at: "2026-12-05T00:00:00Z",
        }),
        { ...prRow({ number: 44 }), pull_request: undefined },
      ],
    },
  ]);
  expect(data).toMatchObject({
    page: 2,
    time_field: "merged",
    start: "2026-12-01T00:00:00Z",
    end: "2026-12-15T00:00:00Z",
    partial: false,
  });
  expect(data.pull_requests).toHaveLength(2);
  expect(data.pull_requests[0]).toMatchObject({
    number: 42,
    draft: false,
    author: "octo",
    merged_at: "2026-12-04T00:00:00Z",
    labels: ["bug"],
  });
  expect(data.pull_requests[1].merged_at).toBeNull();
  const over = done("search_issues", "search_pull_requests", { kind: "pr", text: "x" }, [
    { total_count: 2, incomplete_results: true, items: [prRow()] },
  ]);
  expect(over.partial).toBe(true);
  expect(over.coverage.reason).toBe("incomplete");
  for (const bad of [
    {
      kind: "pr",
      state: "open",
      time_field: "merged",
      start: "2026-12-15T00:00:00Z",
      end: "2026-12-01T00:00:00Z",
    },
    { kind: "pr", base: "../main" },
    { kind: "pr", review_requested: "bad login" },
    { kind: "pr", time_field: "merged" },
  ])
    expect(() => run("search_issues", bad)).toThrow();
});

test("reviews preserve distinct states and redact excerpts", () => {
  const call = run("reviews", { number: 42, page: 2 });
  if (!("call" in call)) throw new Error("expected reviews call");
  expect(call.call).toMatchObject({
    operation: "reviews",
    params: {},
    query: {},
    body: {
      method: "tools/call",
      params: {
        name: "pull_request_read",
        arguments: {
          method: "get_reviews",
          owner: "acme",
          repo,
          pullNumber: 42,
          page: 2,
          perPage: 30,
        },
      },
    },
  });
  const data = done("reviews", "list_pull_request_reviews", { number: 42, page: 2 }, [
    mcp([
      {
        id: 101,
        user: { login: "alice" },
        state: "APPROVED",
        submitted_at: "2026-12-02T00:00:00Z",
        commit_id: sha,
        body: "Looks good with token ghp_abcdefghijklmnopqrstuvwxyz1234567890",
      },
      {
        id: 102,
        user: { login: "bob" },
        state: "DISMISSED",
        submitted_at: "2026-12-02T00:00:00Z",
        commit_id: sha,
        body: "",
      },
      {
        id: 103,
        user: { login: "carol" },
        state: "PENDING",
        submitted_at: null,
        commit_id: sha,
        body: "wip",
      },
    ]),
  ]);
  expect(data.reviews.map((r: any) => r.state)).toEqual(["APPROVED", "DISMISSED", "PENDING"]);
  expect(data.reviews[0]).toMatchObject({ id: "101", author: "alice", commit: sha });
  expect(data.reviews[0].excerpt).toContain("[redacted]");
  expect(JSON.stringify(data)).not.toContain("ghp_");
});

const root = (id: number, over: Record<string, unknown> = {}) => ({
  id,
  in_reply_to_id: null,
  path: "src/a.rs",
  line: 10,
  commit_id: sha,
  user: { login: "alice" },
  created_at: "2026-12-01T00:00:00Z",
  updated_at: "2026-12-01T00:00:00Z",
  body: "Root body word ".repeat(40),
  ...over,
});

test("review threads group by in_reply_to_id, handle outdated/orphan replies and 100-comment pages", () => {
  const comments = [
    root(1),
    root(2, {
      in_reply_to_id: 1,
      user: { login: "bob" },
      created_at: "2026-12-02T00:00:00Z",
      updated_at: "2026-12-03T00:00:00Z",
      body: "reply",
    }),
    root(3, { path: "src/b.rs", line: null, commit_id: "b".repeat(40), user: { login: "carol" } }),
    root(4, { in_reply_to_id: 3, user: { login: "dave" }, created_at: "2026-12-02T00:00:00Z" }),
    root(5, {
      in_reply_to_id: 3,
      user: { login: "erin" },
      created_at: "2026-12-03T00:00:00Z",
      updated_at: "2026-12-04T00:00:00Z",
    }),
  ];
  const call = run("review_comments", { number: 42, page: 2 });
  if (!("call" in call)) throw new Error("expected review comments call");
  expect(call.call).toMatchObject({
    operation: "review_comments",
    params: { owner: "acme", repo, number: 42 },
    query: { per_page: 100, page: 2 },
  });
  const data = done("review_comments", "list_review_threads", { number: 42, page: 2 }, [comments]);
  expect(data.threads).toHaveLength(2);
  expect(data.threads[0]).toMatchObject({
    thread_id: "1",
    path: "src/a.rs",
    line: 10,
    commit: sha,
    outdated: false,
    author: "alice",
    created: "2026-12-01T00:00:00Z",
    replies: 1,
    last_author: "bob",
    last_updated: "2026-12-03T00:00:00Z",
    resolved: "unknown",
  });
  expect(Array.from(data.threads[0].excerpt)).toHaveLength(300);
  expect(data.threads[1]).toMatchObject({
    thread_id: "3",
    outdated: true,
    line: null,
    replies: 2,
    last_author: "erin",
    last_updated: "2026-12-04T00:00:00Z",
  });
  expect(data.threads.every((t: any) => t.resolved === "unknown")).toBe(true);

  const orphan = done("review_comments", "list_review_threads", { number: 42, page: 1 }, [
    [root(9, { in_reply_to_id: 99, user: { login: "zoe" }, body: "\u0000\u001b[31mbad\u001b[0m" })],
  ]);
  expect(orphan.threads).toHaveLength(1);
  expect(orphan.threads[0]).toMatchObject({ thread_id: "99", replies: 0, excerpt: "bad" });

  const hundred = done("review_comments", "list_review_threads", { number: 42, page: 1 }, [
    Array.from({ length: 100 }, (_, i) => root(i + 1, { in_reply_to_id: i === 0 ? null : 1 })),
  ]);
  expect(hundred.partial).toBe(true);
  expect(hundred.coverage).toMatchObject({ seen: 100, reason: "more_pages" });
});

test("pull request detail adds review, ref and mergeability fields without changing old fields", () => {
  const old = done("pull", "get_pull_request", { number: 42 }, [
    mcp({
      number: 42,
      title: "Fix cart",
      state: "closed",
      user: { login: "octo" },
      updated_at: "2026-12-01T00:00:00Z",
      body: "Details",
      draft: false,
      merged: true,
      head: { sha: "abcdef", ref: "feature/x" },
      base: { ref: "main" },
      changed_files: 3,
      merge_commit_sha: "a".repeat(40),
      merged_at: "2026-12-02T00:00:00Z",
    }),
  ]);
  expect(old).toMatchObject({
    head_sha: "abcdef",
    base: "main",
    changed_files: 3,
    merge_commit_sha: "a".repeat(40),
    merged_at: "2026-12-02T00:00:00Z",
    requested_reviewers: [],
    requested_teams: [],
    head_ref: "feature/x",
    mergeable: null,
    mergeable_state: null,
  });
  const detailed = done("pull", "get_pull_request", { number: 42 }, [
    mcp({
      number: 42,
      head: { sha: "abcdef", ref: "feature/x" },
      base: { ref: "main" },
      requested_reviewers: Array.from({ length: 12 }, (_, i) => `u${i}`),
      requested_teams: ["core", "ops"],
      mergeable: null,
      mergeable_state: "unknown",
    }),
  ]);
  expect(detailed.requested_reviewers).toHaveLength(10);
  expect(detailed.requested_reviewers[0]).toBe("u0");
  expect(detailed.requested_teams).toEqual(["core", "ops"]);
  expect(detailed.mergeable).toBeNull();
  expect(detailed.mergeable_state).toBe("unknown");
});
