import { definePlugin, defineSkill } from "@pmdroid/hoot";
import { defineTools, tool, utf8, z } from "@pmdroid/hoot/tools";
import plugin from "./index.js";
const repository = z
  .string()
  .regex(/^[A-Za-z0-9][A-Za-z0-9-]{0,38}\/[A-Za-z0-9_][A-Za-z0-9._-]{0,99}$/)
  .describe("Exact GitHub owner/repo, without URL prefix.");
const agent_id = z
  .string()
  .regex(/^bc-[A-Za-z0-9_-]{1,77}$/)
  .describe("Cursor agent ID from launch or list_agents.");
const run_id = z
  .string()
  .regex(/^run-[A-Za-z0-9_-]{1,124}$/)
  .describe("Exact run ID on that agent.");
const prompt = utf8(z.string().min(1), 900).describe(
  "Standalone coding instructions and acceptance checks, without secrets.",
);
const ids = { agent_id: "bc-example", run_id: "run-example" };
const task = {
  identifier: z.string().max(80),
  agent_id: z.string().max(80),
  run_id: z.string().max(128),
  status: z.string().max(48),
  agent_url: z.string().max(128),
};
const read = { access: "read", capabilities: ["inspect"] } as const;
const write = { access: "write", capabilities: ["delegate"] } as const;
const tools = defineTools({
  plugin,
  displayName: "Cursor Cloud Agents",
  description: "Delegate coding work on GitHub repositories and track Cursor runs.",
  instructions:
    "Use Cursor only for explicit coding delegation. For delegated CI fixes, propose start_task as soon as the repository and failure location are known. Skip repository listing and source searches. Report the agent and run IDs. Never claim a PR exists without a verified result.",
  tools: [
    tool({
      ...read,
      name: "list_models",
      operation: "models",
      description: "List Cursor Cloud Agent model IDs if a specific model is requested.",
      input: z.strictObject({}),
      example: {},
      output: z.strictObject({ models: z.array(z.string().max(128)).max(80) }),
    }),
    tool({
      ...read,
      name: "list_repositories",
      operation: "repositories",
      description:
        "Discover repositories. Optional owner/repo filter runs before the 100-row cap. A miss cannot establish denial. Skip this lookup for a known launch target.",
      input: z.strictObject({ repository: repository.optional() }),
      example: {},
      output: z.strictObject({
        repositories: z.array(z.string().max(180)).max(100),
        more: z.boolean(),
      }),
    }),
    tool({
      ...read,
      name: "list_agents",
      operation: "agents",
      description:
        "List 20 recent shared agents and their latest run IDs. Use run_status for actual execution state.",
      input: z.strictObject({
        cursor: z
          .string()
          .min(1)
          .max(256)
          .optional()
          .describe("Opaque next_cursor from the prior page."),
      }),
      example: {},
      output: z.strictObject({
        agents: z
          .array(
            z.strictObject({
              agent_id: task.agent_id,
              name: z.string().max(100),
              latest_run_id: task.run_id.nullable(),
            }),
          )
          .max(20),
        next_cursor: z.string().max(256).nullable(),
      }),
    }),
    tool({
      ...write,
      name: "start_task",
      operation: "launch",
      description:
        "Start a billable Cursor Cloud Agent in a new branch with automatic PR creation. For explicit CI fixes pass the known repo, failing job and file:line directly. Cursor checks access and reads the code.",
      input: z.strictObject({
        repository,
        prompt,
        ref: z
          .string()
          .regex(/^[a-zA-Z0-9_][a-zA-Z0-9_./-]{0,99}$/)
          .optional()
          .describe("Starting branch or full commit SHA. Omit for repository default."),
        model: z
          .string()
          .regex(/^[A-Za-z0-9_.-]{1,80}$/)
          .optional()
          .describe("Explicit model ID from list_models. Otherwise omit."),
      }),
      example: {
        repository: "example/docs",
        prompt: "Add setup instructions and run the docs tests.",
      },
      output: z.strictObject(task),
    }),
    tool({
      ...read,
      name: "run_status",
      operation: "status",
      description:
        "Read the exact run status, final reply and current agent branches and pull requests. Branches may include work from earlier runs.",
      input: z.strictObject({ agent_id, run_id }),
      example: ids,
      output: z.strictObject({
        ...task,
        result: z.string().max(4000),
        truncated: z.boolean(),
        branches: z
          .array(
            z.strictObject({
              repository: z.string().max(200),
              branch: z.string().max(200).nullable(),
              pr_url: z.string().max(512).nullable(),
            }),
          )
          .max(10),
      }),
    }),
    tool({
      ...write,
      name: "follow_up",
      operation: "followup",
      description:
        "Start a billable follow-up on an existing idle Cursor agent with its prior context.",
      input: z.strictObject({ agent_id, prompt }),
      example: { agent_id: ids.agent_id, prompt: "Also add troubleshooting steps." },
      output: z.strictObject(task),
    }),
    tool({
      ...write,
      name: "cancel_run",
      operation: "cancel",
      description:
        "Cancel the specific active Cursor run on explicit request. Cancellation is terminal and does not undo pushed changes.",
      input: z.strictObject({ agent_id, run_id }),
      example: ids,
      output: z.strictObject({
        agent_id: task.agent_id,
        run_id: task.run_id,
        cancelled: z.boolean(),
      }),
    }),
  ],
});
export default definePlugin({
  id: "cursor",
  name: "Cursor Cloud Agents",
  tools,
  skills: [
    defineSkill({
      name: "overview",
      instructions: "./SKILL.md",
      description: "Launch and track work in Cursor Cloud Agents.",
      tools: [
        "cursor_list_models",
        "cursor_list_repositories",
        "cursor_list_agents",
        "cursor_start_task",
        "cursor_run_status",
        "cursor_follow_up",
        "cursor_cancel_run",
      ],
    }),
  ],
});
