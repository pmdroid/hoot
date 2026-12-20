import { expect, test } from "bun:test";
import plugin from "./index";
import access from "./access";
import githubTools from "./tools";
import { defineAccess, http } from "../../packages/sdk/access";
import { mcp, mcpFile } from "./test-mcp";

const membership = { repositories: [{ owner: { login: "ACME" }, name: "hoot" }] };
const checksOutput = githubTools.tools.find((t) => t.name === "list_checks")!.output!;
function run(
  operation: string,
  args: Record<string, unknown>,
  results: unknown[],
  mode: "oauth" | "exchange" | "discovery" = "exchange",
) {
  return plugin.run({
    operation,
    args,
    results,
    connection: { resource: { owner: "acme" }, mode },
  });
}
test("discovery preserves exact installation IDs and ignores suspended or unrelated accounts", () => {
  const id = "18446744073709551615";
  const installations = [
    { id: 3, account: { login: "elsewhere" } },
    { id: 4, account: { login: "acme" }, suspended_at: "today" },
    { id, account: { login: "Acme" } },
  ];
  expect(run("setup_installations", {}, [installations], "discovery")).toEqual({
    done: { data: { id }, link: "" },
  });
  expect(run("repositories", {}, [{ installations }], "oauth")).toMatchObject({
    call: { operation: "user_repositories", params: { installation: id } },
  });
  expect(() =>
    run("repositories", {}, [{ installations: installations.slice(0, 2) }], "oauth"),
  ).toThrow();
});
test("app discovery pages only the configured App's installations and is bounded", () => {
  const first = Array.from({ length: 100 }, (_, id) => ({
    id: id + 1,
    account: { login: "other" },
  }));
  const match = [{ id: 233, account: { login: "Acme" } }];
  expect(run("setup_installations", {}, [first], "discovery")).toMatchObject({
    call: { operation: "setup_installations", query: { per_page: 100, page: 2 } },
  });
  expect(run("setup_installations", {}, [first, match], "discovery")).toEqual({
    done: { data: { id: "233" }, link: "" },
  });
  expect(() => run("setup_installations", {}, [first, first, first], "discovery")).toThrow();
  expect(() =>
    run("setup_installations", {}, [[{ id: 233, account: { login: "elsewhere" } }]], "discovery"),
  ).toThrow();
});

test("setup repositories returns the bounded names with an honest partial marker", () => {
  expect(run("setup_repositories", {}, [])).toMatchObject({
    call: { operation: "repositories", query: { page: 1, per_page: 30 } },
  });
  const page = {
    repositories: Array.from({ length: 30 }, (_, i) => ({
      name: `repo-${i}`,
      owner: { login: "ACME" },
    })),
    total_count: 30,
  };
  const exact = run("setup_repositories", {}, [page]);
  expect(exact).toMatchObject({
    done: { data: { items: [{ full_name: "acme/repo-0" }, ...Array(29).fill(expect.anything())] } },
  });
  expect(exact).not.toHaveProperty("done.data.cursor");
  expect(run("setup_repositories", {}, [{ ...page, total_count: 31 }])).toMatchObject({
    done: { data: { cursor: "2" } },
  });
  expect(() =>
    run("setup_repositories", {}, [
      { repositories: [{ owner: { login: "other" }, name: "private" }] },
    ]),
  ).toThrow();
});

test("membership stops after ten complete pages, with no fallback to public search", () => {
  const page = { repositories: Array(30).fill({ owner: { login: "acme" }, name: "other" }) };
  const args = { repo: "hoot", query: "request" };
  expect(run("search", args, Array(9).fill(page))).toMatchObject({
    call: { operation: "repositories", query: { page: 10 } },
  });
  expect(() => run("search", args, Array(10).fill(page))).toThrow();
  expect(() =>
    run("search", args, [{ repositories: [{ owner: { login: "other" }, name: "hoot" }] }]),
  ).toThrow();
  expect(() =>
    run("search", args, [
      membership,
      { items: [{ repository: { full_name: "other/hoot" }, path: "main.ts" }] },
    ]),
  ).toThrow();
  expect(() => run("search", { ...args, query: "test repo:other/hoot" }, [])).toThrow();
  expect(() => run("pull", { repo: "hoot", number: 3 }, [membership, { number: 4 }])).toThrow();
});
test("file reads bind path and revision and reject binary, sensitive or malformed responses", () => {
  const args = { repo: "hoot", path: "src/a b.ts", git_ref: "release/v1" };
  const sha = "b".repeat(40);
  expect(run("contents", args, [membership])).toMatchObject({
    call: {
      operation: "commit",
      params: { owner: "acme", repo: "hoot", sha: "release/v1" },
    },
  });
  expect(run("contents", args, [membership, { sha }])).toMatchObject({
    call: {
      operation: "contents",
      params: {},
      query: {},
      body: {
        method: "tools/call",
        params: {
          name: "get_file_contents",
          arguments: { owner: "acme", repo: "hoot", path: args.path, sha },
        },
      },
    },
  });
  const file = mcpFile("acme", "hoot", args.path, sha, "c".repeat(40), "plain text");
  expect(run("contents", args, [membership, { sha }, file]).done?.data).toMatchObject({
    path: args.path,
    text: "plain text\n",
    sha: "c".repeat(40),
  });
  for (const bad of [
    { uri: `repo://other/hoot/sha/${sha}/contents/src/a%20b.ts` },
    { uri: `repo://acme/other/sha/${sha}/contents/src/a%20b.ts` },
    { uri: `repo://acme/hoot/sha/${"a".repeat(40)}/contents/src/a%20b.ts` },
    { uri: `repo://acme/hoot/sha/${sha}/contents/other` },
    { text: "ok\n-----BEGIN PRIVATE KEY-----" },
    { text: "bin\0ary" },
    { mimeType: "application/octet-stream" },
    { blob: "AQ==" },
  ]) {
    const response = mcpFile("acme", "hoot", args.path, sha, "c".repeat(40), "plain text");
    Object.assign(response.result.content[1].resource, bad);
    expect(() => run("contents", args, [membership, { sha }, response])).toThrow();
  }
  for (const path of [
    "../out",
    "src/.env.local",
    "secrets.PEM",
    "src/.git/config",
    "id_ed25519",
    "/root",
    "credentials",
    "x\\y",
  ])
    expect(() => run("contents", { ...args, path }, [])).toThrow();
});
test("the SDK rejects writes or credential headers in a shared read sequence", () => {
  const { version: _, ...declaration } = access;
  expect(() =>
    defineAccess({
      ...declaration,
      operations: { ...access.operations, write: http.del(access.origins[0], "/delete") },
    }),
  ).toThrow();
  expect(() =>
    defineAccess({
      ...declaration,
      connection: { ...access.connection!, headers: { Authorization: "token" } },
    }),
  ).toThrow();
});

const deployed = "d".repeat(40);
const merge = "a".repeat(40);
const repo = "hoot";
const frame = { path: "src/cart.rs", start_line: 2 };
const change = { filename: frame.path, status: "modified", changes: 3, patch: "hidden" };

test("a frame resolves at the deployed revision after main moves", () => {
  const listing = { repositories: [{ ...membership.repositories[0], default_branch: "main" }] };
  const args = { repo, ...frame, git_ref: deployed };
  const step = run("contents", args, [listing]);
  if (!("call" in step)) throw new Error("expected file request");
  expect(step.call.body?.params).toMatchObject({
    name: "get_file_contents",
    arguments: { owner: "acme", repo, path: frame.path, sha: deployed },
  });
  const file = mcpFile("acme", repo, frame.path, deployed, "e".repeat(40), "first\nfault()");
  expect(run("contents", args, [listing, file])).toMatchObject({
    done: { data: { ...frame, text: "fault()\n" } },
  });
});

test("merge containment distinguishes shipped and later PRs with bounded results", () => {
  const pull = {
    number: 42,
    merged: true,
    merge_commit_sha: merge,
    merged_at: "2026-01-02T00:00:00Z",
  };
  expect(run("pull", { repo, number: 42 }, [membership, mcp(pull)])).toMatchObject({
    done: { data: { merge_commit_sha: merge, merged_at: pull.merged_at } },
  });
  const args = { repo, base: merge, head: deployed };
  expect(run("compare", args, [membership])).toMatchObject({
    call: { operation: "compare", params: { range: merge + "..." + deployed } },
  });
  const row = {
    status: "ahead",
    ahead_by: 21,
    behind_by: 0,
    commits: Array(21).fill({ sha: deployed }),
    files: Array(31).fill(change),
  };
  const step = run("compare", args, [membership, row]);
  if (!("done" in step)) throw new Error("expected comparison");
  const data = step.done.data as any;
  expect(data).toMatchObject({ base_in_head: true, more_commits: true, more_files: true });
  expect(data.commits).toHaveLength(20);
  expect(data.files).toHaveLength(30);
  for (const status of ["behind", "diverged", "identical"])
    expect(run("compare", args, [membership, { status, commits: [], files: [] }])).toMatchObject({
      done: { data: { base_in_head: status === "identical" } },
    });
});

test("commit evidence omits patches, blocked paths and message bodies", () => {
  const args = { repo, sha: deployed };
  expect(run("commit", args, [membership])).toMatchObject({
    call: { operation: "commit", params: { sha: deployed } },
  });
  const row = {
    sha: deployed,
    parents: [{ sha: merge }],
    commit: { message: "title\nbody", committer: { date: "today" } },
    files: [change, { filename: ".env" }],
  };
  const step = run("commit", args, [membership, row]);
  if (!("done" in step)) throw new Error("expected commit");
  expect(step.done.data).toEqual({
    sha: deployed,
    parents: [merge],
    title: "title",
    committed_at: "today",
    files: [{ path: frame.path, status: "modified", changes: 3 }],
    more_files: false,
  });
  expect(() => run("commit", { ...args, repo: "other" }, [membership])).toThrow();
  expect(() =>
    run("compare", { repo: "other", base: merge, head: deployed }, [membership]),
  ).toThrow();
});

// Recorded check run shape from pmdroid/hoot commits/main/check-runs.
const headSha = "2a7ab781b9522664a6bb128f790195b14409b44b";
const checkRow = (i: number, over: Record<string, unknown> = {}) => {
  const sec = String(i % 60).padStart(2, "0");
  return {
    id: 152773871000 + i,
    head_sha: headSha,
    name: `check-${i}`,
    app: { slug: "github-actions" },
    status: "completed",
    conclusion: "success",
    started_at: `2026-12-15T17:59:${sec}Z`,
    completed_at: `2026-12-15T18:00:${sec}Z`,
    ...over,
  };
};
function runChecks(
  args: Record<string, unknown>,
  payload: unknown,
  mode: "oauth" | "exchange" = "exchange",
  extra: unknown[] = [],
) {
  const step = run("checks", args, [...extra, membership, payload], mode);
  if (!("done" in step)) throw new Error("expected checks result");
  expect(checksOutput.safeParse(step.done.data).success).toBe(true);
  return step.done.data as any;
}

test("checks surface failures first, count the page, and report coverage limits", () => {
  const ok20 = Array.from({ length: 20 }, (_, i) => checkRow(i));
  const fail = checkRow(20, { name: "unit-tests", conclusion: "failure" });
  const c1 = runChecks({ repo, git_ref: "main" }, { total_count: 21, check_runs: [...ok20, fail] });
  expect(c1.sha).toBe(headSha);
  expect(c1.partial).toBe(false);
  expect(c1.coverage).toEqual({
    scope: "check runs at 2a7ab78, latest only",
    pages: 1,
    seen: 21,
    total: 21,
    reason: null,
  });
  expect(c1.checks).toHaveLength(20);
  expect(c1.checks[0].id).toBe("152773871020");
  expect(c1.checks[0].conclusion).toBe("failure");
  expect(c1.counts.failure).toBe(1);
  expect(c1.counts.success).toBe(20);

  const page50 = Array.from({ length: 50 }, (_, i) => checkRow(i));
  const more = runChecks({ repo, git_ref: "main" }, { total_count: 120, check_runs: page50 });
  expect(more.partial).toBe(true);
  expect(more.coverage).toMatchObject({ seen: 50, total: 120, reason: "more_pages" });

  const p2 = runChecks(
    { repo, git_ref: headSha, page: 2 },
    { total_count: 75, check_runs: page50.slice(0, 25) },
  );
  expect(p2.partial).toBe(false);
  expect(p2.coverage.scope).toBe("check runs at 2a7ab78, latest only, page 2");

  const unk = runChecks({ repo, git_ref: "main" }, { check_runs: [checkRow(1)] });
  expect(unk.partial).toBe(true);
  expect(unk.coverage.reason).toBe("unknown_total");

  const failed25 = Array.from({ length: 25 }, (_, i) => checkRow(i, { conclusion: "failure" }));
  const cap = runChecks({ repo, git_ref: "main" }, { total_count: 25, check_runs: failed25 });
  expect(cap.checks).toHaveLength(20);
  expect(cap.checks[0].id).toBe("152773871024");
  expect(cap.partial).toBe(true);
  expect(cap.coverage.reason).toBe("row_cap");
  expect(cap.counts.failure).toBe(25);
});

test("checks pin SHAs, handle empty pages, count every bucket, and reject mismatches", () => {
  const empty = runChecks({ repo, git_ref: "main" }, { total_count: 0, check_runs: [] });
  expect(empty.sha).toBeNull();
  expect(empty.partial).toBe(false);
  expect(empty.coverage.seen).toBe(0);
  expect(runChecks({ repo, git_ref: headSha }, { total_count: 0, check_runs: [] }).sha).toBe(
    headSha,
  );

  for (const git_ref of ["main", headSha.slice(0, 7)])
    expect(() => run("checks", { repo, git_ref, page: 2 }, [])).toThrow();
  const p2Call = run("checks", { repo, git_ref: headSha, page: 2 }, [membership]) as any;
  expect(p2Call.call.params.ref).toBe(headSha);
  expect(p2Call.call.query).toEqual({ per_page: 50, page: 2, filter: "latest" });

  const alt = "b".repeat(40);
  const bad = [
    [{ repo, git_ref: "main" }, [checkRow(1), checkRow(2, { head_sha: alt })]],
    [{ repo, git_ref: alt }, [checkRow(1)]],
    [{ repo, git_ref: "main" }, [checkRow(1, { id: "bad" })]],
  ] as const;
  for (const [args, check_runs] of bad)
    expect(() => run("checks", args, [membership, { total_count: 2, check_runs }])).toThrow();

  const allCall = run("checks", { repo, git_ref: "main", filter: "all" }, [membership]) as any;
  expect(allCall.call.query).toEqual({ per_page: 50, page: 1, filter: "all" });
  const sup = runChecks(
    { repo, git_ref: "main", filter: "all" },
    {
      total_count: 2,
      check_runs: [
        checkRow(1, { name: "lint", conclusion: "failure" }),
        checkRow(2, { id: "18446744073709551615", name: "lint", conclusion: "success" }),
      ],
    },
  );
  expect(sup.filter).toBe("all");
  expect(sup.checks[1].id).toBe("18446744073709551615");
  expect([sup.counts.failure, sup.counts.success]).toEqual([1, 1]);

  const kinds = ["skipped", "cancelled", "timed_out", "neutral", "action_required", "stale"];
  const others = [null, "startup_failure", "toString"];
  const states = [
    { status: "queued", conclusion: null },
    { status: "in_progress", conclusion: "success" },
    ...[...kinds, ...others, "success"].map((conclusion) => ({ conclusion })),
  ];
  const b = runChecks(
    { repo, git_ref: "main" },
    { total_count: 12, check_runs: states.map((o, i) => checkRow(i + 1, o)) },
  );
  for (const k of kinds) expect(b.counts[k]).toBe(1);
  expect([b.counts.success, b.counts.failure, b.counts.pending, b.counts.other]).toEqual([
    1, 0, 2, 3,
  ]);
});

test("OAuth checks still fit in 12 requests when membership is on page 10", () => {
  const otherPage = { repositories: Array(30).fill({ owner: { login: "acme" }, name: "other" }) };
  const extra = [
    { installations: [{ id: 7, account: { login: "acme" } }] },
    ...Array(9).fill(otherPage),
  ];
  const args = { repo, git_ref: "main" };
  const step = run("checks", args, [...extra, membership], "oauth") as any;
  expect(step.call.operation).toBe("checks");
  expect(runChecks(args, { total_count: 1, check_runs: [checkRow(1)] }, "oauth", extra).sha).toBe(
    headSha,
  );
});

const schema = (n: string) => githubTools.tools.find((t) => t.name === n)!.output!;
function runTool(op: "workflows" | "runs" | "run", t: string, a: any, res: unknown[]) {
  const step = run(op, a, [membership, ...res]);
  if (!("done" in step)) throw new Error(`expected ${op}`);
  expect(schema(t).safeParse(step.done.data).success).toBe(true);
  return step.done.data as any;
}
const runs = (a: any, res: unknown[]) => runTool("runs", "list_workflow_runs", a, res);
const act = (id: number, over: Record<string, unknown> = {}) => {
  const ts = `2026-12-15T18:3${Math.min(9, id % 10)}`;
  return {
    id,
    workflow_id: 454547110,
    name: "CI",
    run_number: 100 + id,
    run_attempt: 1,
    event: "push",
    head_branch: "main",
    head_sha: headSha,
    pull_requests: [],
    status: "completed",
    conclusion: "success",
    created_at: `${ts}:00Z`,
    run_started_at: `${ts}:00Z`,
    updated_at: `${ts}:30Z`,
    html_url: `https://github.com/ACME/hoot/actions/runs/${id}`,
    ...over,
  };
};
const win = { start: "2026-12-15T18:00:00Z", end: "2026-12-15T19:00:00Z" };

test("runs sort failures first across pages, dedupe, keep pr_base, and enforce caps", () => {
  const pr2 = act(2, {
    event: "pull_request",
    head_branch: "feat/x",
    pull_requests: [{ base: { ref: "main" } }],
  });
  const new1 = { created_at: "2026-12-15T18:59:00Z", updated_at: "2026-12-15T18:59:30Z" };
  const fail = act(3, { conclusion: "failure", created_at: "2026-12-15T18:20:00Z" });
  const r = runs({ repo, ...win }, [
    { total_count: 4, workflow_runs: [act(1, new1), pr2] },
    { total_count: 4, workflow_runs: [pr2, fail] },
  ]);
  expect([r.partial, r.runs.map((x: any) => x.id)]).toEqual([false, ["3", "1", "2"]]);
  expect(r.coverage).toMatchObject({ pages: 2, seen: 3, total: 4, reason: null });
  expect(r.counts).toMatchObject({ failure: 1, success: 2, pending: 0, other: 0 });
  expect(r.runs[2]).toMatchObject({ id: "2", branch: "feat/x", pr_base: "main" });
  const brCall = run("runs", { repo, ...win, branch: "release/v1.2" }, [membership]) as any;
  expect(brCall.call.query.branch).toBe("release/v1.2");

  const p50 = (base: number, total_count = 1500) => ({
    total_count,
    workflow_runs: Array.from({ length: 50 }, (_, i) => act(base + i)),
  });
  const six = Array.from({ length: 6 }, (_, i) => p50(i * 100 + 1));
  expect(runs({ repo, ...win }, six).coverage).toMatchObject({ pages: 6, reason: "search_cap" });
  expect(runs({ repo, ...win }, six).partial).toBe(true);
  const other = { repositories: Array(30).fill({ owner: { login: "acme" }, name: "other" }) };
  const reqs = [...Array(8).fill(other), membership, ...[1, 101, 201].map((b) => p50(b, 200))];
  const budget = run("runs", { repo, ...win }, reqs) as any;
  expect("done" in budget && schema("list_workflow_runs").safeParse(budget.done.data).success).toBe(
    true,
  );
  expect(budget.done.data.coverage).toMatchObject({ pages: 3, reason: "request_budget" });
  expect(budget.done.data.partial).toBe(true);
});

test("runs handle empty windows, workflow_id filter, and invalid ranges", () => {
  const tz = { start: "2026-12-15T20:00:00+02:00", end: "2026-12-15T21:00:00+02:00" };
  const empty = runs({ repo, ...tz }, [{ total_count: 0, workflow_runs: [] }]);
  expect(empty).toMatchObject({ ...win, time_field: "created", partial: false });
  expect(empty.coverage.seen).toBe(0);
  expect(empty.coverage.scope).toMatch(/runs created before the window and re-run inside it/);

  const wf = runs({ repo, ...win, workflow_id: "454547110" }, [
    { total_count: 2, workflow_runs: [act(1), act(2, { workflow_id: 99 })] },
  ]);
  expect([wf.runs.map((x: any) => x.id), wf.counts.success, wf.coverage.seen]).toEqual([
    ["1"],
    1,
    2,
  ]);
  for (const [start, end] of [
    ["2026-12-15T00:00:00Z", "2026-12-16T00:01:00Z"],
    ["2026-12-15T19:00:00Z", "2026-12-15T18:00:00Z"],
    ["2026-12-15T18:00:00", "2026-12-15T19:00:00Z"],
  ])
    expect(() => run("runs", { repo, start, end }, [])).toThrow();
});

test("workflows, single run lookup, and unknown repo validation", () => {
  const row = (i: number) => ({
    id: 454547100 + i,
    name: `wf-${i}`,
    path: `${i}.yml`,
    state: "active",
  });
  const wfs = runTool("workflows", "list_workflows", { repo }, [
    { total_count: 35, workflows: Array.from({ length: 35 }, (_, i) => row(i)) },
  ]);
  expect(wfs.workflows).toHaveLength(30);
  expect(wfs.coverage).toMatchObject({ pages: 1, seen: 35, total: 35, reason: "row_cap" });
  const keys =
    "attempt,branch,conclusion,created,event,id,name,number,pr_base,sha,started,status,updated,workflow_id";
  const one = runTool("run", "get_workflow_run", { repo, run_id: "49616421435" }, [
    act(49616421435),
  ]);
  expect(Object.keys(one).sort().join(",")).toBe(keys);
  const bad = () => runTool("run", "get_workflow_run", { repo, run_id: "49616421435" }, [act(999)]);
  expect(bad).toThrow();
  expect(() => run("runs", { repo: "missing", ...win }, [membership])).toThrow();
});

const job = (id: number, over: Record<string, unknown> = {}) => ({
  id,
  run_id: 49170469580,
  run_attempt: 1,
  head_sha: headSha,
  name: `job-${id}`,
  status: "completed",
  conclusion: "success",
  started_at: "2026-12-13T22:09:41Z",
  completed_at: "2026-12-13T22:11:10Z",
  html_url: `https://github.com/ACME/hoot/actions/runs/49170469580/job/${id}`,
  steps: [],
  ...over,
});
const runAtt = (
  op: "attempt" | "jobs" | "job",
  tool: string,
  a: any,
  res: unknown[],
  m: "exchange" | "oauth" = "exchange",
) => {
  const step = run(op, a, m === "oauth" ? res : [membership, ...res], m);
  if (!("done" in step)) throw new Error(`expected ${op}`);
  expect(schema(tool).safeParse(step.done.data).success).toBe(true);
  return step.done.data as any;
};

test("attempt, jobs, and first_failed_step diagnose failed attempts and partial re-runs", () => {
  const rid = "49170469580";
  const a1 = runAtt("attempt", "get_workflow_run_attempt", { repo, run_id: rid, attempt: 1 }, [
    act(49170469580, { run_attempt: 1, conclusion: "failure" }),
  ]);
  const a2 = runAtt("attempt", "get_workflow_run_attempt", { repo, run_id: rid, attempt: 2 }, [
    act(49170469580, { run_attempt: 2, conclusion: "success" }),
  ]);
  expect([a1.previous_attempt, a1.conclusion, a2.previous_attempt, a2.sha]).toEqual([
    null,
    "failure",
    1,
    headSha,
  ]);

  const step5 = {
    number: 5,
    name: "Run taiki-e/setup-cross-toolchain-action@v1",
    status: "completed",
    conclusion: "failure",
  };
  const p50 = Array.from({ length: 50 }, (_, i) => job(i + 1));
  const p2Rows = [
    job(51, { conclusion: "cancelled" }),
    job(52, { conclusion: "timed_out" }),
    job(53, { conclusion: "skipped" }),
    job(54, { status: "in_progress", conclusion: null }),
    job(151260277575, {
      conclusion: "failure",
      steps: [{ number: 1, conclusion: "success" }, step5],
    }),
    ...Array.from({ length: 5 }, (_, i) => job(55 + i)),
  ];
  const j1 = runAtt("jobs", "list_workflow_jobs", { repo, run_id: rid, attempt: 1 }, [
    { total_count: 60, jobs: p50 },
    { total_count: 60, jobs: p2Rows },
  ]);
  expect([j1.partial, j1.coverage.pages, j1.coverage.seen]).toEqual([false, 2, 60]);
  expect(j1.counts).toMatchObject({
    failure: 1,
    cancelled: 1,
    timed_out: 1,
    skipped: 1,
    pending: 1,
    success: 55,
  });
  expect(j1.jobs[0]).toMatchObject({
    id: "151260277575",
    first_failed_step: { number: 5, name: step5.name },
  });

  const mixed = runAtt("jobs", "list_workflow_jobs", { repo, run_id: rid, attempt: 2 }, [
    { total_count: 2, jobs: [job(1, { run_attempt: 1 }), job(2, { run_attempt: 2 })] },
  ]);
  expect(mixed.jobs.map((x: any) => [x.id, x.attempt])).toEqual([
    ["2", 2],
    ["1", 1],
  ]);
});

test("jobs enforce budgets, bind run_id/sha, cap job steps, and reject invalid args", () => {
  const rid = "49170469580";
  const other = { repositories: Array(30).fill({ owner: { login: "acme" }, name: "other" }) };
  const jp = { total_count: 60, jobs: Array.from({ length: 50 }, (_, i) => job(i + 1)) };
  const oRes = [
    { installations: [{ id: 7, account: { login: "acme" } }] },
    ...Array(9).fill(other),
    membership,
    jp,
  ];
  const b1 = runAtt("jobs", "list_workflow_jobs", { repo, run_id: rid, attempt: 1 }, oRes, "oauth");
  expect([b1.partial, b1.coverage.pages, b1.coverage.reason]).toEqual([true, 1, "request_budget"]);
  const b2 = run("jobs", { repo, run_id: rid, attempt: 1 }, [
    ...Array(8).fill(other),
    membership,
    ...Array(3).fill({ ...jp, total_count: 160 }),
  ]) as any;
  expect([b2.done.data.partial, b2.done.data.coverage.pages, b2.done.data.coverage.reason]).toEqual(
    [true, 3, "request_budget"],
  );

  const steps55 = Array.from({ length: 55 }, (_, i) => ({
    number: i + 1,
    name: `s-${i + 1}`,
    status: "completed",
    conclusion: i === 44 ? "failure" : "success",
  }));
  const one = runAtt("job", "get_workflow_job", { repo, job_id: "151260277575" }, [
    job(151260277575, { steps: steps55 }),
  ]);
  expect([
    one.steps.length,
    one.partial,
    one.coverage.reason,
    one.first_failed_step?.number,
  ]).toEqual([40, true, "row_cap", 45]);
  expect(JSON.stringify(one)).not.toContain("ACME/hoot/actions");
  expect((run("job", { repo, job_id: "151260277575" }, [membership]) as any).call.params).toEqual({
    owner: "acme",
    repo: "hoot",
    job_id: "151260277575",
  });

  expect(() =>
    runAtt("jobs", "list_workflow_jobs", { repo, run_id: rid, attempt: 1 }, [
      { total_count: 1, jobs: [job(1, { run_id: 99 })] },
    ]),
  ).toThrow();
  expect(() =>
    runAtt("jobs", "list_workflow_jobs", { repo, run_id: rid, attempt: 1 }, [
      { total_count: 2, jobs: [job(1), job(2, { head_sha: "b".repeat(40) })] },
    ]),
  ).toThrow();
  for (const [op, badArgs] of [
    ["attempt", { repo, run_id: rid, attempt: 0 }],
    ["attempt", { repo, run_id: rid, attempt: 51 }],
    ["jobs", { repo, run_id: "abc", attempt: 1 }],
    ["job", { repo, job_id: "bad" }],
  ] as const)
    expect(() => run(op, badArgs, [])).toThrow();
  expect(() => run("job", { repo: "missing", job_id: "151260277575" }, [membership])).toThrow();
});

test("hosted MCP reads preserve public tool projections and validate identity", () => {
  const search = run("search", { repo, query: "rate limiter" }, [
    membership,
    mcp({
      total_count: 1,
      incomplete_results: false,
      items: [{ path: "src/rate.rs", repository: "acme/hoot" }],
    }),
  ]);
  expect(search.done?.data).toEqual({
    paths: ["src/rate.rs"],
    total: 1,
    incomplete: false,
  });
  const searchCall = run("search", { repo, query: "rate limiter" }, [membership]) as any;
  expect(searchCall.call.body.params.arguments).toMatchObject({
    owner: "acme",
    repo,
    query: "rate limiter repo:acme/hoot",
  });
  expect(() =>
    run("search", { repo, query: "x" }, [
      membership,
      mcp({ items: [{ path: "x", repository: "other/hoot" }], total_count: 1 }),
    ]),
  ).toThrow();

  expect(
    run("pulls", { repo, state: "closed" }, [
      membership,
      mcp([
        {
          number: 2,
          title: "Second",
          state: "closed",
          user: { login: "octo" },
          updated_at: "2026-12-02T00:00:00Z",
          base: { repo: { full_name: "acme/hoot" } },
        },
      ]),
    ]).done?.data,
  ).toMatchObject({ items: [{ number: 2, author: "octo" }], possibly_more: false });
  expect(() =>
    run("pulls", { repo }, [
      membership,
      mcp([{ html_url: "https://github.com/other/hoot/pull/2" }]),
    ]),
  ).toThrow();

  expect(
    run("issues", { repo, state: "all" }, [
      membership,
      mcp({
        issues: [
          {
            number: 3,
            title: "Issue",
            state: "OPEN",
            user: { login: "octo" },
            updated_at: "2026-12-02T00:00:00Z",
            html_url: "https://github.com/acme/hoot/issues/3",
          },
        ],
        totalCount: 1,
      }),
    ]).done?.data,
  ).toMatchObject({ items: [{ number: 3, title: "Issue", author: "octo" }] });
  expect(() =>
    run("issues", { repo }, [
      membership,
      mcp({ issues: [{ number: 3, html_url: "https://github.com/other/hoot/issues/3" }] }),
    ]),
  ).toThrow();

  expect(
    run("issue", { repo, number: 17 }, [
      membership,
      mcp({
        issue: {
          number: 17,
          title: "Bug",
          body: "Details",
          state: "open",
          user: { login: "octo" },
          updated_at: "2026-12-02T00:00:00Z",
          html_url: "https://github.com/acme/hoot/issues/17",
        },
      }),
    ]).done?.data,
  ).toMatchObject({ summary: { number: 17, author: "octo" }, body: "Details" });
  expect(() =>
    run("issue", { repo, number: 17 }, [
      membership,
      mcp({ issue: { number: 18, html_url: "https://github.com/acme/hoot/issues/18" } }),
    ]),
  ).toThrow();

  expect(
    run("files", { repo, number: 42 }, [
      membership,
      mcp([
        { filename: "src/a.rs", status: "modified", changes: 2, patch: "hidden" },
        { filename: "src/b.rs", status: "added", changes: 1 },
      ]),
    ]).done?.data,
  ).toEqual({
    files: [
      { path: "src/a.rs", status: "modified", changes: 2 },
      { path: "src/b.rs", status: "added", changes: 1 },
    ],
    limit: 20,
  });

  expect(
    run("reviews", { repo, number: 42, page: 2 }, [
      membership,
      mcp([
        {
          id: 101,
          user: { login: "alice" },
          state: "APPROVED",
          submitted_at: "2026-12-02T00:00:00Z",
          commit_id: "a".repeat(40),
          body: "ok",
        },
      ]),
    ]).done?.data,
  ).toMatchObject({ page: 2, reviews: [{ id: "101", author: "alice", state: "APPROVED" }] });

  expect(
    run("comments", { repo, number: 17, page: 2 }, [
      membership,
      mcp({
        comments: [
          {
            id: 9,
            user: { login: "octo" },
            created_at: "2026-12-01T00:00:00Z",
            updated_at: "2026-12-01T00:00:00Z",
            body: "hello",
            html_url: "https://github.com/acme/hoot/issues/17#issuecomment-9",
          },
        ],
      }),
    ]).done?.data,
  ).toMatchObject({ page: 2, comments: [{ id: "9", author: "octo", excerpt: "hello" }] });

  expect(
    run("release_tag", { repo, tag: "v1.2.0" }, [
      membership,
      mcp({
        id: 1,
        tag_name: "v1.2.0",
        name: "Release",
        draft: false,
        prerelease: false,
        created_at: "2026-12-01T00:00:00Z",
        published_at: "2026-12-02T00:00:00Z",
        target_commitish: "main",
        body: "notes",
        html_url: "https://github.com/acme/hoot/releases/tag/v1.2.0",
      }),
    ]).done?.data,
  ).toMatchObject({ tag: "v1.2.0", notes: "notes", target: "main" });
  expect(() =>
    run("release_tag", { repo, tag: "v1.2.0" }, [
      membership,
      mcp({
        tag_name: "v1.2.0",
        html_url: "https://github.com/other/hoot/releases/tag/v1.2.0",
      }),
    ]),
  ).toThrow();
});

test("hosted MCP reads fall back to REST for OAuth connections", () => {
  const installations = { installations: [{ id: 7, account: { login: "acme" } }] };
  const userRepos = { repositories: [{ owner: { login: "acme" }, name: "hoot" }] };
  const step = run("pull", { repo, number: 42 }, [installations, userRepos], "oauth") as any;
  expect(step.call).toMatchObject({
    operation: "pull_rest",
    params: { owner: "acme", repo, number: 42 },
    query: {},
  });
});

const ciGuide = await Bun.file(import.meta.dir + "/skills/investigate-ci.md").text();
const [fixGuide, historyGuide] = ciGuide.split("## Report CI history");

test("latest merge instructions separate one diagnostic path from retry accounting", () => {
  const tools = [...fixGuide.matchAll(/`((?:github|cursor)_\w+)`/g)].map((m) => m[1]);
  expect(tools).toEqual([
    "github_list_workflow_runs",
    "github_get_workflow_run_attempt",
    "github_list_workflow_jobs",
    "github_get_workflow_job",
    "github_list_check_annotations",
    "cursor_start_task",
  ]);
  expect(fixGuide).toMatch(/state=merged.*base=main.*merged_at.*merge_commit_sha/);
  expect(fixGuide).toMatch(
    /merge_commit_sha.*\n.*event=push.*branch=main.*head_sha.*status=failure/,
  );
  expect(fixGuide).toContain("repeat the same query without `status`");
  expect(fixGuide).toContain("Never substitute an older failure");
  expect(fixGuide).toMatch(/one failed job.*first_failed_step.*Expand only that job/);
  expect(fixGuide).toMatch(
    /cursor_start_task.*run and job links.*file:line.*Skip further code searches/,
  );
  expect(fixGuide).toContain("Stop after proposing if approval is outstanding");
  expect(fixGuide).toMatch(/event=pull_request.*pr_base=main.*head_branch/);
  expect(historyGuide).toMatch(/Omit `status`.*\n.*read each earlier attempt/);
  expect(historyGuide).toContain("`partial: true` result is never “no failures”");
});

// Replay the guide against the plugin's request plans and synthetic GitHub responses.
function mergeFixture(latest: ReturnType<typeof act>[]) {
  const trace: unknown[] = [];
  const pr = run("pull", { repo, number: 42 }, [
    membership,
    mcp({
      number: 42,
      merged: true,
      merged_at: "2026-12-15T18:31:30Z",
      base: { ref: "main" },
      head: { sha: headSha },
      merge_commit_sha: merge,
    }),
  ]);
  if (!("done" in pr)) throw new Error("expected merged PR");
  const { base: branch, merge_commit_sha: head_sha } = pr.done.data as {
    base: string;
    merge_commit_sha: string;
  };
  const builds = [act(1, { head_sha: deployed, conclusion: "failure" }), ...latest];
  function list(status?: string) {
    const args = { repo, ...win, branch, head_sha, event: "push", ...(status && { status }) };
    const request = run("runs", args, [membership]);
    if (!("call" in request)) throw new Error("expected runs request");
    const query = request.call.query!;
    trace.push(["runs", query]);
    const rows = builds.filter(
      (r) =>
        r.head_sha === query.head_sha &&
        r.head_branch === query.branch &&
        (!query.status || r.conclusion === query.status),
    );
    return runs(args, [{ total_count: rows.length, workflow_runs: rows }]);
  }
  const failed = list("failure").runs[0];
  if (!failed) {
    for (const retry of list().runs) {
      if (retry.attempt <= 1) continue;
      const args = { repo, run_id: retry.id, attempt: retry.attempt - 1 };
      const previous = runAtt("attempt", "get_workflow_run_attempt", args, [
        act(Number(retry.id), { head_sha: merge, conclusion: "failure" }),
      ]);
      trace.push(["attempt", previous.run_id, previous.conclusion, retry.conclusion]);
    }
    return trace;
  }
  const args = { repo, run_id: failed.id, attempt: failed.attempt };
  const failedJob = { head_sha: merge, run_id: Number(failed.id), conclusion: "failure" };
  const jobs = [job(11, { ...failedJob, name: "CLI" }), job(12, { ...failedJob, name: "UI" })];
  const listing = runAtt("jobs", "list_workflow_jobs", args, [{ total_count: jobs.length, jobs }]);
  trace.push(["jobs", args]);
  const job_id = listing.jobs.find(
    (j: { name: string; conclusion: string }) => j.name === "CLI" && j.conclusion === "failure",
  ).id;
  const step = { number: 1, name: "CLI tests", conclusion: "failure", status: "completed" };
  const detail = runAtt("job", "get_workflow_job", { repo, job_id }, [
    { ...jobs.find((j) => String(j.id) === job_id), steps: [step] },
  ]);
  trace.push(["job", detail.id, detail.first_failed_step.name]);
  const link = `https://github.com/acme/${repo}/actions/runs/${detail.run_id}`;
  trace.push([
    "propose cursor_start_task",
    failed.sha,
    link,
    link + "/job/" + detail.id,
    "src/cli.test.ts:39",
  ]);
  return trace;
}

const scoped = {
  branch: "main",
  head_sha: merge,
  event: "push",
  created: win.start + ".." + win.end,
};
const failureQuery = ["runs", expect.objectContaining({ ...scoped, status: "failure" })];

test("an older failed build cannot displace the merge, one failed job or its known location", () => {
  const link = "https://github.com/acme/hoot/actions/runs/2";
  expect(mergeFixture([act(2, { head_sha: merge, conclusion: "failure" })])).toEqual([
    failureQuery,
    ["jobs", { repo, run_id: "2", attempt: 1 }],
    ["job", "11", "CLI tests"],
    ["propose cursor_start_task", merge, link, link + "/job/11", "src/cli.test.ts:39"],
  ]);
});

test("empty failure search preserves merge scope and reveals recovery without delegation", () => {
  const reads = [failureQuery, ["runs", { ...scoped, page: 1, per_page: 50 }]];
  expect(mergeFixture([])).toEqual(reads);
  expect(mergeFixture([act(2, { head_sha: merge, run_attempt: 2 })])).toEqual([
    ...reads,
    ["attempt", "2", "failure", "success"],
  ]);
});

test("a feature branch PR into main survives the PR query and incomplete pages stay partial", () => {
  const args = { repo, ...win, event: "pull_request" };
  const plan = run("runs", args, [membership]);
  if (!("call" in plan)) throw new Error("expected PR runs");
  expect(plan.call.query).not.toHaveProperty("branch");
  expect(plan.call.query).toHaveProperty("event", "pull_request");
  const pr = act(4, {
    event: args.event,
    head_branch: "feature",
    pull_requests: [{ base: { ref: "main" } }],
  });
  expect(runs(args, [{ total_count: 1, workflow_runs: [pr] }]).runs[0]).toMatchObject({
    branch: "feature",
    pr_base: "main",
  });
  expect(runs(args, [{ total_count: 1, workflow_runs: [] }])).toMatchObject({
    partial: true,
    coverage: { reason: "incomplete" },
  });
});
