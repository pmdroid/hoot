import { resolveWindow, iso } from "../window";
import { boundedTelemetry, eventSearch, historicalEvents, logCountCoverage } from "./history";
import { defineHttpPlugin } from "../../packages/sdk";

type Args = Record<string, any>;

/** Largest number of monitors, log events or spans in a summary. */
const ROWS = 10;
/** Largest number of metric series in a summary. */
const SERIES = 5;
const TRACE_ID = /^[0-9a-f]{16,}$/i;
const STATUSES = new Set(["error", "warn", "info", "debug"]);
const FACETS: Record<string, string> = {
  status: "status",
  service: "service",
  env: "env",
  error_kind: "@error.kind",
  http_status: "@http.status_code",
};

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
          return {
            id: m.id,
            name: chars(label(m.name), 120),
            state: label(m.status),
            type: short(m.type),
          };
        }),
    }),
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

function eventFilter(args: Args, type: "logs" | "traces") {
  const window = interval(args);
  const query = typeof args.query === "string" ? args.query : "";
  if (query && !query.trim()) throw new Error("Empty phrase");
  const term = query
    ? type === "traces" && TRACE_ID.test(query)
      ? "trace_id:" + query
      : `"${query}"`
    : "";
  let status = "";
  if (type === "logs" && args.status !== undefined) {
    if (!STATUSES.has(args.status)) throw new Error("Invalid status");
    status = "status:" + args.status;
  }
  return {
    window,
    filter: {
      query: [...tags(args), status, term].filter(Boolean).join(" ") || "*",
      from: window.mode === "relative" ? `now-${args.minutes}m` : iso(window.start),
      to: window.mode === "relative" ? "now" : iso(window.end - 1),
    },
  };
}

// Log and span events share one projection. Message bodies, tags and custom
// attributes never leave this function. Only the listed metadata does.
function events(type: "logs" | "traces") {
  return {
    plan(args: Args) {
      const { filter } = eventFilter(args, type);
      return { body: { filter, sort: "-timestamp", page: { limit: ROWS } } };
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

function pointTime(value: unknown) {
  if (typeof value !== "string" || !value || value.length > 32) return null;
  const ms = Date.parse(value);
  return Number.isFinite(ms) ? { ms, text: value } : null;
}

function bucketPoints(computes: Record<string, unknown>) {
  const values = Object.values(computes);
  let total: number | null = null;
  if (typeof computes.c0 === "number" && Number.isSafeInteger(computes.c0) && computes.c0 >= 0)
    total = computes.c0;
  else
    for (const v of values)
      if (typeof v === "number" && Number.isSafeInteger(v) && v >= 0) {
        total = v;
        break;
      }
  const series = Array.isArray(computes.c1) ? computes.c1 : values.find(Array.isArray);
  if (!Array.isArray(series)) throw new Error("Failed Datadog lookup");
  const points: { ms: number; value: number; text: string }[] = [];
  for (const point of series) {
    const time = pointTime(point?.time);
    const value = point?.value;
    if (!time || typeof value !== "number" || !Number.isFinite(value) || value < 0) continue;
    points.push({ ...time, value: Math.round(value) });
  }
  points.sort((a, b) => a.ms - b.ms);
  const limited = points.slice(0, 13);
  if (total === null) total = limited.reduce((sum, p) => sum + p.value, 0);
  return { total, points: limited };
}

function logCounts() {
  return {
    plan(args: Args) {
      const { window, filter } = eventFilter(args, "logs");
      if (
        args.group_by !== undefined &&
        (typeof args.group_by !== "string" || !Object.hasOwn(FACETS, args.group_by))
      )
        throw new Error("Invalid group by");
      const bucket_seconds = Math.max(1, Math.ceil((window.end - window.start) / 1000 / 12));
      const field = args.group_by === undefined ? null : FACETS[args.group_by];
      return {
        body: {
          compute: [
            { aggregation: "count", type: "total" },
            { aggregation: "count", type: "timeseries", interval: `${bucket_seconds}s` },
          ],
          filter,
          ...(field
            ? {
                group_by: [
                  {
                    facet: field,
                    limit: 11,
                    sort: { order: "desc", type: "measure", aggregation: "count" },
                    total: true,
                  },
                ],
              }
            : {}),
        },
      };
    },
    project: (data: any, args: Args) => {
      if (
        typeof data !== "object" ||
        data === null ||
        Array.isArray(data) ||
        data.error != null ||
        data.errors != null
      )
        throw new Error("Failed Datadog lookup");
      const raw = data?.data?.buckets;
      if (!Array.isArray(raw)) throw new Error("Failed Datadog lookup");
      const { window } = eventFilter(args, "logs");
      if (
        args.group_by !== undefined &&
        (typeof args.group_by !== "string" || !Object.hasOwn(FACETS, args.group_by))
      )
        throw new Error("Invalid group by");
      const field = args.group_by === undefined ? null : FACETS[args.group_by];
      const meta = data.meta;
      let partial = meta?.status === "timeout" || !!meta?.warnings?.length || !!meta?.page?.after;
      const map = new Map<string, { count: number; points: Map<number, number> }>();
      const times = new Map<number, string>();
      let apiTotal: number | null = null;
      for (const bucket of raw) {
        if (typeof bucket !== "object" || bucket === null || Array.isArray(bucket))
          throw new Error("Failed Datadog lookup");
        const computes = bucket.computes;
        if (typeof computes !== "object" || computes === null || Array.isArray(computes))
          throw new Error("Failed Datadog lookup");
        const by =
          bucket.by && typeof bucket.by === "object" && !Array.isArray(bucket.by) ? bucket.by : {};
        const parsed = bucketPoints(computes);
        for (const p of parsed.points) if (!times.has(p.ms)) times.set(p.ms, p.text);
        if (Object.values(by).includes("$facet_total") || Object.hasOwn(by, "$facet_total")) {
          apiTotal = parsed.total;
          continue;
        }
        let value = field && typeof by[field] === "string" ? by[field] : null;
        if (!field) value = "all";
        if (value === null || !GROUP_VALUE.test(value)) value = "other";
        let group = map.get(value);
        if (!group) {
          group = { count: 0, points: new Map() };
          map.set(value, group);
        }
        group.count += parsed.total;
        for (const p of parsed.points)
          group.points.set(p.ms, (group.points.get(p.ms) ?? 0) + p.value);
      }
      const rows = [...map]
        .map(([value, group]) => ({
          value,
          count: group.count,
          buckets: [...group.points]
            .sort((a, b) => a[0] - b[0])
            .slice(0, 13)
            .map(([, v]) => v),
        }))
        .sort((a, b) => b.count - a.count || a.value.localeCompare(b.value));
      if (rows.length > 10) partial = true;
      const observed = [...times.keys()].sort((a, b) => a - b);
      const first = observed.length ? times.get(observed[0])! : iso(window.start);
      const context =
        args.start === undefined && args.end === undefined
          ? { minutes: args.minutes }
          : { coverage: logCountCoverage(window, observed, data, partial) };
      return {
        source: "datadog",
        type: "log_counts",
        service: args.service ?? null,
        environment: args.environment ?? null,
        ...context,
        as_of_unix: args.now,
        bucket_seconds: Math.max(1, Math.ceil((window.end - window.start) / 1000 / 12)),
        start: first,
        bucket_start: first,
        total:
          apiTotal ?? count((data.data as any)?.total) ?? rows.reduce((s, r) => s + r.count, 0),
        groups: rows.slice(0, ROWS),
        partial,
      };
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
  log_counts: logCounts(),
  traces: events("traces"),
});
