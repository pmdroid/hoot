import { defineTools, tool, z } from "../../tools";
import plugin from "./index";

const project = z.string().min(1).max(32).describe("Approved project.");
const id = z.string().min(1).max(200).describe("Item identifier.");

export default defineTools({
  plugin,
  displayName: "HTTP fixture",
  description: "Project items from the controlled HTTP service.",
  tools: [
    tool({
      name: "items",
      operation: "items",
      access: "read",
      capabilities: ["items"],
      description: "List open items in an approved project.",
      input: z.strictObject({ project }),
      output: z.strictObject({ items: z.array(z.strictObject({ id })).max(5) }),
      example: { project: "p1" },
    }),
    tool({
      name: "detail",
      operation: "detail",
      access: "read",
      capabilities: ["items"],
      description: "Read an item returned by the project list.",
      input: z.strictObject({ project, id }),
      output: z.strictObject({ title: z.string().max(200) }),
      example: { project: "p1", id: "a1" },
    }),
    tool({
      name: "choose_team",
      operation: "chooseTeam",
      access: "read",
      capabilities: ["items"],
      description: "Ask which verified Queue team to use.",
      input: z.strictObject({ project }),
      output: z.strictObject({
        clarification: z.string().min(1).max(200),
        choices: z
          .array(z.strictObject({ label: z.string().min(1).max(75), value: project }))
          .max(25),
      }),
      example: { project: "p1" },
    }),
    tool({
      name: "create",
      operation: "create",
      access: "write",
      capabilities: ["create"],
      description: "Draft a new item for requester confirmation.",
      input: z.strictObject({ project, title: z.string().min(1).max(200).describe("Item title.") }),
      output: z.strictObject({ id }),
      example: { project: "p1", title: "Review" },
    }),
  ],
});
