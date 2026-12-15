import { expect, test } from "bun:test";
import { defineRestPlugin } from "./index";
import fixture from "./fixtures/rest/index";

const step = (operation: string, args: Record<string, any> = {}, results: any[] = []) =>
  fixture.run({ operation, args, results });

test("a REST plugin plans one read, then projects the replayed response", () => {
  expect(step("items")).toEqual({
    read: { operation: "items", options: { limit: 5, state: "open" } },
  });
  expect(step("items", { limit: 12 })).toHaveProperty("read.options.limit", 12);
  expect(step("account")).toEqual({ read: { operation: "account", options: {} } });
  const response = { items: [{ id: "a1", title: "Checkout", secret: "private" }] };
  expect(step("items", {}, [response])).toEqual({
    done: { data: { items: [{ id: "a1", title: "Checkout" }] }, link: "" },
  });
});

test("unknown operations, extra steps and malformed input are rejected", () => {
  for (const operation of ["secret", "toString", "__proto__", "constructor"])
    expect(() => step(operation)).toThrow("Unknown REST operation");
  expect(() => step("items", {}, [{ items: [] }, { items: [] }])).toThrow("Invalid REST step");
  expect(() => fixture.run({ operation: "items", args: null as any, results: [] })).toThrow();
  expect(() => step("items", {}, [{ items: "private" }])).toThrow();
  expect(() => step("account", {}, [{}])).toThrow();
});

test("plans may only carry named scalar options", () => {
  const plan = (options: unknown) =>
    defineRestPlugin("sample", {
      read: { plan: () => options as any, project: () => ({}) },
    }).run({ operation: "read", args: {}, results: [] });
  expect(plan({ limit: 3, open: true, q: "x" })).toHaveProperty("read.options.limit", 3);
  for (const bad of [
    [],
    null,
    { nested: { a: 1 } },
    { list: [1] },
    { limit: 2.5 },
    { limit: Number.MAX_VALUE },
    { "bad-key": 1 },
    { long: "x".repeat(257) },
  ])
    expect(() => plan(bad)).toThrow("Invalid REST options");
});

test("results must be plain objects and the link stays empty", () => {
  for (const data of [[], "text", 4, null, new Map()]) {
    const plugin = defineRestPlugin("sample", { read: { project: () => data as any } });
    expect(() => plugin.run({ operation: "read", args: {}, results: [{}] })).toThrow(
      "Invalid REST result",
    );
  }
});

test("registration rejects malformed handlers", () => {
  expect(() => defineRestPlugin("../bad", { read: { project: () => ({}) } })).toThrow();
  expect(() => defineRestPlugin("sample", { "bad name": { project: () => ({}) } })).toThrow();
  expect(() => defineRestPlugin("sample", { read: {} as any })).toThrow();
  expect(() =>
    defineRestPlugin("sample", { read: { plan: 1 as any, project: () => ({}) } }),
  ).toThrow();
});
