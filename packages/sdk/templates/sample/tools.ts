import { definePlugin, defineSkill } from "@pmdroid/hoot";
import { defineTools, tool, z } from "@pmdroid/hoot/tools";
import plugin from "./index.js";

const tools = defineTools({
  plugin,
  displayName: "Sample",
  description: "Measure text length.",
  tools: [
    tool({
      name: "count_words",
      operation: "count",
      access: "read",
      capabilities: ["sample"],
      description: "Count the words in a short text.",
      input: z.strictObject({
        text: z.string().max(500).describe("Text to count, up to 500 characters."),
      }),
      output: z.strictObject({ words: z.number().int().min(0) }),
      example: { text: "One two" },
    }),
  ],
});

export default definePlugin({
  id: "sample",
  name: "Sample",
  tools,
  skills: [
    defineSkill({
      name: "overview",
      description: "Check the length of a draft.",
      instructions: "./SKILL.md",
      tools: ["sample_count_words"],
    }),
  ],
});
