import { expect, test } from "bun:test";
import plugin from "./index";
import githubTools from "./tools";

const membership = {
  repositories: [{ owner: { login: "acme" }, name: "hoot", default_branch: "main" }],
};
const repo = "hoot";
const output = githubTools.tools.find((t) => t.name === "list_commit_statuses")!.output!;
function run(operation = "statuses", args: Record<string, unknown>, results: unknown[] = []) {
  return plugin.run({
    operation,
    args: { repo, ...args },
    results: [membership, ...results],
    connection: { resource: { owner: "acme" }, mode: "exchange" },
  });
}
function done(args: Record<string, unknown>, statuses: unknown[]) {
  const step = run("statuses", args, [statuses]);
  if (!("done" in step)) throw new Error("expected statuses result");
  expect(output.safeParse(step.done.data).success).toBe(true);
  return step.done.data as any;
}
const sha = "2a7ab781b9522664a6bb128f790195b14409b44b";
const status = (context: string, state: string, at: string) => ({
  context,
  state,
  created_at: at,
  updated_at: at,
  description: "ignored",
  target_url: "hidden",
});

test("statuses group by context and keep overwritten states while counting newest states", () => {
  const data = done({ sha }, [
    status("ci/lint", "success", "2026-12-12T03:00:00Z"),
    status("ci/lint", "pending", "2026-12-12T02:00:00Z"),
    status("ci/lint", "failure", "2026-12-12T01:00:00Z"),
    status("ci/test", "failure", "2026-12-12T03:00:00Z"),
    status("ci/test", "failure", "2026-12-12T02:00:00Z"),
    status("ci/build", "error", "2026-12-12T03:00:00Z"),
    status("ci/deploy", "pending", "2026-12-12T03:00:00Z"),
  ]);
  expect(data.partial).toBe(false);
  expect(data.contexts).toHaveLength(4);
  expect(data.contexts[0]).toEqual({
    context: "ci/lint",
    state: "success",
    updated: "2026-12-12T03:00:00Z",
    created: "2026-12-12T01:00:00Z",
    earlier_states: ["pending", "failure"],
  });
  expect(data.counts).toEqual({ success: 1, failure: 1, error: 1, pending: 1 });
  expect(JSON.stringify(data)).not.toContain("hidden");
});

test("statuses handle full pages, page two, empty results and rejected SHAs or repositories", () => {
  const full = Array.from({ length: 100 }, (_, i) =>
    status(`ci/${i}`, "success", "2026-12-12T00:00:00Z"),
  );
  const first = run("statuses", { sha });
  if (!("call" in first)) throw new Error("expected statuses call");
  expect(first.call).toMatchObject({
    operation: "statuses",
    params: { owner: "acme", repo, sha },
    query: { per_page: 100, page: 1 },
  });
  const capped = done({ sha }, full);
  expect(capped.partial).toBe(true);
  expect(capped.coverage).toMatchObject({ seen: 100, reason: "more_pages" });
  expect(capped.contexts).toHaveLength(30);

  const second = run("statuses", { sha, page: 2 });
  if (!("call" in second)) throw new Error("expected statuses call");
  expect(second.call.query).toEqual({ per_page: 100, page: 2 });

  const empty = done({ sha }, []);
  expect(empty).toMatchObject({
    partial: false,
    counts: { success: 0, failure: 0, error: 0, pending: 0 },
  });
  expect(empty.coverage).toMatchObject({ seen: 0, reason: null });
  expect(empty.contexts).toEqual([]);

  for (const bad of ["main", "a".repeat(41), "ABCDEF1"])
    expect(() => run("statuses", { sha: bad })).toThrow();
  expect(() =>
    plugin.run({
      operation: "statuses",
      args: { repo: "missing", sha },
      results: [membership],
      connection: { resource: { owner: "acme" }, mode: "exchange" },
    }),
  ).toThrow();
});
