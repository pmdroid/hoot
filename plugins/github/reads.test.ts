import { expect, test } from "bun:test";
import plugin from "./index";
import access from "./access";
import { defineAccess, http } from "../../packages/sdk/access";

const membership = { repositories: [{ owner: { login: "ACME" }, name: "hoot" }] };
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
  const file = { type: "file", path: args.path, encoding: "base64", content: btoa("plain text") };
  expect(run("contents", args, [membership])).toMatchObject({
    call: {
      operation: "contents",
      params: { owner: "acme", repo: "hoot", path: args.path },
      query: { ref: "release/v1" },
    },
  });
  for (const bad of [
    { type: "symlink" },
    { path: "other" },
    { submodule_git_url: "other" },
    { content: "/w==" },
    { content: "AA==" },
    { content: "A===" },
    { content: btoa("ok\n-----BEGIN PRIVATE KEY-----") },
  ]) {
    expect(() => run("contents", args, [membership, { ...file, ...bad }])).toThrow();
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
  const versions: Record<string, string> = { main: "updated", [deployed]: "fault()" };
  const args = { repo, ...frame, git_ref: deployed };
  const step = run("contents", args, [listing]);
  if (!("call" in step)) throw new Error("expected file request");
  const ref = String(step.call.query?.ref ?? "main");
  expect(ref).toBe(deployed);
  const file = {
    path: frame.path,
    type: "file",
    encoding: "base64",
    content: btoa("first\n" + versions[ref]),
  };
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
  expect(run("pull", { repo, number: 42 }, [membership, pull])).toMatchObject({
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
