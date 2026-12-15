import { definePlugin, defineSkill } from "@pmdroid/hoot";
import { defineTools, tool, z } from "@pmdroid/hoot/tools";
import plugin from "./index.js";
const tools = defineTools({
  plugin,
  displayName: "Sample",
  description: "Inspect the current queue.",
  instructions: "Report the current counts and flag missing data.",
  tools: (["items", "alerts"] as const).map((operation) =>
    tool({
      name: operation,
      operation,
      access: "read",
      capabilities: ["sample"],
      description: "Count current " + operation + ".",
      input: z.strictObject({}),
      example: {},
      output: z.strictObject({ count: z.number().int().min(0) }),
    }),
  ),
});
export default definePlugin({
  id: "sample",
  name: "Sample",
  tools,
  skills: [
    defineSkill({
      name: "overview",
      description: "Summarize queue health.",
      instructions: "./SKILL.md",
      tools: ["sample_items", "sample_alerts"],
    }),
    defineSkill({
      name: "backlog",
      description: "Check the queue length.",
      instructions: "./skills/backlog.md",
      tools: ["sample_items"],
    }),
    defineSkill({
      name: "triage",
      description: "Check outstanding alerts.",
      instructions: "./skills/triage.md",
      tools: ["sample_alerts"],
    }),
  ],
});
