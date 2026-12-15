import { expect, test } from "bun:test";
import {
  INVOCATION_VERSION,
  definePlugin,
  defineToolPlugin,
  register,
  type HostInvocation,
} from "./index";
import memoPlanner from "./fixtures/memo/index";
import invocation from "./fixtures/invocation.json";

test("a plugin can request data and finish from replayed results", () => {
  const plugin = definePlugin({
    id: "example",
    run: ({ results }) =>
      results.length
        ? { done: { data: results[0].count, link: "" } }
        : { request: { operation: "count", query: "query Count { count }" } },
  });
  expect(() => definePlugin({ ...plugin, id: "../bad" })).toThrow();
  expect(() => register(plugin, "other")).toThrow();
  const input = { operation: "count", args: {}, results: [] };
  expect(plugin.run(input)).toHaveProperty("request.operation", "count");
  expect(plugin.run({ ...input, results: [{ count: 4 }] })).toEqual({
    done: { data: 4, link: "" },
  });
});

test("the shared invocation example matches the published contract", () => {
  const example: HostInvocation = invocation as HostInvocation;
  expect(example.version).toBe(INVOCATION_VERSION);
  expect(example.revision).toMatch(/^[0-9a-f]{64}$/);
  expect(Object.keys(example).sort()).toEqual([
    "args",
    "capabilities",
    "connection",
    "operation",
    "plugin",
    "revision",
    "tool",
    "version",
    "writes",
  ]);
});

test("tool plugins answer reads, draft writes and commit only confirmed targets", () => {
  expect(memoPlanner.operations).toEqual(["count", "save"]);
  const run = (operation: string, args: any, phase?: any, target?: any) =>
    memoPlanner.run({ operation, args, results: [], phase, target });
  expect(run("count", { text: "a bb" }, "read")).toEqual({
    done: { data: { words: 2, longest: "bb" }, link: "" },
  });
  expect(run("save", { title: "T", body: "x y" }, "preview")).toEqual({
    propose: { summary: "Save memo “T” with 2 words", data: { title: "T", words: 2 } },
  });
  expect(run("save", { title: "T", body: "x" }, "commit", { title: "T", words: 1 })).toEqual({
    done: { data: { saved: true, title: "T" }, link: "" },
  });
  // A write never completes in one step, a read never drafts, and a commit
  // needs the confirmed target. Network steps are not offered.
  for (const [operation, phase, target] of [
    ["save", "read", undefined],
    ["save", "commit", undefined],
    ["count", "preview", undefined],
    ["count", undefined, undefined],
    ["missing", "read", undefined],
  ] as const)
    expect(() => run(operation, { text: "a" }, phase, target)).toThrow();
  expect(() =>
    memoPlanner.run({ operation: "count", args: {}, results: [{}], phase: "read" }),
  ).toThrow();
});

test("tool plugin handlers must be either a read or a preview and commit pair", () => {
  const read = () => ({});
  for (const handlers of [
    { a: {} },
    { a: { read, preview: read, commit: read } },
    { a: { preview: read } },
    { "bad-op": { read } },
    [],
  ])
    expect(() => defineToolPlugin("bad", handlers as any)).toThrow();
  const results = defineToolPlugin("bad_result", { a: { read: () => [] as any } });
  expect(() => results.run({ operation: "a", args: {}, results: [], phase: "read" })).toThrow();
});
