import { coverageSchema, historicalTool } from "../window-schema";
import { decimalPattern, defineTools, tool, utf8, z } from "../../packages/sdk/tools";
import { definePlugin, defineSkill } from "../../packages/sdk/index";
import plugin, { VERSION } from "./index";

const PROJECT = /^[A-Za-z0-9-]{1,64}\/[A-Za-z0-9._-]{1,64}$/;
const ENVIRONMENT = /^[A-Za-z0-9._-]{1,64}$/;

const project = z
  .string()
  .regex(PROJECT)
  .describe(
    "Exact org/project from sentry_list_projects, such as acme/api. Each part is 1–64 ASCII letters, digits or hyphens. The project also allows dots and underscores.",
  );
const environment = z
  .string()
  .regex(ENVIRONMENT)
  .describe(
    "Exact environment name from sentry_list_environments, such as production. Case matters. Use 1–64 ASCII letters, digits, dots, underscores or hyphens.",
  );
const scoped = {
  project: project
    .optional()
    .describe(
      "Exact org/project from sentry_list_projects. Required in an all-project channel. Omit it in a channel fixed to one project.",
    ),
  environment: environment
    .optional()
    .describe(
      "Exact environment from sentry_list_environments. Required with project in an all-project channel. Omit it in a channel fixed to one environment.",
    ),
};
const issueId = z
  .string()
  .regex(new RegExp(`^${decimalPattern("18446744073709551615")}$`))
  .describe(
    "Numeric Sentry issue (group) ID as a decimal string from 1 to 18446744073709551615 without leading zeros, such as 4512345678. Not a short ID like API-1A3 and not an event ID.",
  );

const read = ["sentry"] as const;

const short = z.string().max(130);
const optional = short.nullable();
const range = { from: short, to: short };
const identity = { id: short, count: short };
const version = z
  .string()
  .regex(VERSION)
  .describe(
    "Exact Sentry version, 1–200 characters. No slashes, backslashes, controls or dot segments.",
  );
const releaseInput = z.strictObject({ project: scoped.project, version });
const deploy = z.strictObject({ environment: short, finished: optional });
const outputs = {
  list_projects: z.strictObject({ projects: z.array(short).max(25), next_cursor: optional }),
  list_environments: z.strictObject({ project: short, environments: z.array(short).max(1000) }),
  list_issues: z.strictObject({
    ...range,
    minutes: z.number().int(),
    source: short,
    issues: z
      .array(z.strictObject({ ...identity, title: short, citation: z.string().max(512) }))
      .max(5),
  }),
  list_project_issues: z.strictObject({
    ...range,
    project: short,
    environment: short,
    issues: z.array(z.strictObject({ ...identity, category: short })).max(5),
  }),
  get_issue: z.strictObject({
    issue: short,
    category: short,
    level: optional,
    status: optional,
    first_release: z.string().max(200).nullable(),
    last_release: z.string().max(200).nullable(),
    first_seen: optional,
    last_seen: optional,
    count: optional,
  }),
  get_stack_trace: z.strictObject({
    event: short,
    in_app_frames: z
      .array(z.strictObject({ file: short, line: z.number().int().nullable(), function: short }))
      .max(12),
  }),
  search_events: z.strictObject({
    coverage: coverageSchema,
    project: short,
    source: short,
    environment: short,
    events: z
      .array(
        z.strictObject({
          event_id: optional,
          issue_id: optional,
          timestamp: optional,
          type: short,
          release: short,
        }),
      )
      .max(10),
  }),
  list_releases: z.strictObject({
    coverage: coverageSchema,
    project: short,
    source: short,
    project_releases: z
      .array(z.strictObject({ version: z.string().max(400).nullable(), created: short }))
      .max(10),
  }),
};
const [events, releases] = [
  tool({
    name: "search_events",
    output: outputs.search_events,
    operation: "events",
    access: "read",
    capabilities: read,
    description:
      "Find up to ten error events with paired issue and event IDs, error types and releases over 1 to 1440 minutes. Use an empty query for all events. For releases use sentry_list_releases.",
    input: z.strictObject({
      query: z
        .string()
        .max(100)
        .regex(/^[A-Za-z0-9 ._-]*$/)
        .describe(
          "Plain search words, or an empty string for all events. ASCII letters, digits, spaces, dots, underscores and hyphens, up to 100 characters. No search syntax.",
        ),
      minutes: z
        .number()
        .int()
        .min(1)
        .max(1440)
        .describe("Look-back ending now in minutes, 1 to 1440."),
      ...scoped,
    }),
    example: { query: "timeout", minutes: 30 },
  }),
  tool({
    name: "list_releases",
    output: outputs.list_releases,
    operation: "releases",
    access: "read",
    capabilities: read,
    description:
      "List up to ten project releases created within the last 1 to 43200 minutes. Releases are project-wide and take no environment.",
    input: z.strictObject({
      minutes: z
        .number()
        .int()
        .min(1)
        .max(43200)
        .describe("Look-back ending now in minutes, 1 to 43200."),
      project: project
        .optional()
        .describe(
          "Exact org/project from sentry_list_projects. Required in an all-project channel. Omit it in a channel fixed to one project.",
        ),
    }),
    example: { minutes: 1440 },
  }),
] as const;
const tools = defineTools({
  plugin,
  legacy: {
    sentry_issues: "list_issues",
    sentry_project_issues: "list_project_issues",
    sentry_issue_details: "get_issue",
    sentry_stack_trace: "get_stack_trace",
    sentry_releases: "list_releases",
  },
  displayName: "Sentry",
  description:
    "Sentry projects, environments, issue summaries, error events, sanitized in-app stack frames and project releases visible to the channel's approved Sentry connection.",
  instructions:
    "For all-project reads resolve org/project via sentry_list_projects and environment via sentry_list_environments. Omit both in fixed scope. Issue lists cover 1 to 60 minutes. Event IDs are 32 hex characters paired with numeric issue IDs. Releases apply to the whole project. For past alerts use sentry_search_events_range and sentry_list_releases_range with start and end in the original event offset. Never substitute recent issues.",
  tools: [
    tool({
      name: "list_projects",
      output: outputs.list_projects,
      operation: "projects",
      access: "read",
      capabilities: read,
      description:
        "Discover accessible Sentry projects as org/project names, 25 per page. Use before any scoped read when the project is not already known. Pass next_cursor as after for more and say when the list is partial. Use sentry_list_environments for deployment names.",
      input: z.strictObject({
        query: utf8(
          z
            .string()
            .min(1)
            // oxlint-disable-next-line no-control-regex -- Match the host text predicate.
            .regex(/^(?=[\s\S]*\S)[^\u0000-\u0009\u000B-\u001F\u007F-\u009F]*$/),
          130,
        )
          .optional()
          .describe(
            "Optional case-insensitive substring of org/project, nonblank, up to 130 UTF-8 bytes. Only LF allowed among controls. Omit to list all.",
          ),
        after: z
          .string()
          .regex(/^[0-9]{1,10}:[0-9]{1,4}$/)
          .optional()
          .describe(
            "Use 1–10 digits, a colon and 1–4 digits. Copy next_cursor from the previous page unchanged to continue. Omit for the first page.",
          ),
      }),
      example: { query: "api" },
    }),
    tool({
      name: "list_environments",
      output: outputs.list_environments,
      operation: "environments",
      access: "read",
      capabilities: read,
      description:
        "Find the exact environment names for one discovered project before reading its issues or events. Takes no issue filters.",
      input: z.strictObject({ project }),
      example: { project: "acme/api" },
    }),
    tool({
      name: "list_issues",
      minutesCommand: true,
      output: outputs.list_issues,
      operation: "issues",
      access: "read",
      capabilities: ["sentry_fixed"],
      description:
        "List up to five issues, most recently seen first, for this channel's approved project and environment over the last 1 to 60 minutes. Takes minutes only. Results include issue IDs, generic categories and counts. For individual events use sentry_search_events.",
      input: z.strictObject({
        minutes: z
          .number()
          .int()
          .min(1)
          .max(60)
          .describe("Look-back ending now in minutes, 1 to 60."),
      }),
      example: { minutes: 30 },
    }),
    tool({
      name: "list_project_issues",
      output: outputs.list_project_issues,
      operation: "issues",
      access: "read",
      capabilities: ["sentry_all"],
      description:
        "List up to five issues, most recently seen first, for one discovered project and exact environment over the last 1 to 60 minutes. Discover both names first. For individual events use sentry_search_events.",
      input: z.strictObject({
        project,
        environment,
        minutes: z
          .number()
          .int()
          .min(1)
          .max(60)
          .describe("Look-back ending now in minutes, 1 to 60."),
      }),
      example: { project: "acme/api", environment: "production", minutes: 30 },
    }),
    tool({
      name: "get_issue",
      output: outputs.get_issue,
      operation: "details",
      access: "read",
      capabilities: read,
      description:
        "Get status, level, first and last releases, first and last seen times and total occurrences for a known numeric issue ID. Search events or list issues first when the ID is unknown.",
      input: z.strictObject({ issue_id: issueId, ...scoped }),
      example: { issue_id: "4512345678" },
    }),
    tool({
      name: "get_stack_trace",
      output: outputs.get_stack_trace,
      operation: "stack",
      access: "read",
      capabilities: read,
      description:
        "Read up to 12 sanitized in-app frames (file, line, function) for one event. Use the issue_id and event_id pair from the same sentry_search_events row or sentry_search_events_range row, never a short issue key. Variables and source context are never returned.",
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
      name: "get_release",
      operation: "release",
      access: "read",
      capabilities: read,
      description:
        "Read a project release's commit, repository, dates and last visible deploy. If the revision is unknown, never infer it from timing.",
      input: releaseInput,
      example: { version: "api@1.2.3" },
      output: z.strictObject({
        version: z.string().max(200),
        created: optional,
        released: optional,
        last_commit: z.strictObject({ sha: short, repository: z.string().max(201) }).nullable(),
        revision_unknown: z.boolean(),
        last_deploy: deploy.nullable(),
        commit_count: z.number().int().nullable(),
        first_event: optional,
        last_event: optional,
      }),
    }),
    tool({
      name: "list_deploys",
      operation: "deploys",
      access: "read",
      capabilities: read,
      description:
        "Read up to ten deployments for a verified project release, restricted to the approved environment when fixed. Check finished against event time.",
      input: releaseInput,
      example: { version: "api@1.2.3" },
      output: z.strictObject({
        deploys: z.array(deploy.extend({ started: optional })).max(10),
        deployment_unknown: z.boolean(),
      }),
    }),
    events,
    releases,
    historicalTool(
      events,
      "Find up to ten historical errors for the original deployment over at most 24 hours. Return event and issue IDs, event times, releases and coverage. Use an empty query for all errors.",
    ),
    historicalTool(
      releases,
      "Find project releases by creation time over at most 30 days. Checks up to 100 records and returns up to ten. Omit environment. Creation does not establish deployment.",
      releases.output,
      43200,
    ),
  ],
});

export default definePlugin({
  id: "sentry",
  name: "Sentry",
  tools,
  skills: [
    defineSkill({
      name: "sentry",
      description:
        "Investigate a specific error group, event, release or in-app stack within the approved scope.",
      instructions: "./SKILL.md",
      tools: [
        "sentry_list_projects",
        "sentry_list_environments",
        "sentry_get_release",
        "sentry_list_deploys",
        "sentry_get_issue",
        "sentry_search_events",
        "sentry_get_stack_trace",
        "sentry_list_releases",
        "sentry_list_releases_range",
        "sentry_search_events_range",
      ],
    }),
    defineSkill({
      name: "fixed",
      description: "Check recent issues or historical events and releases in the fixed project.",
      instructions: "./skills/fixed.md",
      tools: ["sentry_list_issues", "sentry_list_releases_range", "sentry_search_events_range"],
    }),
    defineSkill({
      name: "by_project",
      description:
        "Discover a project and environment and check recent issues or historical events and releases in an all-project channel.",
      instructions: "./skills/by-project.md",
      tools: [
        "sentry_list_projects",
        "sentry_list_environments",
        "sentry_list_project_issues",
        "sentry_list_releases_range",
        "sentry_search_events_range",
      ],
    }),
  ],
});
