import { definePlugin, defineSkill } from "../../index";
import tools from "../../../../plugins/datadog/tools";

export default definePlugin({
  id: "datadog",
  name: "Datadog",
  tools,
  skills: [
    defineSkill({
      name: "datadog",
      description: "Investigate monitors, logs, metrics and traces.",
      instructions: "./SKILL.md",
      tools: [
        "datadog_list_alerting_monitors",
        "datadog_get_monitor",
        "datadog_count_logs",
        "datadog_count_logs_range",
        "datadog_search_logs",
        "datadog_query_metrics",
        "datadog_search_traces",
        "datadog_search_events",
        "datadog_search_logs_range",
        "datadog_search_traces_range",
        "datadog_query_metrics_range",
      ],
    }),
    defineSkill({
      name: "investigate_alert",
      description: "Investigate why a monitor triggered.",
      instructions: "./skills/investigate-alert.md",
      tools: [
        "datadog_list_alerting_monitors",
        "datadog_get_monitor",
        "datadog_count_logs",
        "datadog_count_logs_range",
        "datadog_search_logs",
      ],
    }),
    defineSkill({
      name: "analyze_latency",
      description: "Compare latency metrics with slow traces.",
      instructions: "./skills/analyze-latency.md",
      tools: ["datadog_query_metrics", "datadog_search_traces"],
    }),
  ],
});
