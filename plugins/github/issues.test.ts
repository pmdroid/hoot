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

test("search query keeps the repository fixed and quotes text, labels and milestones", () => {
  expect(searchQuery("issue", "acme", "hoot", { text: 'x" repo:other/private' })).toBe(
    'repo:acme/hoot is:issue "x repo:other/private"',
  );
  expect(
    searchQuery("issue", "acme", "hoot", {
      text: "TypeError: x is not a function",
      in: "body",
      state: "closed",
      author: "octo",
      assignee: "octo",
      labels: ["bug", "help wanted"],
      milestone: "v1.0",
      time_field: "created",
      start: "2026-12-01T00:00:00Z",
      end: "2026-12-10T00:00:00Z",
    }),
  ).toBe(
    'repo:acme/hoot is:issue "TypeError: x is not a function" in:body state:closed author:octo assignee:octo label:"bug" label:"help wanted" milestone:"v1.0" created:2026-12-01T00:00:00Z..2026-12-10T00:00:00Z',
  );
  expect(searchQuery("issue", "acme", "hoot", { labels: ['bug" repo:other/private'] })).toBe(
    'repo:acme/hoot is:issue label:"bug repo:other/private"',
  );
  expect(searchQuery("pr", "acme", "hoot", { state: "merged" })).toBe(
    "repo:acme/hoot is:pr is:merged",
  );
});

const issue = (over: Record<string, unknown> = {}) => ({
  number: 17,
  title: "Crash when saving",
  state: "closed",
  user: { login: "octo", email: "hidden" },
  created_at: "2026-12-01T00:00:00Z",
  updated_at: "2026-12-03T00:00:00Z",
  closed_at: "2026-12-04T00:00:00Z",
  comments: 4,
  labels: [
    { name: "bug" },
    { name: "help wanted" },
    { name: "a" },
    { name: "b" },
    { name: "c" },
    { name: "d" },
  ],
  body: "word ".repeat(100) + " secret@example.com",
  pull_request: null,
  ...over,
});

test("issue search drops pull requests, clips excerpts, and reports search caps and incompleteness", () => {
  const args = {
    text: "Crash when saving",
    state: "all",
    time_field: "created",
    start: "2026-12-01T00:00:00Z",
    end: "2026-12-10T00:00:00Z",
    page: 1,
  };
  const first = run("search_issues", args);
  if (!("call" in first)) throw new Error("expected search call");
  expect(first.call).toMatchObject({
    operation: "search_issues",
    params: {},
    query: {
      q: 'repo:acme/hoot is:issue "Crash when saving" created:2026-12-01T00:00:00Z..2026-12-10T00:00:00Z',
      per_page: 20,
      page: 1,
    },
  });
  const base = {
    total_count: 2,
    incomplete_results: false,
    items: [issue(), issue({ number: 18, pull_request: { url: "hidden" } })],
  };
  const data = done("search_issues", "search_issues", args, [base]);
  expect(data).toMatchObject({
    page: 1,
    time_field: "created",
    start: "2026-12-01T00:00:00Z",
    end: "2026-12-10T00:00:00Z",
    partial: false,
  });
  expect(data.issues).toHaveLength(1);
  expect(data.issues[0]).toMatchObject({
    number: 17,
    title: "Crash when saving",
    author: "octo",
    comments: 4,
    closed: "2026-12-04T00:00:00Z",
    labels: ["bug", "help wanted", "a", "b", "c"],
  });
  expect(Array.from(data.issues[0].excerpt)).toHaveLength(300);
  expect(JSON.stringify(data)).not.toContain("hidden");
  expect(JSON.stringify(data)).not.toContain("secret@example.com");

  const capped = done("search_issues", "search_issues", { text: "x" }, [
    { total_count: 1400, incomplete_results: false, items: [issue()] },
  ]);
  expect(capped.partial).toBe(true);
  expect(capped.coverage).toMatchObject({ total: 1400, reason: "search_cap" });
  const incomplete = done("search_issues", "search_issues", { text: "x" }, [
    { total_count: 1, incomplete_results: true, items: [issue()] },
  ]);
  expect(incomplete.partial).toBe(true);
  expect(incomplete.coverage.reason).toBe("incomplete");
});

test("issue search validates windows, rejects unknown repositories, and comments handle pages and controls", () => {
  for (const args of [
    { time_field: "created", start: "2026-11-01T00:00:00Z", end: "2026-12-10T00:00:00Z" },
    { time_field: "created" },
    { start: "2026-12-01T00:00:00Z", end: "2026-12-10T00:00:00Z" },
    { time_field: "created", start: "2026-12-01T00:00:00Z" },
  ])
    expect(() => run("search_issues", args)).toThrow();
  expect(() => run("search_issues", { repo: "missing", text: "x" }, [])).toThrow();

  const commentsCall = run("comments", { number: 17, page: 2 }, []);
  if (!("call" in commentsCall)) throw new Error("expected comments call");
  expect(commentsCall.call).toMatchObject({
    operation: "comments",
    params: {},
    query: {},
    body: {
      method: "tools/call",
      params: {
        name: "issue_read",
        arguments: {
          method: "get_comments",
          owner: "acme",
          repo,
          issue_number: 17,
          page: 2,
          perPage: 20,
        },
      },
    },
  });
  const comment = (id: number, body: string) => ({
    id,
    user: { login: "octo" },
    created_at: "2026-12-01T00:00:00Z",
    updated_at: "2026-12-02T00:00:00Z",
    body,
    html_url: "https://github.com/acme/hoot/issues/17#issuecomment-hidden",
  });
  const page = done("comments", "list_issue_comments", { number: 17, page: 2 }, [
    mcp({
      comments: Array.from({ length: 20 }, (_, i) =>
        comment(i + 1, i === 0 ? "\u0000\u0001" : `word `.repeat(130)),
      ),
    }),
  ]);
  expect(page.comments).toHaveLength(20);
  expect(page.comments[0].excerpt).toBe("");
  expect(Array.from(page.comments[1].excerpt)).toHaveLength(500);
  expect(page.partial).toBe(true);
  expect(page.coverage).toMatchObject({ seen: 20, reason: "more_pages" });
  expect(JSON.stringify(page)).not.toContain("hidden");
});

test("labels and milestones return only their listed fields", () => {
  const labelsCall = run("labels", { page: 2 }, []);
  if (!("call" in labelsCall)) throw new Error("expected labels call");
  expect(labelsCall.call).toMatchObject({ query: { per_page: 100, page: 2 } });
  const labels = done("labels", "list_labels", { page: 2 }, [
    [{ name: "bug", description: "Broken", color: "ff0000", url: "hidden" }],
  ]);
  expect(labels.labels).toEqual([{ name: "bug", description: "Broken" }]);
  expect(JSON.stringify(labels)).not.toContain("hidden");

  const milestoneCall = run("milestones", { state: "all" }, []) as any;
  expect(milestoneCall.call.query).toEqual({ state: "all", per_page: 30 });
  const milestones = done("milestones", "list_milestones", { state: "all" }, [
    [
      {
        number: 3,
        title: "v1.0",
        state: "open",
        due_on: "2026-12-31T00:00:00Z",
        open_issues: 2,
        closed_issues: 5,
        description: "hidden",
      },
    ],
  ]);
  expect(milestones.state).toBe("all");
  expect(milestones.milestones).toEqual([
    {
      number: 3,
      title: "v1.0",
      state: "open",
      due: "2026-12-31T00:00:00Z",
      open_issues: 2,
      closed_issues: 5,
    },
  ]);
  expect(JSON.stringify(milestones)).not.toContain("hidden");
});
