import { defineRestPlugin } from "../../packages/sdk";

type Args = Record<string, any>;
function tags(a: Args) {
  return [
    a.service && "service:" + a.service,
    a.environment && "env:" + a.environment,
  ].filter(Boolean);
}
function label(s: string) {
  if (
    typeof s !== "string" ||
    !s.trim() ||
    /\p{Cc}/u.test(s) ||
    encodeURIComponent(s).replace(/%../g, "x").length > 512
  )
    throw Error("bad label");
  return s;
}
const short = (s: unknown) =>
  typeof s === "string" ? Array.from(s).slice(0, 100).join("") : null;
const uint = (x: any) => (Number.isSafeInteger(x) && x >= 0 ? x : null);
function rows(d: any, key: string) {
  if (
    d.error != null ||
    d.errors != null ||
    d.meta?.status === "timeout" ||
    !Array.isArray(d[key])
  )
    throw Error("failed lookup");
  return d[key];
}
function summary(a: Args, type: string, rows: any[]) {
  return {
    source: "datadog",
    type,
    service: a.service,
    environment: a.environment,
    minutes: a.minutes,
    as_of_unix: a.now,
    rows,
  };
}
function events(type: "logs" | "traces") {
  return {
    plan(a: Args) {
      const filters = tags(a);
      if (a.query)
        filters.push(
          type === "traces" && /^[a-f0-9]{16,}$/i.test(a.query)
            ? "trace_id:" + a.query
            : '"' + a.query + '"',
        );
      return { filter: filters.join(" ") || "*", limit: 10 };
    },
    project(d: any, args: Args) {
      return summary(
        args,
        type,
        rows(d, "data")
          .slice(0, 10)
          .map((item: any) => {
            const a = item.attributes,
              b = a.attributes;
            if (args.service && a.service !== args.service)
              throw Error("wrong service");
            if (
              args.environment &&
              !(type === "traces"
                ? a.env === args.environment
                : Array.isArray(a.tags) &&
                  a.tags.includes("env:" + args.environment))
            )
              throw Error("wrong environment");
            return {
              id: short(item.id),
              time: short(a.timestamp) ?? short(a.start_timestamp),
              end: short(a.end_timestamp),
              status: short(a.status),
              service: short(a.service),
              span_id: short(a.span_id),
              parent_id: short(a.parent_id),
              type: short(a.type),
              trace_id: short(a.trace_id) ?? short(b?.trace_id),
              http_status: uint(b?.http?.status_code),
              error_kind: short(b?.error?.kind),
            };
          }),
      );
    },
  };
}
export default defineRestPlugin("datadog", {
  monitors: {
    plan: (a) => ({ limit: 10, filter: a.query ?? "" }),
    project: (d) => ({
      source: "datadog",
      total: uint(d.metadata?.total_count),
      monitors: rows(d, "monitors")
        .slice(0, 10)
        .map((m: any) => {
          if (uint(m.id) === null) throw Error("missing id");
          return {
            id: m.id,
            name: Array.from(label(m.name)).slice(0, 120).join(""),
            state: label(m.status),
          };
        }),
    }),
  },
  metrics: {
    plan: (a) => ({
      filter:
        a.aggregation + ":" + a.metric + "{" + (tags(a).join(",") || "*") + "}",
    }),
    project: (d, a) =>
      summary(
        a,
        "metrics",
        rows(d, "series")
          .slice(0, 5)
          .map((s: any) => {
            let min = null,
              max = null,
              latest = null,
              samples = 0;
            if (!Array.isArray(s.pointlist)) throw Error("missing points");
            for (const p of s.pointlist) {
              if (!Number.isFinite(p?.[0]) || !Number.isFinite(p[1])) continue;
              samples++;
              latest = [p[0], p[1]];
              min = min === null ? p[1] : Math.min(min, p[1]);
              max = max === null ? p[1] : Math.max(max, p[1]);
            }
            return { samples, latest_ms_value: latest, min, max };
          }),
      ),
  },
  logs: events("logs"),
  traces: events("traces"),
});
