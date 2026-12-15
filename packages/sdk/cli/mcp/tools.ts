import { definePlugin, defineSkill } from "@pmdroid/hoot";
import { defineTools, tool, z } from "@pmdroid/hoot/tools";
import plugin from "./index.js";

const tools = defineTools({
  plugin,
  displayName: "sample MCP",
  description: "Inspect the configured MCP server.",
  instructions: "Report only returned names and mention incomplete coverage when more is true.",
  tools: [
    tool({
      name: "list",
      operation: "list",
      access: "read",
      capabilities: ["sample"],
      description: "List up to twenty tools advertised by the configured sample MCP gateway.",
      input: z.strictObject({}),
      example: {},
      output: z.strictObject({ names: z.array(z.string().max(128)).max(20), more: z.boolean() }),
    }),
  ],
});
export default definePlugin({
  id: "sample",
  name: "sample MCP",
  tools,
  skills: [
    defineSkill({
      name: "overview",
      description: "List available MCP tool names.",
      instructions: "./SKILL.md",
      tools: ["sample_list"],
    }),
  ],
});
