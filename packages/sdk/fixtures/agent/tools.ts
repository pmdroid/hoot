import { AGENT_LIMITS, STATUSES } from "../../agents";
import { defineTools, tool, z } from "../../tools";
import plugin from "./index";

const projection = z.strictObject({
  status: z.enum(STATUSES),
  summary: z.string().max(AGENT_LIMITS.summary).optional(),
  link: z.string().max(AGENT_LIMITS.link).optional(),
});
const id = z.string().min(1).max(128);

export default defineTools({
  plugin,
  displayName: "Agent fixture",
  description: "Starts and checks billable cloud agent tasks on the configured fixture target.",
  instructions:
    "Use agent_fixture_task_status for questions about an earlier task. Omit task_id for the latest task in this thread.",
  writeInstructions:
    "Start a task only when the requester explicitly asks for one. Pass their request as the prompt without adding secrets. Hoot shows the exact prompt, target and cost notice for confirmation.",
  tools: [
    tool({
      name: "start_task",
      operation: "start",
      access: "write",
      capabilities: ["agents"],
      description:
        "Propose a billable cloud agent task on the configured target. Only on an explicit request. Nothing starts until the requester confirms.",
      input: z.strictObject({
        prompt: z
          .string()
          .max(AGENT_LIMITS.prompt)
          // oxlint-disable-next-line no-control-regex -- Rejects control characters in prompts.
          .regex(/^(?=[\s\S]*\S)[^\u0000-\u0009\u000B-\u001F\u007F-\u009F]*$/)
          .describe("The exact task for the agent, up to 4000 characters. No secrets."),
      }),
      output: projection.extend({ ids: z.strictObject({ task: id, run: id }) }),
      example: { prompt: "Fix the failing checkout test and explain the change." },
    }),
    tool({
      name: "task_status",
      operation: "status",
      access: "read",
      capabilities: ["agents"],
      description:
        "Read the status and summary of a task started from this thread. Omit task_id for the latest one.",
      input: z.strictObject({
        task_id: z
          .string()
          .regex(/^[A-Za-z0-9_-]{1,128}$/)
          .optional()
          .describe("Optional task ID returned by agent_fixture_start_task."),
      }),
      output: projection,
      example: {},
    }),
  ],
});
