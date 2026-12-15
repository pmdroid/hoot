import { expect, test } from "bun:test";
import { definePlugin, register } from "./index";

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
