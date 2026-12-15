// Model-facing Sentry tools. Build-time only: tools-build.ts turns these
// declarations into the manifest the Rust host reads. Every read runs through
// the handlers in ./index.ts and the host in src/providers/sentry.rs, which
// resolves the approved scope, checks identity and builds links. Constraints
// mirror Action::valid in src/tools.rs. The host checks both on every call.
import { defineTools, tool, z } from "../../packages/sdk/tools";
import plugin from "./index";

const PROJECT = /^[A-Za-z0-9-]{1,64}\/[A-Za-z0-9._-]{1,64}$/;
const ENVIRONMENT = /^[A-Za-z0-9._-]{1,64}$/;

const project = z
  .string()
  .regex(PROJECT)
  .describe(
    "Exact org/project from sentry_list_projects, such as acme/api. Never guess or shorten it.",
  );
const environment = z
  .string()
  .regex(ENVIRONMENT)
  .describe(
    "Exact environment name from sentry_list_environments, such as production. Case matters.",
  );
const scoped = {
  project: project
    .optional()
    .describe(
      "Exact org/project from sentry_list_projects. Required when sentry_project_issues is offered. Omit it in a channel fixed to one project.",
    ),
  environment: environment
    .optional()
    .describe(
      "Exact environment from sentry_list_environments. Required with project when sentry_project_issues is offered. Omit it in a channel fixed to one environment.",
    ),
};
const issueId = z
  .string()
  .regex(/^[1-9][0-9]{0,19}$/)
  .describe(
    "Numeric Sentry issue (group) ID as a decimal string, such as 4512345678. Not a short ID like API-1A3 and not an event ID.",
  );

const read = ["sentry"] as const;

export default defineTools({
  plugin,
  displayName: "Sentry",
  description:
    "Sentry projects, environments, issue summaries, error events, sanitized in-app stack frames and project releases visible to the channel's approved Sentry connection.",
  instructions: [
    "Sentry reads cover only the channel's approved scope.",
    "If sentry_issues is offered, the channel is fixed to one project and environment: call it with minutes only and omit project and environment elsewhere.",
    "If sentry_project_issues is offered, the channel can read every visible project: discover names with sentry_list_projects, resolve the exact environment with sentry_list_environments, then pass project as org/project and environment on each scoped read.",
    "Match the service and deployment in the question, ask when several fit and name the projects you checked.",
    "Issue IDs are numeric groups. Event IDs are 32 hex characters. For a stack trace use the issue_id and event_id pair from the same sentry_search_events row.",
    "Issue lookups cover 1 to 60 minutes, event searches 1 to 1440 and releases up to 43200. Releases apply to the whole project, not one environment.",
    "Titles are generic categories and stacks keep only in-app frames. Five issues are a sample, and an empty window does not prove a healthy service.",
  ].join(" "),
  tools: [
    tool({
      name: "list_projects",
      operation: "projects",
      access: "read",
      capabilities: read,
      description:
        "Discover accessible Sentry projects as org/project names, 25 per page. Use before any scoped read when the project is not already known. Pass next_cursor as after for more and say when the list is partial. Use sentry_list_environments for deployment names.",
      input: z.strictObject({
        query: z
          .string()
          .min(1)
          .max(130)
          .regex(/\S/)
          .optional()
          .describe(
            "Optional case-insensitive substring of org/project, up to 130 characters. Omit to list all.",
          ),
        after: z
          .string()
          .regex(/^[0-9]{1,10}:[0-9]{1,4}$/)
          .optional()
          .describe(
            "Copy next_cursor from the previous page unchanged to continue. Omit for the first page.",
          ),
      }),
      example: { query: "api" },
    }),
    tool({
      name: "list_environments",
      operation: "environments",
      access: "read",
      capabilities: read,
      description:
        "Find the exact environment names for one discovered project before reading its issues or events. Takes no issue filters.",
      input: z.strictObject({ project }),
      example: { project: "acme/api" },
    }),
    tool({
      name: "issues",
      operation: "issues",
      access: "read",
      capabilities: ["sentry_fixed"],
      description:
        "List up to five issues, most recently seen first, for this channel's approved project and environment over the last 1 to 60 minutes. Takes minutes only. Results include issue IDs, generic categories and counts. For individual events use sentry_search_events.",
      input: z.strictObject({
        minutes: z.number().int().min(1).max(60).describe("Look-back window in minutes, 1 to 60."),
      }),
      example: { minutes: 30 },
    }),
    tool({
      name: "project_issues",
      operation: "issues",
      access: "read",
      capabilities: ["sentry_all"],
      description:
        "List up to five issues, most recently seen first, for one discovered project and exact environment over the last 1 to 60 minutes. Discover both names first. For individual events use sentry_search_events.",
      input: z.strictObject({
        project,
        environment,
        minutes: z.number().int().min(1).max(60).describe("Look-back window in minutes, 1 to 60."),
      }),
      example: { project: "acme/api", environment: "production", minutes: 30 },
    }),
    tool({
      name: "issue_details",
      operation: "details",
      access: "read",
      capabilities: read,
      description:
        "Get status, level, first and last seen times and total occurrences for a known numeric issue ID. Search events or list issues first when the ID is unknown.",
      input: z.strictObject({ issue_id: issueId, ...scoped }),
      example: { issue_id: "4512345678" },
    }),
    tool({
      name: "stack_trace",
      operation: "stack",
      access: "read",
      capabilities: read,
      description:
        "Read up to 12 sanitized in-app frames (file, line, function) for one event. Use the issue_id and event_id pair from the same sentry_search_events row, never a short issue key. Variables and source context are never returned.",
      input: z.strictObject({
        issue_id: issueId,
        event_id: z
          .string()
          .regex(/^[0-9a-fA-F]{32}$/)
          .describe("32-character hexadecimal event ID paired with issue_id in one event row."),
        ...scoped,
      }),
      example: { issue_id: "4512345678", event_id: "0123456789abcdef0123456789abcdef" },
    }),
    tool({
      name: "search_events",
      operation: "events",
      access: "read",
      capabilities: read,
      description:
        "Find up to ten recent error events with paired issue and event IDs, error types and releases over 1 to 1440 minutes. Use an empty query for all events. For releases use sentry_releases.",
      input: z.strictObject({
        query: z
          .string()
          .max(100)
          .regex(/^[A-Za-z0-9 ._-]*$/)
          .describe(
            "Plain search words, or an empty string for all events. Letters, digits, spaces, dots, underscores and hyphens, up to 100 characters. No search syntax.",
          ),
        minutes: z
          .number()
          .int()
          .min(1)
          .max(1440)
          .describe("Look-back window in minutes, 1 to 1440."),
        ...scoped,
      }),
      example: { query: "timeout", minutes: 30 },
    }),
    tool({
      name: "releases",
      operation: "releases",
      access: "read",
      capabilities: read,
      description:
        "List up to ten project releases created in the last 1 to 43200 minutes (30 days), newest first. Releases are project-wide and take no environment.",
      input: z.strictObject({
        minutes: z
          .number()
          .int()
          .min(1)
          .max(43200)
          .describe("Look-back window in minutes, 1 to 43200."),
        project: project
          .optional()
          .describe(
            "Exact org/project from sentry_list_projects. Required when sentry_project_issues is offered. Omit it in a channel fixed to one project.",
          ),
      }),
      example: { minutes: 1440 },
    }),
  ],
});
