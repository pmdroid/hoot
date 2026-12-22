// A read-only telemetry provider used only by the SDK and Rust host tests.
// It is shaped like a monitoring source (monitors, logs, metrics, spans) so
// host tests can exercise strict schemas, skills and grants. It has no
// access declaration; its planner (./index.ts) returns fixed local results,
// so it never reaches the network.
import { defineTools, tool, z } from "../../tools";
import { definePlugin, defineSkill } from "../../index";
import plugin from "./index";

const words = (what: string) =>
  z
    .string()
    .max(100)
    .regex(/^[A-Za-z0-9 ._-]*$/)
    .describe(
      `${what}. ASCII letters, digits, spaces, dots, underscores and hyphens, up to 100 characters. No query syntax.`,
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
const read = ["signals"] as const;
const metadata = z.string().max(100).nullable();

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
const monitorDetailOutput = z.strictObject({
  id: z.number().int(),
  name: z.string().max(120),
  type: metadata,
  state: z.string().max(512),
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
        status: metadata,
        service: metadata,
        trace_id: metadata,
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
        min: z.number().nullable(),
        max: z.number().nullable(),
      }),
    )
    .max(5),
});

const tools = defineTools({
  plugin,
  legacy: { signals_monitors: "list_alerting_monitors", signals_traces: "search_traces" },
  displayName: "Signals",
  description: "Alerting monitors, monitor search, log metadata, metric summaries and spans.",
  instructions:
    "For firing monitors use signals_list_alerting_monitors. Use minutes ending now, 1 to 1440, with service and environment as separate tags. A 16+ hex trace ID belongs in signals_search_traces.",
  tools: [
    tool({
      name: "list_alerting_monitors",
      operation: "alerts",
      output: monitorOutput,
      access: "read",
      capabilities: read,
      description:
        "Check which monitors are alerting now. Takes no arguments and needs no monitor ID. To browse monitors or find one by name use signals_list_monitors.",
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
        "Browse up to ten monitors in any state, or filter them by name keywords. Omit query to list the first ten. For currently alerting monitors use signals_list_alerting_monitors.",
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
      description: "Read one monitor by positive numeric monitor_id: name, type and state.",
      input: z.strictObject({
        monitor_id: z
          .number()
          .int()
          .min(1)
          .max(Number.MAX_SAFE_INTEGER)
          .describe("Positive integer monitor ID, such as 101. Never a URL."),
      }),
      example: { monitor_id: 101 },
    }),
    tool({
      name: "search_logs",
      operation: "logs",
      output: eventOutput,
      access: "read",
      capabilities: read,
      description:
        "Find up to ten recent log events by phrase. Returns metadata only. Use an empty query for all logs in the window. For spans use signals_search_traces.",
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
        "Summarize one metric over a window for up to five series. Give a metric name and an aggregation, never raw query syntax such as avg:cpu{*}.",
      input: z.strictObject({
        metric: z
          .string()
          .regex(/^[A-Za-z0-9._]{1,100}$/)
          .describe(
            "Metric name such as system.cpu.user. Use 1–100 ASCII letters, digits, dots or underscores.",
          ),
        aggregation: z
          .enum(["avg", "sum", "min", "max"])
          .describe("How matching series are combined: avg, sum, min or max."),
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
        "Find up to ten spans by phrase, or look up one trace by its hexadecimal trace ID of 16 or more characters. Use an empty query for recent spans. For log metadata use signals_search_logs.",
      input: telemetry(
        "Phrase to match in spans, or a 16+ character hexadecimal trace ID. Empty string for all",
      ),
      example: { query: "checkout", minutes: 30 },
    }),
  ],
});

export default definePlugin({
  id: "signals",
  name: "Signals",
  tools,
  skills: [
    defineSkill({
      name: "signals",
      description: "Investigate monitors, logs, metrics and traces.",
      instructions: "./SKILL.md",
      tools: [
        "signals_list_alerting_monitors",
        "signals_get_monitor",
        "signals_search_logs",
        "signals_query_metrics",
        "signals_search_traces",
      ],
    }),
    defineSkill({
      name: "investigate_alert",
      description: "Investigate why a monitor triggered.",
      instructions: "./skills/investigate-alert.md",
      tools: ["signals_list_alerting_monitors", "signals_get_monitor", "signals_search_logs"],
    }),
    defineSkill({
      name: "analyze_latency",
      description: "Compare latency metrics with slow traces.",
      instructions: "./skills/analyze-latency.md",
      tools: ["signals_query_metrics", "signals_search_traces"],
    }),
  ],
});
