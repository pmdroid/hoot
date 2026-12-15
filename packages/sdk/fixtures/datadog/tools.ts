// REST example: model-facing metadata for the bundled Datadog planner.
// Build-time only. The provider migration moves real declarations to plugins/datadog/tools.ts.
// Constraints mirror the host's checks in src/tools.rs (Action::valid).
import { defineTools, tool, z } from "../../tools";
import plugin from "../../../../plugins/datadog/index";

const words = (what: string) =>
  z
    .string()
    .max(100)
    .regex(/^[A-Za-z0-9 ._-]*$/)
    .describe(
      `${what}. Letters, digits, spaces, dots, underscores and hyphens, up to 100 characters.`,
    );
const tag = (what: string) =>
  z
    .string()
    .regex(/^[A-Za-z0-9._-]{1,60}$/)
    .optional()
    .describe(`Optional exact ${what} tag, 1 to 60 letters, digits, dots, underscores or hyphens.`);
const minutes = z
  .number()
  .int()
  .min(1)
  .max(1440)
  .describe("Look-back window in minutes, 1 to 1440.");
const telemetry = (what: string) =>
  z.strictObject({
    query: words(`Plain search words for ${what}. Empty string for all`),
    minutes,
    service: tag("service"),
    environment: tag("environment"),
  });
const read = ["datadog"] as const;

export default defineTools({
  plugin,
  displayName: "Datadog",
  description:
    "Monitors, log metadata, metric summaries and APM spans from the connected Datadog site.",
  instructions:
    "Datadog reads cover only the connected site. Pass service and environment as separate tags, never inside query text. Prefer short windows and widen only when results are empty. Say when a summary is partial.",
  tools: [
    tool({
      name: "list_monitors",
      operation: "monitors",
      access: "read",
      capabilities: read,
      description:
        "Browse up to ten monitors or filter them by name keywords. Omit query to list the first ten. For log or span evidence use datadog_search_logs or datadog_traces.",
      input: z.strictObject({ query: words("Monitor name keywords").optional() }),
      example: { query: "checkout" },
    }),
    tool({
      name: "search_logs",
      operation: "logs",
      access: "read",
      capabilities: read,
      description:
        "Find log metadata by keyword. Message bodies are not returned. Use datadog_traces for spans. Pass tags separately.",
      input: telemetry("log events"),
      example: { query: "timeout", minutes: 30, service: "api" },
    }),
    tool({
      name: "query_metrics",
      operation: "metrics",
      access: "read",
      capabilities: read,
      description:
        "Summarize one metric with optional service and environment filters. Use a metric name and aggregation, never raw query syntax.",
      input: z.strictObject({
        metric: z
          .string()
          .regex(/^[A-Za-z0-9._]{1,100}$/)
          .describe("Metric name such as system.cpu.user. Letters, digits, dots and underscores."),
        aggregation: z
          .enum(["avg", "sum", "min", "max"])
          .describe("How to combine points: avg, sum, min or max."),
        minutes,
        service: tag("service"),
        environment: tag("environment"),
      }),
      example: { metric: "system.cpu.user", aggregation: "avg", minutes: 60 },
    }),
    tool({
      name: "traces",
      operation: "traces",
      access: "read",
      capabilities: read,
      description:
        "Find indexed APM spans by keyword or hexadecimal trace ID. Use an empty query for recent spans. Use datadog_search_logs for log metadata.",
      input: telemetry("spans, or a hexadecimal trace ID"),
      example: { query: "checkout", minutes: 30 },
    }),
  ],
});
