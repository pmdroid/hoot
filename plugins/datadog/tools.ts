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
      }),
    )
    .max(10),
});
const metadata = z.string().max(100).nullable();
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

const tools = defineTools({
  plugin,
  legacy: { datadog_monitors: "list_alerting_monitors", datadog_traces: "search_traces" },
  displayName: "Datadog",
  description:
    "Alerting monitors, monitor search, log metadata, metric summaries and APM spans from the connected Datadog site.",
  instructions:
    "For firing monitors use datadog_list_alerting_monitors. Use minutes ending now, 1 to 1440, with service and environment as separate tags. A 16+ hex trace ID belongs in datadog_search_traces. Metric aggregation combines every matching series.",
  tools: [
    tool({
      name: "list_alerting_monitors",
      operation: "alerts",
      output: monitorOutput,
      access: "read",
      capabilities: read,
      description:
        "Check which monitors are alerting now across the connected site. Takes no arguments and needs no monitor ID. Use first for incidents or 'is anything firing'. To browse monitors or find one by name use datadog_list_monitors.",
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
        "Browse up to ten monitors in any state, or filter them by name keywords. Omit query to list the first ten. Returns ID, name and state. For currently alerting monitors use datadog_list_alerting_monitors. For log or span evidence use datadog_search_logs or datadog_search_traces.",
      input: z.strictObject({
        query: words("Monitor name keywords, such as checkout latency").optional(),
      }),
      example: { query: "checkout" },
    }),
    tool({
      name: "search_logs",
      operation: "logs",
      output: eventOutput,
      access: "read",
      capabilities: read,
      description:
        "Find up to ten recent log events by phrase. Returns metadata only: time, status, service, trace ID, HTTP status and error kind. Message bodies are never returned. Use an empty query for all logs in the window. For APM spans or a trace ID lookup use datadog_search_traces.",
      input: telemetry("Phrase to match in log events. Empty string for all"),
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
        "datadog_query_metrics",
        "datadog_search_logs",
        "datadog_search_traces",
      ],
    }),
    defineSkill({
      name: "investigate_alert",
      description: "Check which monitors are firing now and inspect log evidence around an alert.",
      instructions: "./skills/investigate-alert.md",
      tools: ["datadog_list_alerting_monitors", "datadog_search_logs"],
    }),
    defineSkill({
      name: "analyze_latency",
      description:
        "Compare request duration with a baseline and isolate slow spans for a service or trace.",
      instructions: "./skills/analyze-latency.md",
      tools: ["datadog_query_metrics", "datadog_search_traces"],
    }),
  ],
});
