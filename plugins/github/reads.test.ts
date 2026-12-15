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
