import { expect, test } from "bun:test";
import plugin from "./index";
import monitors from "./fixtures/monitors.json";
import metrics from "./fixtures/metrics.json";
import logs from "./fixtures/logs.json";
import spans from "./fixtures/spans.json";

const scope = { service: "checkout", environment: "prod", minutes: 30, now: 1765762200 };

function run(operation: string, args: Record<string, any>, results: any[] = []): any {
  return plugin.run({ operation, args, results });
}
const plan = (operation: string, args: Record<string, any> = {}) =>
  run(operation, args).read.options;
const done = (operation: string, args: Record<string, any>, response: unknown) =>
  run(operation, args, [response]).done;

// Values in the fixtures that must stay in Datadog.
const PRIVATE = /private|secret|4111|@example\.org|Bearer/;

test("alert default and monitor searches plan bounded queries", () => {
  expect(run("alerts", {})).toEqual({
    read: { operation: "alerts", options: { query: "status:alert", limit: 10 } },
  });
  expect(plan("alerts", { query: "ignored" }).query).toBe("status:alert");
  expect(plan("monitors", { query: "checkout" })).toEqual({ query: "checkout", limit: 10 });
  expect(plan("monitors", { query: null })).toEqual({ query: "", limit: 10 });
});

test("monitor summaries keep only id, label and state", () => {
  const data = done("monitors", {}, monitors).data;
  expect(data).toEqual({
    source: "datadog",
    total: 12,
    monitors: [
      { id: 101, name: "Checkout p99 latency", state: "Alert" },
      { id: 102, name: "Checkout error rate", state: "Warn" },
    ],
  });
  expect(JSON.stringify(data)).not.toMatch(PRIVATE);
  const many = { monitors: Array(15).fill({ id: 1, name: "n".repeat(300), status: "OK" }) };
  const bounded = done("alerts", {}, many).data;
  expect(bounded.monitors).toHaveLength(10);
  expect(bounded.monitors[0].name).toHaveLength(120);
  expect(bounded.total).toBeNull();
  expect(done("monitors", {}, { monitors: [] }).data.monitors).toEqual([]);
});

test("monitor labels must be present, bounded and free of control characters", () => {
  const one = (m: object) => () =>
    done("monitors", {}, { monitors: [{ id: 1, name: "a", status: "OK", ...m }] });
  for (const bad of [
    { name: "" },
    { name: "  " },
    { name: 7 },
    { status: null },
    { name: "a\u0000b" },
    { status: "Alert\n" },
    { name: "é".repeat(257) },
    { id: "101" },
    { id: -1 },
    { id: 1.5 },
  ])
    expect(one(bad)).toThrow();
  expect(one({ name: "é".repeat(256) })).not.toThrow();
  expect(one({ name: "🦉 checkout" })).not.toThrow();
});

test("log and trace terms quote phrases and recognise trace IDs", () => {
  expect(plan("logs", { query: "" })).toEqual({ term: "", limit: 10 });
  expect(plan("logs", { query: "payment timeout" }).term).toBe('"payment timeout"');
  expect(plan("logs", { query: "5f2b9c0e1a3d4b6c" }).term).toBe('"5f2b9c0e1a3d4b6c"');
  expect(plan("traces", { query: "5f2b9c0e1a3d4b6c" }).term).toBe("trace_id:5f2b9c0e1a3d4b6c");
  expect(plan("traces", { query: "5F2B9C0E1A3D4B6C00" }).term).toBe("trace_id:5F2B9C0E1A3D4B6C00");
  // Fewer than 16 hex digits or any non-hex character is a phrase.
  expect(plan("traces", { query: "5f2b9c0e1a3d4b6" }).term).toBe('"5f2b9c0e1a3d4b6"');
  expect(plan("traces", { query: "5f2b9c0e1a3d4b6z" }).term).toBe('"5f2b9c0e1a3d4b6z"');
  // Service, environment and time are never planned by the plugin.
  expect(Object.keys(plan("traces", { ...scope, query: "x" }))).toEqual(["term", "limit"]);
});

test("log summaries exclude bodies, tags, custom attributes and secrets", () => {
  const data = done("logs", { ...scope, query: "timeout" }, logs).data;
  expect(data).toEqual({
    source: "datadog",
    type: "logs",
    service: "checkout",
    environment: "prod",
    minutes: 30,
    as_of_unix: 1765762200,
    rows: [
      {
        id: "AQAAAYvLog1",
        time: "2026-12-15T01:20:00.000Z",
        end: null,
        status: "error",
        service: "checkout",
        span_id: null,
        parent_id: null,
        type: null,
        trace_id: "5f2b9c0e1a3d4b6c",
        http_status: 504,
        error_kind: "TimeoutError",
      },
    ],
  });
  expect(JSON.stringify(data)).not.toMatch(PRIVATE);
});

test("trace summaries keep span identity and timing only", () => {
  const data = done("traces", { minutes: 15, now: 1, query: "" }, spans).data;
  expect(data.service).toBeNull();
  expect(data.environment).toBeNull();
  expect(data.rows[0]).toMatchObject({
    id: "AwAAAYvSpan1",
    time: "2026-12-15T01:19:59.100Z",
    end: "2026-12-15T01:20:01.300Z",
    service: "checkout",
    span_id: "1234567890",
    parent_id: "0",
    type: "web",
    trace_id: "5f2b9c0e1a3d4b6c",
    http_status: 504,
    error_kind: "TimeoutError",
  });
  expect(JSON.stringify(data)).not.toMatch(PRIVATE);
});

test("event rows are capped and long or odd values are bounded", () => {
  const item = {
    id: "x".repeat(500),
    attributes: { status: 5, attributes: { http: { status_code: -1 } } },
  };
  const rows = done("logs", scope, { data: Array(25).fill(item) }).data.rows;
  expect(rows).toHaveLength(10);
  expect(rows[0].id).toHaveLength(100);
  expect(rows[0].status).toBeNull();
  expect(rows[0].http_status).toBeNull();
});

test("metric summaries aggregate valid samples per series", () => {
  expect(plan("metrics", { ...scope, aggregation: "avg", metric: "system.cpu.user" })).toEqual({
    query: "avg:system.cpu.user",
  });
  const data = done(
    "metrics",
    { ...scope, aggregation: "avg", metric: "system.cpu.user" },
    metrics,
  ).data;
  expect(data.type).toBe("metrics");
  expect(data.rows).toEqual([
    { samples: 3, latest_ms_value: [1765760580000, 8.25], min: 8.25, max: 40 },
    { samples: 0, latest_ms_value: null, min: null, max: null },
  ]);
  expect(JSON.stringify(data)).not.toMatch(PRIVATE);
  const series = Array(8).fill({ pointlist: [[1, 2]] });
  expect(done("metrics", scope, { series }).data.rows).toHaveLength(5);
  expect(() => done("metrics", scope, { series: [{}] })).toThrow();
});

test("errors, timeouts and malformed responses fail instead of summarising", () => {
  for (const [operation, key] of [
    ["alerts", "monitors"],
    ["monitors", "monitors"],
    ["metrics", "series"],
    ["logs", "data"],
    ["traces", "data"],
  ]) {
    for (const bad of [
      {},
      { [key]: "private" },
      { [key]: [], errors: ["Forbidden"] },
      { [key]: [], error: "private" },
      { [key]: [], meta: { status: "timeout" } },
      null,
      "private",
    ])
      expect(() => done(operation, scope, bad)).toThrow("Failed Datadog lookup");
  }
});

test("unknown operations never plan a read", () => {
  for (const operation of ["validate", "events", "Monitors"])
    expect(() => run(operation, {})).toThrow();
});
