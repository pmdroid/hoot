// Planner for the test-only `signals` provider. build.rs bundles it as
// `signals` in test builds. It has no access declaration, so the host runs
// it as a local tool plugin: every read returns the same small, fixed result
// that matches the declared output schema, and nothing reaches the network.
import { defineToolPlugin } from "../../index";

const source = "signals fixture";
const monitors = () => ({
  source,
  total: 1,
  monitors: [{ id: 101, name: "Checkout latency", state: "Alert", type: "metric alert" }],
});
const window = (type: string, args: Record<string, unknown>) => ({
  source,
  type,
  service: typeof args.service === "string" ? args.service : null,
  environment: typeof args.environment === "string" ? args.environment : null,
  minutes: typeof args.minutes === "number" ? args.minutes : 0,
  as_of_unix: 0,
  rows: [],
});

export default defineToolPlugin("signals", {
  alerts: { read: monitors },
  monitors: { read: monitors },
  monitor: {
    read: (args) => ({
      id: typeof args.monitor_id === "number" ? args.monitor_id : 0,
      name: "Checkout latency",
      type: "metric alert",
      state: "Alert",
      partial: false,
    }),
  },
  metrics: { read: (args) => window("metrics", args) },
  logs: { read: (args) => window("logs", args) },
  traces: { read: (args) => window("spans", args) },
});
