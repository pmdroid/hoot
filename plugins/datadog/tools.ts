import { coverageSchema, absoluteFields, historicalTool, exampleRange } from "../window-schema";
import { defineTools, tool, z } from "../../packages/sdk/tools";
import { definePlugin, defineSkill } from "../../packages/sdk/index";
import plugin from "./index";

const words = (what: string) =>
  z
    .string()
    .max(100)
    .regex(/^[A-Za-z0-9 ._-]*$/)
    .describe(
      `${what}. ASCII letters, digits, spaces, dots, underscores and hyphens, up to 100 characters. No Datadog query syntax.`,
    );
const tag = (what: string, example: string) =>
  z
    .string()
    .regex(/^[A-Za-z0-9._-]{1,60}$/)
    .optional()
    .describe(
      `Optional exact ${what} tag value, such as ${example}. Use 1–60 ASCII letters, digits, dots, underscores or hyphens. Omit to search every ${what}.`,
    );
const minutes = z
  .number()
  .int()
  .min(1)
  .max(1440)
  .describe(
    "Look-back window in minutes ending now, 1 to 1440. Use 60 for an hour, 1440 for a day.",
  );
const logStatus = z
  .enum(["error", "warn", "info", "debug"])
  .optional()
  .describe("Optional exact log status filter: error, warn, info or debug.");
const telemetry = (query: string) =>
  z.strictObject({
    query: words(query),
    minutes,
    service: tag("service", "checkout"),
    environment: tag("environment", "prod"),
  });
const read = ["datadog"] as const;

const monitorOutput = z.strictObject({
  source: z.string(),
  total: z.number().int().nullable(),
  monitors: z
    .array(
      z.strictObject({
        id: z.number().int(),
        name: z.string().max(120),
        state: z.string().max(512),
        type: z.string().max(100).nullable(),
      }),
    )
    .max(10),
});
const metadata = z.string().max(100).nullable();
const monitorDetailOutput = z.strictObject({
  id: z.number().int(),
  name: z.string().max(120),
  type: z.string().max(100).nullable(),
  state: z.string().max(512),
  priority: z.number().int().nullable(),
  created: metadata,
  modified: metadata,
  thresholds: z.strictObject({
    critical: z.number().optional(),
    warning: z.number().optional(),
    critical_recovery: z.number().optional(),
    warning_recovery: z.number().optional(),
  }),
  groups: z
    .array(
      z.strictObject({
        status: z.string().max(512),
        last_triggered: z.string().max(32).nullable(),
        last_resolved: z.string().max(32).nullable(),
        tags: z.strictObject({
          service: z.string().max(60).optional(),
          env: z.string().max(60).optional(),
        }),
        other_tags: z.boolean(),
      }),
    )
    .max(10),
  partial: z.boolean(),
});
const context = {
  source: z.string(),
  type: z.string(),
  service: metadata,
  environment: metadata,
  minutes: z.number().int(),
  as_of_unix: z.number().int(),
};
const eventOutput = z.strictObject({
  ...context,
  rows: z
    .array(
      z.strictObject({
        id: metadata,
        time: metadata,
        end: metadata,
        status: metadata,
        service: metadata,
        span_id: metadata,
        parent_id: metadata,
        type: metadata,
        trace_id: metadata,
        http_status: z.number().int().nullable(),
        error_kind: metadata,
      }),
    )
    .max(10),
});
const metricOutput = z.strictObject({
  ...context,
  rows: z
    .array(
      z.strictObject({
        samples: z.number().int(),
        latest_ms_value: z.array(z.number()).length(2).nullable(),
        min: z.number().nullable(),
        max: z.number().nullable(),
      }),
    )
    .max(5),
});

const coverage = coverageSchema.extend({
  retention: z.enum(["unknown", "limited"]),
  sampling: z.enum(["possible", "unknown"]),
});
const countGroup = z.strictObject({
  value: z.string().max(60),
  count: z.number().int(),
  buckets: z.array(z.number().int()).max(13),
});
const countFields = {
  source: z.string(),
  type: z.string(),
  service: metadata,
  environment: metadata,
  as_of_unix: z.number().int(),
  bucket_seconds: z.number().int(),
  start: z.string().max(32),
  bucket_start: z.string().max(32),
  total: z.number().int(),
  groups: z.array(countGroup).max(10),
  partial: z.boolean(),
};
const countOutput = z.strictObject({ ...countFields, minutes: z.number().int() });
const countRangeOutput = z.strictObject({ ...countFields, coverage });
const countLogs = tool({
  name: "count_logs",
  operation: "log_counts",
  output: countOutput,
  access: "read",
  capabilities: read,
  description:
    "Count matching log events instead of returning rows: total, up to ten groups largest first with count and equal-width time buckets, bucket_seconds, bucket start and partial. Group_by is one of status, service, env, error_kind or http_status; omit it for one total row. Unsafe group values fold into other. No message bodies are returned.",
  input: z.strictObject({
    query: words("Optional phrase to match in log events. Empty or omitted for all").optional(),
    minutes,
    service: tag("service", "checkout"),
    environment: tag("environment", "prod"),
    status: logStatus,
    group_by: z
      .enum(["status", "service", "env", "error_kind", "http_status"])
      .optional()
      .describe(
        "Optional fixed grouping dimension: status, service, env, error_kind or http_status. Omit for one total.",
      ),
  }),
  example: {
    query: "timeout",
    minutes: 60,
    service: "checkout",
    status: "error",
    group_by: "service",
  },
});
const countLogsRange = historicalTool(
  countLogs,
  "Historical log counts only. Use explicit start and end within 24 hours and the original service and environment. Returns total, groups, equal-width time buckets, bucket_seconds, bucket start, partial and coverage.",
  countRangeOutput,
);
const telemetryTools = [
  tool({
    name: "search_logs",
    operation: "logs",
    output: eventOutput,
    access: "read",
    capabilities: read,
    description:
      "Find up to ten recent log events by phrase, optionally filtered by status. Returns metadata only: time, status, service, trace ID, HTTP status and error kind. Message bodies are never returned. Use an empty query for all logs in the window. For APM spans or a trace ID lookup use datadog_search_traces. To count logs instead of sampling rows use datadog_count_logs.",
    input: telemetry("Phrase to match in log events. Empty string for all").extend({
      status: logStatus,
    }),
    example: { query: "timeout", minutes: 30, service: "api" },
  }),
  tool({
    name: "query_metrics",
    operation: "metrics",
    output: metricOutput,
    access: "read",
    capabilities: read,
    description:
      "Summarize one metric over a window: sample count, latest point, minimum and maximum for up to five series. Give a metric name and an aggregation, never raw query syntax such as avg:cpu{*}.",
    input: z.strictObject({
      metric: z
        .string()
        .regex(/^[A-Za-z0-9._]{1,100}$/)
        .describe(
          "Metric name such as system.cpu.user or trace.http.request.duration. Use 1–100 ASCII letters, digits, dots or underscores.",
        ),
      aggregation: z
        .enum(["avg", "sum", "min", "max"])
        .describe(
          "How Datadog combines all matching series into one: avg for typical value, sum for totals such as request counts, min or max for extremes.",
        ),
      minutes,
      service: tag("service", "checkout"),
      environment: tag("environment", "prod"),
    }),
    example: { metric: "system.cpu.user", aggregation: "avg", minutes: 60 },
  }),
  tool({
    name: "search_traces",
    operation: "traces",
    output: eventOutput,
    access: "read",
    capabilities: read,
    description:
      "Find up to ten indexed APM spans by phrase, or look up one trace by its hexadecimal APM trace ID of 16 or more characters. Returns span and trace IDs, timing, status, HTTP status and error kind. Use an empty query for recent spans. For log metadata use datadog_search_logs.",
    input: telemetry(
      "Phrase to match in spans, or a 16+ character hexadecimal trace ID. Empty string for all",
    ),
    example: { query: "checkout", minutes: 30 },
  }),
];
const historical = telemetryTools.map((live) =>
  historicalTool(
    live,
    "Historical " +
      live.operation +
      " only. Use explicit start and end within 24 hours and the original service and environment. " +
      live.description.replace("recent ", ""),
    live.operation === "metrics"
      ? metricOutput
          .omit({ minutes: true })
          .extend({ coverage, metric: z.string().max(100), aggregation: z.string().max(3) })
      : eventOutput.omit({ minutes: true }).extend({ coverage }),
  ),
);
const tools = defineTools({
  plugin,
  legacy: { datadog_monitors: "list_alerting_monitors", datadog_traces: "search_traces" },
  displayName: "Datadog",
  description:
    "Alerting monitors, monitor search, log counts and metadata, metric summaries and APM spans from the connected Datadog site.",
  instructions:
    "For past alerts use datadog_search_events and the _range tools with start and end from the original event, never current status. For firing monitors use datadog_list_alerting_monitors. For how many logs or when they started use datadog_count_logs; group_by has a fixed safe list and unsafe values fold into other, and total includes logs with no group value. Use minutes ending now, 1 to 1440, with service and environment as separate tags. A 16+ hex trace ID belongs in datadog_search_traces. Metric aggregation combines every matching series.",
  tools: [
    tool({
      name: "list_alerting_monitors",
      operation: "alerts",
      output: monitorOutput,
      access: "read",
      capabilities: read,
      description:
        "Check which monitors are alerting now across the connected site. Takes no arguments and needs no monitor ID. Use first for live incidents or 'is anything firing'. To browse monitors or find one by name use datadog_list_monitors.",
      input: z.strictObject({}),
      example: {},
    }),
    tool({
      name: "list_monitors",
      operation: "monitors",
      output: monitorOutput,
      access: "read",
      capabilities: read,
      description:
        "Browse up to ten monitors in any state, or filter them by name keywords. Omit query to list the first ten. Returns ID, name, state and type. For currently alerting monitors use datadog_list_alerting_monitors. For log or span evidence use datadog_search_logs or datadog_search_traces.",
      input: z.strictObject({
        query: words("Monitor name keywords, such as checkout latency").optional(),
      }),
      example: { query: "checkout" },
    }),
    tool({
      name: "get_monitor",
      operation: "monitor",
      output: monitorDetailOutput,
      access: "read",
      capabilities: read,
      description:
        "Read one monitor by positive numeric monitor_id: type, state, priority, created and modified times, thresholds and up to ten alerting groups with status, last triggered/resolved times and safe service/env tags. Never returns query, message, notifications or other tags. partial is true when more than ten groups are not OK.",
      input: z.strictObject({
        monitor_id: z
          .number()
          .int()
          .min(1)
          .max(Number.MAX_SAFE_INTEGER)
          .describe("Positive integer Datadog monitor ID, such as 101. Never a URL or mute ID."),
      }),
      example: { monitor_id: 101 },
    }),
    countLogs,
    countLogsRange,
    ...telemetryTools,
    ...historical,
    tool({
      name: "search_events",
      operation: "history",
      access: "read",
      capabilities: read,
      description:
        "Search up to ten historical Datadog events, optionally for a monitor ID. Returns event IDs, monitor IDs, times, status and coverage. Requires event read access.",
      input: z.strictObject({
        ...absoluteFields(),
        monitor_id: z
          .string()
          .regex(/^[1-9][0-9]{0,19}$/)
          .optional()
          .describe("Optional decimal monitor ID from the original alert."),
        service: tag("service", "checkout"),
        environment: tag("environment", "prod"),
      }),
      output: z.strictObject({
        source: z.string(),
        service: metadata,
        environment: metadata,
        coverage,
        rows: z
          .array(
            z.strictObject({
              id: z.string().max(256),
              monitor_id: metadata,
              time: z.string().max(32),
              status: metadata,
            }),
          )
          .max(10),
      }),
      example: { ...exampleRange, monitor_id: "81" },
    }),
  ],
});

export default definePlugin({
  id: "datadog",
  name: "Datadog",
  tools,
  skills: [
    defineSkill({
      name: "datadog",
      description:
        "Find monitors by name or correlate metrics, log metadata and indexed spans for a service.",
      instructions: "./SKILL.md",
      tools: [
        "datadog_list_monitors",
        "datadog_list_alerting_monitors",
        "datadog_get_monitor",
        "datadog_count_logs",
        "datadog_count_logs_range",
        "datadog_query_metrics",
        "datadog_search_logs",
        "datadog_search_traces",
        "datadog_search_events",
        "datadog_query_metrics_range",
        "datadog_search_logs_range",
        "datadog_search_traces_range",
      ],
    }),
    defineSkill({
      name: "investigate_alert",
      description:
        "Investigate historical monitor events, logs and metric baselines or check live alerts.",
      instructions: "./skills/investigate-alert.md",
      tools: [
        "datadog_list_alerting_monitors",
        "datadog_get_monitor",
        "datadog_count_logs",
        "datadog_count_logs_range",
        "datadog_search_logs",
        "datadog_search_events",
        "datadog_search_logs_range",
        "datadog_query_metrics_range",
      ],
    }),
    defineSkill({
      name: "analyze_latency",
      description:
        "Compare request duration with a baseline and isolate slow spans for a service or trace.",
      instructions: "./skills/analyze-latency.md",
      tools: [
        "datadog_query_metrics",
        "datadog_search_traces",
        "datadog_query_metrics_range",
        "datadog_search_traces_range",
      ],
    }),
  ],
});
