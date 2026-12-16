import { expect, test } from "bun:test";
import plugin from "./index";
import monitor from "./fixtures/monitor.json";
import monitors from "./fixtures/monitors.json";
import logCounts from "./fixtures/log-counts.json";
import metrics from "./fixtures/metrics.json";
import logs from "./fixtures/logs.json";
import spans from "./fixtures/spans.json";
import { iso } from "../window";

const scope = { service: "checkout", environment: "prod", minutes: 30, now: 1765762200 };

function run(operation: string, args: Record<string, any>, results: any[] = []): any {
  return plugin.run({ operation, args, results });
}
const plan = (operation: string, args: Record<string, any> = {}) =>
  run(operation, { minutes: 30, now: scope.now, ...args }).call;
const done = (operation: string, args: Record<string, any>, response: unknown) =>
  run(operation, args, [response]).done;

// Values in the fixtures that must stay in Datadog.
const PRIVATE = /private|secret|4111|@example\.org|Bearer/;

test("alert default and monitor searches plan bounded queries", () => {
  expect(run("alerts", {})).toEqual({
    call: {
      operation: "alerts",
      params: {},
      body: null,
      query: { query: "status:alert", per_page: 10 },
    },
  });
  expect(plan("alerts", { query: "ignored" }).query.query).toBe("status:alert");
  expect(plan("monitors", { query: "checkout" }).query).toEqual({
    query: "checkout",
    per_page: 10,
  });
  expect(plan("monitors", { query: null }).query).toEqual({ query: "", per_page: 10 });
});

test("monitor summaries keep only id, label, state and type", () => {
  const data = done("monitors", {}, monitors).data;
  expect(data).toEqual({
    source: "datadog",
    total: 12,
    monitors: [
      { id: 101, name: "Checkout p99 latency", state: "Alert", type: "query alert" },
      { id: 102, name: "Checkout error rate", state: "Warn", type: "metric alert" },
    ],
  });
  expect(JSON.stringify(data)).not.toMatch(PRIVATE);
  const many = {
    monitors: Array(15).fill({ id: 1, name: "n".repeat(300), status: "OK", type: "metric alert" }),
  };
  const bounded = done("alerts", {}, many).data;
  expect(bounded.monitors).toHaveLength(10);
  expect(bounded.monitors[0].name).toHaveLength(120);
  expect(bounded.total).toBeNull();
  expect(done("monitors", {}, { monitors: [] }).data.monitors).toEqual([]);
});

test("one monitor returns thresholds, alerting groups and safe tags only", () => {
  expect(run("monitor", { monitor_id: 101 })).toEqual({
    call: {
      operation: "monitor",
      params: { monitor_id: 101 },
      body: null,
      query: { group_states: "alert,warn,no data" },
    },
  });
  const data = done("monitor", { monitor_id: 101 }, monitor).data;
  expect(data).toMatchObject({
    id: 101,
    name: "Checkout p99 latency",
    type: "query alert",
    state: "Alert",
    priority: 2,
    created: "2025-12-01T00:00:00.000Z",
    modified: "2025-12-15T01:20:00.000Z",
    thresholds: {
      critical: 2,
      warning: 1.5,
      critical_recovery: 1.8,
      warning_recovery: 1.2,
    },
    partial: true,
  });
  expect(data.groups).toHaveLength(10);
  expect(data.groups[0]).toEqual({
    status: "Alert",
    last_triggered: iso(1765761600000),
    last_resolved: iso(1765750000000),
    tags: { service: "checkout", env: "prod" },
    other_tags: false,
  });
  expect(data.groups[1]).toMatchObject({
    status: "Warn",
    tags: {},
    other_tags: true,
  });
  expect(data.groups[2]).toMatchObject({ tags: {}, other_tags: true });
  expect(JSON.stringify(data)).not.toMatch(PRIVATE);
  expect(JSON.stringify(data)).not.toContain("private-host");
});

test("simple monitors have empty thresholds and groups, and bad monitor responses fail", () => {
  const simple = done(
    "monitor",
    { monitor_id: 102 },
    {
      id: 102,
      name: "Simple",
      type: "service check",
      overall_state: "OK",
      priority: null,
      created: null,
      modified: null,
    },
  ).data;
  expect(simple).toEqual({
    id: 102,
    name: "Simple",
    type: "service check",
    state: "OK",
    priority: null,
    created: null,
    modified: null,
    thresholds: {},
    groups: [],
    partial: false,
  });
  for (const monitor_id of [0, -1, 1.5, "101/mute"])
    expect(() => run("monitor", { monitor_id })).toThrow();
  for (const bad of [
    null,
    { errors: ["Forbidden"] },
    { error: "private" },
    { meta: { status: "timeout" } },
    { name: "x", overall_state: "OK" },
    { id: 101, name: "x", overall_state: "OK", state: { groups: "private" } },
  ])
    expect(() => done("monitor", { monitor_id: 101 }, bad)).toThrow();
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
  expect(plan("logs", { query: "" }).body).toEqual({
    filter: { query: "*", from: "now-30m", to: "now" },
    sort: "-timestamp",
    page: { limit: 10 },
  });
  expect(plan("logs", { query: "payment timeout" }).body.filter.query).toBe('"payment timeout"');
  expect(plan("logs", { query: "5f2b9c0e1a3d4b6c" }).body.filter.query).toBe('"5f2b9c0e1a3d4b6c"');
  expect(plan("traces", { query: "5f2b9c0e1a3d4b6c" }).body.filter.query).toBe(
    "trace_id:5f2b9c0e1a3d4b6c",
  );
  expect(plan("traces", { query: "5F2B9C0E1A3D4B6C00" }).body.filter.query).toBe(
    "trace_id:5F2B9C0E1A3D4B6C00",
  );
  // Fewer than 16 hex digits or any non-hex character is a phrase.
  expect(plan("traces", { query: "5f2b9c0e1a3d4b6" }).body.filter.query).toBe('"5f2b9c0e1a3d4b6"');
  expect(plan("traces", { query: "5f2b9c0e1a3d4b6z" }).body.filter.query).toBe(
    '"5f2b9c0e1a3d4b6z"',
  );
  expect(plan("traces", { ...scope, query: "x" }).body.filter.query).toBe(
    'service:checkout env:prod "x"',
  );
});

test("log counts plan one aggregate body, fixed facets and reject free facets", () => {
  expect(
    plan("log_counts", {
      query: "payment timeout",
      service: "checkout",
      environment: "prod",
      status: "error",
      group_by: "error_kind",
    }).body,
  ).toEqual({
    compute: [
      { aggregation: "count", type: "total" },
      { aggregation: "count", type: "timeseries", interval: "150s" },
    ],
    filter: {
      query: 'service:checkout env:prod status:error "payment timeout"',
      from: "now-30m",
      to: "now",
    },
    group_by: [
      {
        facet: "@error.kind",
        limit: 11,
        sort: { order: "desc", type: "measure", aggregation: "count" },
        total: true,
      },
    ],
  });
  expect(plan("log_counts", { group_by: "http_status" }).body.group_by[0].facet).toBe(
    "@http.status_code",
  );
  expect(plan("log_counts", {}).body).not.toHaveProperty("group_by");
  for (const group_by of ["@usr.email", "host", 7])
    expect(() => run("log_counts", { minutes: 30, now: scope.now, group_by })).toThrow();
  expect(
    plan("logs", { query: "timeout", service: "checkout", status: "error" }).body.filter.query,
  ).toBe('service:checkout status:error "timeout"');
});

test("log count projection caps ten groups, folds unsafe values into other and keeps privacy", () => {
  const data = done(
    "log_counts",
    { minutes: 30, now: scope.now, service: "checkout", group_by: "service" },
    logCounts,
  ).data;
  expect(data).toMatchObject({
    source: "datadog",
    type: "log_counts",
    service: "checkout",
    environment: null,
    minutes: 30,
    as_of_unix: scope.now,
    bucket_seconds: 150,
    start: "2025-12-15T01:00:00.000Z",
    bucket_start: "2025-12-15T01:00:00.000Z",
    total: 52000,
    partial: true,
  });
  expect(data.groups).toHaveLength(10);
  expect(data.groups[0]).toEqual({
    value: "checkout",
    count: 12000,
    buckets: Array(12).fill(1000),
  });
  expect(data.groups.find((g: any) => g.value === "other")).toMatchObject({ count: 3500 });
  expect(data.groups.some((g: any) => g.value.includes("private-host"))).toBe(false);
  expect(data.groups.map((g: any) => g.count)).toEqual([
    12000, 8000, 6000, 5000, 4000, 3500, 3000, 2500, 2000, 1500,
  ]);
  expect(JSON.stringify(data)).not.toMatch(PRIVATE);
});

test("log count empty, warning, timeout, range coverage and failure cases stay distinct", () => {
  const args = { minutes: 30, now: scope.now, group_by: "status" };
  const empty = done("log_counts", args, { meta: { status: "done" }, data: { buckets: [] } }).data;
  expect(empty).toMatchObject({ total: 0, groups: [], partial: false });
  expect(empty).not.toHaveProperty("coverage");
  const warned = done("log_counts", args, {
    meta: {
      status: "timeout",
      warnings: [{ code: "retention_limit", detail: "private-warning" }],
    },
    data: { buckets: [] },
  }).data;
  expect(warned.partial).toBe(true);
  expect(JSON.stringify(warned)).not.toMatch(PRIVATE);
  const ranged = done(
    "log_counts",
    {
      start: "2025-12-15T00:30:00Z",
      end: "2025-12-15T01:30:00Z",
      now: scope.now,
      group_by: "status",
    },
    {
      meta: { status: "done", warnings: [{ code: "retention_limit", detail: "private-warning" }] },
      data: { buckets: [] },
    },
  ).data;
  expect(ranged.coverage).toMatchObject({
    mode: "absolute",
    status: "partial",
    retention: "limited",
    sampling: "possible",
  });
  expect(ranged).not.toHaveProperty("minutes");
  for (const bad of [
    null,
    { errors: ["Forbidden"] },
    { error: "private" },
    { data: { buckets: "private" } },
    { data: { buckets: [{}] } },
  ])
    expect(() => done("log_counts", args, bad)).toThrow();
});

test("reject mismatched telemetry even beyond the displayed rows", () => {
  for (const [operation, data] of [
    ["logs", logs],
    ["traces", spans],
    ["metrics", metrics],
  ] as const) {
    for (const mismatch of [{ service: "other" }, { environment: "dev" }]) {
      expect(() => done(operation, { ...scope, ...mismatch }, data)).toThrow();
    }
  }
  expect(() => done("logs", scope, { data: [...Array(10).fill(logs.data[0]), {}] })).toThrow();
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
  const rows = done("logs", { minutes: 30, now: scope.now }, { data: Array(25).fill(item) }).data
    .rows;
  expect(rows).toHaveLength(10);
  expect(rows[0].id).toHaveLength(100);
  expect(rows[0].status).toBeNull();
  expect(rows[0].http_status).toBeNull();
});

test("metric summaries aggregate valid samples per series", () => {
  expect(
    plan("metrics", { ...scope, aggregation: "avg", metric: "system.cpu.user" }).query,
  ).toEqual({
    from: scope.now - 1800,
    to: scope.now,
    query: "avg:system.cpu.user{service:checkout,env:prod}",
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
  const series = Array(8).fill({ scope: "service:checkout,env:prod", pointlist: [[1, 2]] });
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
