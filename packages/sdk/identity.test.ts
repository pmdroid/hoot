import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { isOperation, isPluginId, operationKey, parseOperationKey } from "./identity";
import { sha256 } from "./sha256";
import setup from "./fixtures/setup/manifest.json";
import { operationRefs } from "./setup";

test("operation keys round-trip in the host's <plugin>/<operation> form", () => {
  expect(operationKey("sample_agent", "repositories")).toBe("sample_agent/repositories");
  expect(parseOperationKey("datadog/logs")).toEqual({ plugin: "datadog", operation: "logs" });
  const keys = setup.plugins.flatMap((plugin) =>
    operationRefs(plugin).map(({ operation }) => operationKey(plugin.id, operation)),
  );
  expect(keys.length).toBeGreaterThan(0);
  for (const key of keys) {
    const { plugin, operation } = parseOperationKey(key);
    expect(operationKey(plugin, operation)).toBe(key);
  }
});

test.each([
  "",
  "datadog",
  "datadog/",
  "/logs",
  "datadog/logs/extra",
  "Datadog/logs",
  "data-dog/logs",
  "datadog/lo gs",
  "datadog/1logs",
  "../logs",
  42,
])("rejects the operation key %p", (key) => {
  expect(() => parseOperationKey(key)).toThrow(/Invalid operation reference/);
});

test("plugin ids and operations follow the planner rules", () => {
  expect(isPluginId("github")).toBe(true);
  expect(isPluginId("sample_agent")).toBe(true);
  expect(isPluginId("GitHub")).toBe(false);
  expect(isPluginId("a".repeat(49))).toBe(false);
  expect(isOperation("searchIssues")).toBe(true);
  expect(isOperation("_private")).toBe(false);
  expect(() => operationKey("bad-id", "logs")).toThrow();
});

test("the portable SHA-256 matches node:crypto", () => {
  for (const text of [
    "",
    "abc",
    "a".repeat(55),
    "a".repeat(56),
    "a".repeat(64),
    "é→🦉".repeat(300),
  ])
    expect(sha256(text)).toBe(createHash("sha256").update(text).digest("hex"));
});
