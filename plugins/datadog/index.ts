import { resolveWindow, iso } from "../window";
import { boundedTelemetry, eventSearch, historicalEvents } from "./history";
import { defineHttpPlugin } from "../../packages/sdk";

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

function monitors(plan: (args: Args) => string) {
  return {
    plan: (args: Args) => ({ query: { query: plan(args), per_page: ROWS } }),
    project: (data: any) => ({
      source: "datadog",
      total: count(data?.metadata?.total_count),
      monitors: list(data, "monitors")
        .slice(0, ROWS)
        .map((m: any) => {
          if (count(m?.id) === null) throw new Error("Missing monitor id");
          return { id: m.id, name: chars(label(m.name), 120), state: label(m.status) };
        }),
    }),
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
