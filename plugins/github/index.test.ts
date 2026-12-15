import { expect, test } from "bun:test";
import plugin from "./index";

const run = (operation: string, args: Record<string, any> = {}, results: any[] = []) =>
  plugin.run({ operation, args, results }) as any;
const done = (operation: string, data: unknown, args: Record<string, any> = {}) =>
  run(operation, args, [data]).done;

const row = {
  number: 42,
  title: "Fix timeout",
  state: "open",
  user: { login: "octo", email: "private" },
  updated_at: "2026-12-01T00:00:00Z",
  body: "Details",
  draft: false,
  merged: false,
  head: { sha: "abcdef", repo: { private: true } },
  base: { ref: "main" },
  changed_files: 3,
  private: "omit",
};

test("each operation plans one read with a bounded page size", () => {
  const plans = {
    repositories: { limit: 30 },
    search: { limit: 10 },
    contents: {},
    pulls: { limit: 20 },
    issues: { limit: 20 },
    pull: {},
    issue: {},
    files: { limit: 20 },
    checks: { limit: 50 },
  };
  for (const [operation, options] of Object.entries(plans))
    expect(run(operation)).toEqual({ read: { operation, options } });
  for (const operation of ["patch", "contents_raw", "__proto__"])
    expect(() => run(operation)).toThrow();
});

test("repository pages report a possible next page", () => {
  const page = (n: number) => ({
    repositories: Array.from({ length: n }, (_, i) => ({
      repo: `r${i}`,
      default_branch: "main",
      id: 9,
    })),
  });
  const full = done("repositories", page(30), { owner: "acme", page: 2 });
  expect(full.link).toBe("");
  expect(full.data).toMatchObject({ owner: "acme", page: 2, possibly_more: true });
  expect(full.data.repositories[0]).toEqual({ repo: "r0", default_branch: "main" });
  expect(done("repositories", page(29), { owner: "acme", page: 3 }).data.possibly_more).toBe(false);
  expect(() => done("repositories", {})).toThrow();
});

test("lists keep ten briefs and drop pull requests from issues", () => {
  const rows = Array.from({ length: 12 }, (_, i) => ({ ...row, number: i + 1 }));
  rows[0] = { ...rows[0], pull_request: {} };
  const pulls = done("pulls", rows).data;
  expect(pulls.items).toHaveLength(10);
  expect(pulls.possibly_more).toBe(true);
  expect(pulls.items[0]).toEqual({
    number: 1,
    title: "Fix timeout",
    state: "open",
    author: "octo",
    updated: "2026-12-01T00:00:00Z",
  });
  const issues = done("issues", rows).data;
  expect(issues.items[0].number).toBe(2);
  expect(done("issues", rows.slice(0, 3)).data.possibly_more).toBe(false);
  expect(() => done("pulls", { items: [] })).toThrow();
});

test("details clip text and omit private fields", () => {
  const long = { ...row, title: "t".repeat(300), body: "🦉".repeat(3000) };
  const data = done("pull", long).data;
  expect(Array.from(data.summary.title)).toHaveLength(180);
  expect(Array.from(data.body)).toHaveLength(2000);
  expect(data).toMatchObject({ draft: false, head_sha: "abcdef", base: "main", changed_files: 3 });
  expect(JSON.stringify(data)).not.toMatch(/omit|private/);
  // Nested values never pass through scalar fields.
  const odd = done("issue", {
    ...row,
    state: { secret: 1 },
    user: { login: ["x"] },
    body: null,
  }).data;
  expect(odd.summary).toMatchObject({ state: null, author: null });
  expect(odd).toMatchObject({ body: "", draft: false, head_sha: "abcdef" });
});

test("changed files and checks never include patches or output", () => {
  const files = Array.from({ length: 25 }, (_, i) => ({
    filename: `src/${i}.rs`,
    status: "modified",
    changes: i,
    patch: "@@ omit",
  }));
  const data = done("files", files).data;
  expect(data.files).toHaveLength(20);
  expect(data.files[1]).toEqual({ path: "src/1.rs", status: "modified", changes: 1 });
  expect(JSON.stringify(data)).not.toContain("omit");
  const sha = "2a7ab781b9522664a6bb128f790195b14409b44b";
  const row = {
    id: 152773871865,
    head_sha: sha,
    name: "test",
    app: { slug: "github-actions" },
    status: "completed",
    conclusion: null,
    started_at: "2026-12-15T17:59:39Z",
    completed_at: "2026-12-15T17:59:47Z",
    output: { text: "omit" },
  };
  const checks = done("checks", { total_count: 1, check_runs: [row] }, { git_ref: "main" }).data;
  expect(checks).toMatchObject({ sha, page: 1, filter: "latest", partial: false });
  expect(checks.coverage).toEqual({
    scope: "check runs at 2a7ab78, latest only",
    pages: 1,
    seen: 1,
    total: 1,
    reason: null,
  });
  expect(checks.counts).toMatchObject({ success: 0, pending: 0, other: 1 });
  expect(checks.checks).toEqual([
    {
      id: "152773871865",
      name: "test",
      app: "github-actions",
      status: "completed",
      conclusion: null,
      started: "2026-12-15T17:59:39Z",
      completed: "2026-12-15T17:59:47Z",
    },
  ]);
  expect(JSON.stringify(checks)).not.toContain("omit");
  expect(() => done("checks", { check_runs: "omit" })).toThrow();
});

test("search projects only paths", () => {
  const data = done("search", {
    total_count: 3,
    incomplete_results: false,
    items: [{ path: "src/lib.rs", text_matches: "omit" }, { path: 4 }],
  }).data;
  expect(data).toEqual({ paths: ["src/lib.rs"], total: 3, incomplete: false });
});

test("excerpts stop at 120 lines, 5000 bytes and 500 code points per line", () => {
  const excerpt = (lines: string[]) =>
    done("contents", { sha: "abc", lines }, { path: "src/lib.rs", start: 5 }).data;
  const short = excerpt(["one", "two"]);
  expect(short).toEqual({
    path: "src/lib.rs",
    sha: "abc",
    start_line: 5,
    text: "one\ntwo\n",
    more: false,
    long_lines_clipped: false,
  });
  const many = excerpt(Array.from({ length: 121 }, (_, i) => `${i}`));
  expect(many.text.split("\n")).toHaveLength(121);
  expect(many.more).toBe(true);
  // A 501 code point line is clipped to 500 and flagged.
  const wide = excerpt(["é".repeat(501)]);
  expect(Array.from(wide.text.trimEnd())).toHaveLength(500);
  expect(wide.long_lines_clipped).toBe(true);
  // Multibyte text counts UTF-8 bytes like the previous Rust excerpt.
  const bytes = excerpt(Array.from({ length: 30 }, () => "🦉".repeat(100)));
  expect(bytes.text.split("\n")).toHaveLength(14);
  expect(bytes.more).toBe(true);
  expect(() => excerpt([{ nested: true } as any])).toThrow();
});
