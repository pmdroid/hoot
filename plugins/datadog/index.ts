import { resolveWindow, iso } from "../window";
import { boundedTelemetry, eventSearch, historicalEvents } from "./history";
import { defineHttpPlugin, mcp } from "../../packages/sdk";

type Args = Record<string, any>;

/** Largest number of monitors, log events or spans in a summary. */
const ROWS = 10;
/** Largest number of metric series in a summary. */
const SERIES = 5;
const TRACE_ID = /^[0-9a-f]{16,}$/i;

function utf8(s: string) {
  let bytes = 0;
  for (const ch of s) {
    const code = ch.codePointAt(0)!;
    bytes += code < 0x80 ? 1 : code < 0x800 ? 2 : code < 0x10000 ? 3 : 4;
  }
  return bytes;
}

/** A monitor name or state: required, at most 512 bytes and no control characters. */
function label(value: unknown): string {
  if (typeof value !== "string" || !value.trim() || /\p{Cc}/u.test(value) || utf8(value) > 512)
    throw new Error("Invalid label");
  return value;
}

const chars = (s: string, n: number) => Array.from(s).slice(0, n).join("");
const short = (value: unknown) => (typeof value === "string" ? chars(value, 100) : null);
const count = (value: unknown) =>
  typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : null;

/** Reject failed, partial and malformed responses instead of summarising them. */
function list(data: any, key: string): any[] {
  if (
    typeof data !== "object" ||
    data === null ||
    data.error != null ||
    data.errors != null ||
    data.meta?.status === "timeout" ||
    !Array.isArray(data[key])
  )
    throw new Error("Failed Datadog lookup");
  return data[key];
}

function interval(args: Args) {
  return resolveWindow(args, args.now * 1000);
}
function telemetry(data: any, args: Args, type: string) {
  const rows = scoped(data, args, type);
  if (args.start === undefined && args.end === undefined)
    return { rows, context: { minutes: args.minutes } };
  const bounded = boundedTelemetry(type, interval(args), data);
  return {
    rows: type === "metrics" ? bounded.data.series : bounded.data.data,
    context: {
      coverage: bounded.coverage,
      ...(type === "metrics" ? { metric: args.metric, aggregation: args.aggregation } : {}),
    },
  };
}

function summary(args: Args, type: string, context: object, rows: unknown[]) {
  return {
    source: "datadog",
    type,
    service: args.service ?? null,
    environment: args.environment ?? null,
    ...context,
    as_of_unix: args.now,
    rows,
  };
}

function mcpJson(reply: any) {
  const result = mcp.result(reply);
  if (result.structuredContent && typeof result.structuredContent === "object")
    return result.structuredContent;
  const blocks = Array.isArray(result.content) ? result.content : [];
  const text = blocks.find((block: any) => block?.type === "text")?.text;
  if (typeof text !== "string") throw new Error("Missing Datadog MCP response");
  try {
    return JSON.parse(text);
  } catch {
    throw new Error("Invalid Datadog MCP response");
  }
}

function mcpMonitors(reply: any) {
  const raw = mcpJson(reply);
  const rows = Array.isArray(raw)
    ? raw
    : Array.isArray(raw?.monitors)
      ? raw.monitors
      : Array.isArray(raw?.data)
        ? raw.data
        : Array.isArray(raw?.results)
          ? raw.results
          : Array.isArray(raw?.monitors?.monitors)
            ? raw.monitors.monitors
            : null;
  if (!rows) throw new Error("Missing Datadog monitors");
  const total =
    count(raw?.metadata?.total_count) ??
    count(raw?.metadata?.total) ??
    count(raw?.total) ??
    count(raw?.total_count);
  return { metadata: { total_count: total }, monitors: rows };
}

function monitors(plan: (args: Args) => string) {
  return {
    plan: (args: Args) => ({
      params: {},
      query: {},
      body: mcp.callTool("search_datadog_monitors", {
        ...(plan(args) !== "" ? { query: plan(args) } : {}),
        telemetry: { intent: "Hoot Datadog monitor search" },
      }).body,
    }),
    project: (reply: any) => {
      const data = mcpMonitors(reply);
      return {
        source: "datadog",
        total: count(data?.metadata?.total_count),
        monitors: list(data, "monitors")
          .slice(0, ROWS)
          .map((m: any) => {
            const id = m?.id;
            if (count(id) === null) throw new Error("Missing monitor id");
            return {
              id,
              name: chars(label(m.name), 120),
              state: label(m.status ?? m.overall_state),
              type: short(m.type),
            };
          }),
      };
    },
  };
}

const GROUP_VALUE = /^[A-Za-z0-9._-]{1,60}$/;
function epochSecond(value: unknown) {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value <= 0) return null;
  return iso(value * 1000);
}
function groupTags(name: string) {
  const tags: { service?: string; env?: string } = {};
  let other = false;
  for (const part of name.split(",")) {
    const colon = part.indexOf(":");
    const key = colon > 0 ? part.slice(0, colon) : "";
    const value = colon > 0 ? part.slice(colon + 1) : "";
    if ((key === "service" || key === "env") && GROUP_VALUE.test(value) && tags[key] === undefined)
      tags[key] = value;
    else other = true;
  }
  return other ? { tags: {}, other_tags: true } : { tags, other_tags: false };
}
function monitorDetail(data: any) {
  if (
    typeof data !== "object" ||
    data === null ||
    Array.isArray(data) ||
    data.error != null ||
    data.errors != null ||
    data.meta?.status === "timeout"
  )
    throw new Error("Failed Datadog lookup");
  const id = count(data.id);
  if (id === null) throw new Error("Missing monitor id");
  const rawGroups = data.state?.groups;
  if (rawGroups != null && (typeof rawGroups !== "object" || Array.isArray(rawGroups)))
    throw new Error("Failed Datadog lookup");
  const entries: { row: any; triggered: number; index: number }[] = [];
  for (const [name, raw] of Object.entries<any>(rawGroups ?? {})) {
    if (raw?.status === "OK") continue;
    const parsed = groupTags(name);
    const triggered =
      typeof raw?.last_triggered_ts === "number" && Number.isSafeInteger(raw.last_triggered_ts)
        ? raw.last_triggered_ts
        : -Infinity;
    entries.push({
      index: entries.length,
      triggered,
      row: {
        status: label(raw?.status),
        last_triggered: epochSecond(raw?.last_triggered_ts),
        last_resolved: epochSecond(raw?.last_resolved_ts),
        tags: parsed.tags,
        other_tags: parsed.other_tags,
      },
    });
  }
  const groups = entries
    .sort((a, b) => b.triggered - a.triggered || a.index - b.index)
    .slice(0, ROWS)
    .map((entry) => entry.row);
  const thresholds: Record<string, number> = {};
  const rawThresholds = data.options?.thresholds;
  if (typeof rawThresholds === "object" && rawThresholds !== null && !Array.isArray(rawThresholds))
    for (const key of ["critical", "warning", "critical_recovery", "warning_recovery"]) {
      const value = rawThresholds[key];
      if (typeof value === "number" && Number.isFinite(value)) thresholds[key] = value;
    }
  const warnings = Array.isArray(data.meta?.warnings) && data.meta.warnings.length > 0;
  return {
    id,
    name: chars(label(data.name), 120),
    type: short(data.type),
    state: label(data.overall_state ?? data.status),
    priority: count(data.priority),
    created: short(data.created),
    modified: short(data.modified),
    thresholds,
    groups,
    partial: entries.length > ROWS || warnings,
  };
}

function tags(args: Args) {
  const values: string[] = [];
  if (args.service) values.push("service:" + args.service);
  if (args.environment) values.push("env:" + args.environment);
  return values;
}

function scoped(data: any, args: Args, type: string) {
  const rows = list(data, type === "metrics" ? "series" : "data");
  for (const row of rows) {
    if (type === "metrics") {
      if (
        !tags(args).every((t) => typeof row?.scope === "string" && row.scope.split(",").includes(t))
      )
        throw new Error("Wrong metric scope");
    } else {
      const a = row?.attributes;
      if (args.service && a?.service !== args.service) throw new Error("Wrong service");
      if (
        args.environment &&
        !(type === "traces"
          ? a?.env === args.environment
          : Array.isArray(a?.tags) && a.tags.includes("env:" + args.environment))
      )
        throw new Error("Wrong environment");
    }
  }
  return rows;
}

// Log and span events share one projection. Message bodies, tags and custom
// attributes never leave this function. Only the listed metadata does.
function events(type: "logs" | "traces") {
  return {
    plan(args: Args) {
      const window = interval(args);
      const query = typeof args.query === "string" ? args.query : "";
      let term = "";
      if (query)
        term = type === "traces" && TRACE_ID.test(query) ? "trace_id:" + query : `"${query}"`;
      if (query && !query.trim()) throw new Error("Empty phrase");
      return {
        body: {
          filter: {
            query: [...tags(args), term].filter(Boolean).join(" ") || "*",
            from: window.mode === "relative" ? `now-${args.minutes}m` : iso(window.start),
            to: window.mode === "relative" ? "now" : iso(window.end - 1),
          },
          sort: "-timestamp",
          page: { limit: ROWS },
        },
      };
    },
    project: (data: any, args: Args) => {
      const { context, rows } = telemetry(data, args, type);
      return summary(
        args,
        type,
        context,
        rows.slice(0, ROWS).map((item: any) => {
          const a = item?.attributes ?? {};
          const custom = a.attributes ?? {};
          return {
            id: short(item?.id),
            time: short(a.timestamp) ?? short(a.start_timestamp),
            end: short(a.end_timestamp),
            status: short(a.status),
            service: short(a.service),
            span_id: short(a.span_id),
            parent_id: short(a.parent_id),
            type: short(a.type),
            trace_id: short(a.trace_id) ?? short(custom.trace_id),
            http_status: count(custom.http?.status_code),
            error_kind: short(custom.error?.kind),
          };
        }),
      );
    },
  };
}

// Reduce each series to its sample count, latest point and range. Points with
// a missing timestamp or value are skipped rather than counted as zero.
function series(s: any) {
  if (!Array.isArray(s?.pointlist)) throw new Error("Missing points");
  let samples = 0;
  let latest: [number, number] | null = null;
  let min: number | null = null;
  let max: number | null = null;
  for (const p of s.pointlist) {
    if (!Array.isArray(p) || !Number.isFinite(p[0]) || !Number.isFinite(p[1])) continue;
    samples++;
    if (!latest || p[0] > latest[0]) latest = [p[0], p[1]];
    min = min === null ? p[1] : Math.min(min, p[1]);
    max = max === null ? p[1] : Math.max(max, p[1]);
  }
  return { samples, latest_ms_value: latest, min, max };
}

export default defineHttpPlugin("datadog", {
  // Apps connection test (plugins/datadog/setup.ts): Datadog's key validation
  // endpoint. Anything but `{ status: "ok" }` fails the test.
  setup_validate: {
    project: (data) => {
      if (data?.status !== "ok") throw new Error("Datadog rejected the API key");
      return { valid: true };
    },
  },
  // The default connection summary: monitors that are currently alerting.
  alerts: monitors(() => "status:alert"),
  monitors: monitors((args) => (typeof args.query === "string" ? args.query : "")),
  monitor: {
    plan: (args) => {
      if (
        typeof args.monitor_id !== "number" ||
        !Number.isSafeInteger(args.monitor_id) ||
        args.monitor_id < 1
      )
        throw new Error("Invalid monitor ID");
      return {
        params: { monitor_id: args.monitor_id },
        query: { group_states: "alert,warn,no data" },
      };
    },
    project: (data) => monitorDetail(data),
  },
  history: {
    plan: (args) => ({ body: eventSearch(args, interval(args)) }),
    project: (data, args) => historicalEvents(args, interval(args), data),
  },
  metrics: {
    plan: (args) => {
      const window = interval(args);
      return {
        query: {
          from: window.start / 1000,
          to: window.end / 1000,
          query: `${args.aggregation}:${args.metric}{${tags(args).join(",") || "*"}}`,
        },
      };
    },
    project: (data, args) => {
      const { context, rows } = telemetry(data, args, "metrics");
      return summary(args, "metrics", context, rows.slice(0, SERIES).map(series));
    },
  },
  logs: events("logs"),
  traces: events("traces"),
});
