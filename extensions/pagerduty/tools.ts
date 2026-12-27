import { definePlugin, defineSkill } from "@pmdroid/hoot";
import { defineTools, tool, z } from "@pmdroid/hoot/tools";
import plugin from "./index.js";

const read = { access: "read", capabilities: ["inspect"] } as const;
const id = z.string().regex(/^[A-Z0-9]{5,32}$/);
const instant = z.string().regex(/^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$/);
const offset = z
  .number()
  .int()
  .min(0)
  .max(9990)
  .optional()
  .describe("Copy next_offset from the previous page, keeping the same time filters.");
const label = z.string().max(120).nullable();
const incident = z.strictObject({
  id: z.string().max(32),
  number: z.number().int().min(1),
  title: z.string().max(180),
  title_truncated: z.boolean(),
  status: z.enum(["triggered", "acknowledged", "resolved"]),
  urgency: label,
  service: label,
  policy_id: z.string().max(32).nullable(),
  created_at: z.string().max(64),
  updated_at: label,
});
const paging = { more: z.boolean(), next_offset: z.number().int().nullable() };
const tools = defineTools({
  plugin,
  displayName: "PagerDuty",
  description: "Read incidents and on-call rotations from PagerDuty.",
  instructions:
    "Match coverage to the exact escalation policy. Use next_offset for more results. A resolved incident alone cannot establish recovery.",
  tools: [
    tool({
      ...read,
      name: "list_incidents",
      operation: "incidents",
      description:
        "List recent PagerDuty incidents newest first, including resolved incidents. Use UTC timestamps to narrow a handoff window.",
      input: z.strictObject({
        since: instant.optional().describe("Window start in UTC, e.g. 2026-10-09T10:00:00Z."),
        until: instant.optional().describe("Window end in UTC, e.g. 2026-10-09T12:00:00Z."),
        offset,
      }),
      example: {},
      output: z.strictObject({ ...paging, incidents: z.array(incident).max(10) }),
    }),
    tool({
      ...read,
      name: "get_incident",
      operation: "incident",
      description: "Read the current state and escalation policy of one PagerDuty incident.",
      input: z.strictObject({
        incident_id: id.describe(
          "PagerDuty incident ID from the list or incident URL, e.g. PABC123. Do not use a numeric incident number.",
        ),
      }),
      example: { incident_id: "PABC123" },
      output: incident,
    }),
    tool({
      ...read,
      name: "list_oncalls",
      operation: "oncalls",
      description:
        "Look up PagerDuty responders by escalation policy and level now or at a specific time.",
      input: z.strictObject({
        at: instant
          .optional()
          .describe("Optional UTC instant, e.g. 2026-10-09T10:00:00Z. Omit for current coverage."),
        offset,
      }),
      example: {},
      output: z.strictObject({
        ...paging,
        oncalls: z
          .array(
            z.strictObject({
              policy_id: z.string().max(32),
              policy: label,
              level: z.number().int().min(1),
              responder: label,
              schedule: label,
              start: label,
              end: label,
            }),
          )
          .max(10),
      }),
    }),
  ],
});
export default definePlugin({
  id: "pagerduty",
  name: "PagerDuty",
  tools,
  skills: [
    defineSkill({
      name: "triage",
      instructions: "./SKILL.md",
      description: "Verify an incident and identify its escalation policy.",
      tools: ["pagerduty_list_incidents", "pagerduty_get_incident"],
    }),
    defineSkill({
      name: "coverage",
      instructions: "./skills/coverage.md",
      description: "Check PagerDuty rotations for an on-call handoff.",
      tools: ["pagerduty_list_oncalls"],
    }),
  ],
});
