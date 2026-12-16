import { expect, test } from "bun:test";
import { toolManifest, z } from "../../packages/sdk/tools";
import plugin from "./index";
import datadog from "./tools";

const manifest = () => JSON.parse(toolManifest([datadog])).providers[0];
const byName = () => new Map<string, any>(manifest().tools.map((t: any) => [t.name, t]));
const schema = (name: string) => z.fromJSONSchema(byName().get(name).parameters);

test("the public Datadog tools and the Apps test bind to the reviewed planner operations", () => {
  expect(manifest().tools.map((t: any) => [t.name, t.operation, t.access, t.capabilities])).toEqual(
    [
      ["datadog_count_logs", "log_counts", "read", ["datadog"]],
      ["datadog_count_logs_range", "log_counts", "read", ["datadog"]],
      ["datadog_get_monitor", "monitor", "read", ["datadog"]],
      ["datadog_list_alerting_monitors", "alerts", "read", ["datadog"]],
      ["datadog_list_monitors", "monitors", "read", ["datadog"]],
      ["datadog_query_metrics", "metrics", "read", ["datadog"]],
      ["datadog_query_metrics_range", "metrics", "read", ["datadog"]],
      ["datadog_search_events", "history", "read", ["datadog"]],
      ["datadog_search_logs", "logs", "read", ["datadog"]],
      ["datadog_search_logs_range", "logs", "read", ["datadog"]],
      ["datadog_search_traces", "traces", "read", ["datadog"]],
      ["datadog_search_traces_range", "traces", "read", ["datadog"]],
    ],
  );
  expect([...plugin.operations!].sort()).toEqual([
    "alerts",
    "history",
    "log_counts",
    "logs",
    "metrics",
    "monitor",
    "monitors",
    "setup_validate",
    "traces",
  ]);
  expect(manifest().legacy).toHaveLength(2);
});

test("each example plans one read for its bound operation", () => {
  for (const t of manifest().tools) {
    const step: any = plugin.run({
      operation: t.operation,
      args: { ...t.example, now: 1765762200 },
      results: [],
    });
    expect(step.call.operation, t.name).toBe(t.operation);
  }
});

test("active alerts and monitor search stay distinct", () => {
  const tools = byName();
  const alerts = tools.get("datadog_list_alerting_monitors");
  const search = tools.get("datadog_list_monitors");
  expect(alerts.parameters.properties).toEqual({});
  expect(alerts.example).toEqual({});
  expect(alerts.description).toMatch(/alerting now/);
  expect(alerts.description).toContain("datadog_list_monitors");
  expect(search.description).toMatch(/any state/);
  expect(search.description).toContain("datadog_list_alerting_monitors");
  // The alert lookup ignores any query and always asks for alerting monitors.
  expect(plugin.run({ operation: "alerts", args: {}, results: [] })).toEqual({
    call: {
      operation: "alerts",
      params: {},
      body: null,
      query: { query: "status:alert", per_page: 10 },
    },
  });
  expect(plugin.run({ operation: "monitors", args: {}, results: [] })).toEqual({
    call: { operation: "monitors", params: {}, body: null, query: { query: "", per_page: 10 } },
  });
  expect(schema("datadog_list_alerting_monitors").safeParse({ query: "checkout" }).success).toBe(
    false,
  );
  expect(schema("datadog_list_monitors").safeParse({}).success).toBe(true);
});

test("only get_monitor requires a monitor ID", () => {
  for (const t of manifest().tools) {
    const fields = Object.keys(t.parameters.properties);
    expect(
      fields.some(
        (f) =>
          /monitor|_id$|^id$/.test(f) &&
          !(
            f === "monitor_id" && ["datadog_search_events", "datadog_get_monitor"].includes(t.name)
          ),
      ),
      t.name,
    ).toBe(false);
    if (t.name === "datadog_get_monitor") expect(t.parameters.required).toEqual(["monitor_id"]);
    else expect(t.parameters.required ?? [], t.name).not.toContain("monitor_id");
  }
});

test("descriptions and instructions explain units, filters, trace IDs and aggregation", () => {
  const tools = byName();
  const p = manifest();
  expect(p.instructions).toMatch(/minutes ending now, 1 to 1440/);
  expect(p.instructions).toMatch(/service and environment as separate tags/);
  expect(p.instructions).toMatch(/hex trace ID belongs in datadog_search_traces/);
  expect(p.instructions).toMatch(/aggregation combines every matching series/);
  expect(p.instructions).toMatch(/datadog_list_alerting_monitors/);
  expect(p.instructions).not.toMatch(/datadoghq|key|secret/i);

  const traces = tools.get("datadog_search_traces");
  expect(traces.description).toMatch(/hexadecimal APM trace ID/);
  expect(tools.get("datadog_search_logs").description).toMatch(/datadog_search_traces/);
  for (const name of ["datadog_search_logs", "datadog_search_traces", "datadog_query_metrics"]) {
    const props = tools.get(name).parameters.properties;
    expect(props.minutes.description, name).toMatch(/minutes/);
    expect(props.service.description, name).toMatch(/service tag/);
    expect(props.environment.description, name).toMatch(/environment tag/);
    expect(tools.get(name).parameters.required, name).not.toContain("service");
  }
  const metrics = tools.get("datadog_query_metrics").parameters.properties;
  expect(metrics.aggregation.enum).toEqual(["avg", "sum", "min", "max"]);
  expect(metrics.aggregation.description).toMatch(/combines all matching series/);
});

test("typed schemas reject calls the host would reject", () => {
  const valid: [string, unknown][] = [
    ["datadog_count_logs", { query: "timeout", minutes: 60, status: "error", group_by: "service" }],
    [
      "datadog_count_logs_range",
      { start: "2025-12-15T00:30:00Z", end: "2025-12-15T01:30:00Z", group_by: "error_kind" },
    ],
    ["datadog_get_monitor", { monitor_id: 101 }],
    ["datadog_list_alerting_monitors", {}],
    ["datadog_list_monitors", { query: "checkout latency" }],
    ["datadog_search_logs", { query: "", minutes: 1440, environment: "prod" }],
    ["datadog_search_traces", { query: "4bf92f3577b34da6a3ce929d0e0e4736", minutes: 15 }],
    ["datadog_query_metrics", { metric: "a.b_c", aggregation: "sum", minutes: 1, service: "api" }],
  ];
  const invalid: [string, unknown][] = [
    ["datadog_count_logs", { minutes: 30, group_by: "@usr.email" }],
    ["datadog_count_logs", { minutes: 30, status: "critical" }],
    [
      "datadog_count_logs_range",
      { start: "2025-12-15T00:30:00Z", end: "2025-12-15T01:30:00Z", minutes: 30 },
    ],
    ["datadog_get_monitor", { monitor_id: 0 }],
    ["datadog_get_monitor", { monitor_id: -1 }],
    ["datadog_get_monitor", { monitor_id: 1.5 }],
    ["datadog_get_monitor", { monitor_id: "101/mute" }],
    ["datadog_list_alerting_monitors", { monitor_id: 1 }],
    ["datadog_list_monitors", { query: "status:alert" }],
    ["datadog_search_logs", { query: "x", minutes: 1.5 }],
    ["datadog_search_logs", { query: "x", minutes: 30, service: "api prod" }],
    ["datadog_search_traces", { query: "x", minutes: 2000 }],
    ["datadog_search_traces", { minutes: 30 }],
    ["datadog_query_metrics", { metric: "avg:a{*}", aggregation: "avg", minutes: 5 }],
    ["datadog_query_metrics", { metric: "a", aggregation: "p95", minutes: 5 }],
  ];
  for (const [name, args] of valid)
    expect(schema(name).safeParse(args).success, `${name} ${JSON.stringify(args)}`).toBe(true);
  for (const [name, args] of invalid)
    expect(schema(name).safeParse(args).success, `${name} ${JSON.stringify(args)}`).toBe(false);
});
