// The host revalidates every call, gates it on the channel's live connection and
// writer access, and turns writes and follows into confirmed proposals.
// `access` and the intermediate GraphQL steps stay internal: no tool binds them.
import { decimalPattern, defineTools, tool, utf8, z } from "../../packages/sdk/tools";
import { definePlugin, defineSkill } from "../../packages/sdk/index";
import plugin from "./index";

/** Nonblank text without control characters except newlines, as the host checks. */
const text = (max: number, what: string) =>
  utf8(
    z
      .string()
      .min(1)
      // oxlint-disable-next-line no-control-regex -- Rejects control characters like the host.
      .regex(/^(?=[\s\S]*\S)[^\u0000-\u0009\u000B-\u001F\u007F-\u009F]*$/),
    max,
  ).describe(`${what} Nonblank, up to ${max} UTF-8 bytes, only LF allowed among controls.`);

const identifier = z
  .string()
  .regex(new RegExp(`^[A-Z0-9]{1,32}-${decimalPattern("2147483647")}$`))
  .describe(
    "Issue key such as ENG-42: 1–32 uppercase ASCII letters or digits, a hyphen and 1–2147483647 without leading zeros.",
  );

const team = (what: string) =>
  z
    .string()
    .regex(/^[A-Z0-9]{1,32}$/)
    .describe(
      `${what} Team key of 1–32 uppercase ASCII letters or digits such as ENG from linear_list_teams, not the team name.`,
    );

const after = text(
  512,
  "Cursor for the next page. Copy next_cursor from the previous result exactly. Omit for the first page.",
);

const directory = (what: string) =>
  z.strictObject({
    query: text(100, `Optional ${what} filter. Omit to list everything visible.`).optional(),
    after: after.optional(),
  });

const project = (what: string) =>
  text(256, `${what} Exact project name or project ID from linear_list_projects.`);

const value = z.string().min(1).max(512);
const page = { next_cursor: value.nullable() };
const projectRow = z.strictObject({
  id: value,
  name: value,
  status: value,
  teams: z.array(value).max(100),
  more_teams: z.boolean(),
});
const issue = z.strictObject({
  source: value,
  project: value.nullable(),
  identifier: value,
  title: value,
  state: value,
});
const issues = z.array(issue).max(10);
const target = z.strictObject({ project: value.nullable(), issue_id: value, identifier: value });
const READ = ["linear"];
const WRITE = ["linear", "writer"];

const tools = defineTools({
  plugin,
  legacy: {
    linear_issue: "get_issue",
    linear_search_issues: "search_issue_titles",
    linear_comment: "add_comment",
  },
  displayName: "Linear",
  description:
    "Linear teams, projects and issues in the connected workspace, with confirmed drafts for new issues, comments, status changes and follows.",
  instructions:
    "Teams own issues and an issue can have no project. For a key read it with linear_get_issue and never search for it. For open work call linear_list_open_issues directly because an empty project or project list does not mean a team has no open work. Use linear_search_issue_titles only for words in titles. For paging pass next_cursor as after. If ambiguous ask the user one focused question.",
  writeInstructions: [
    "Follow and any offered issue, comment or status tools only draft a proposal. Use them only when the current speaker explicitly asks.",
    "Hoot shows the exact preview and applies it only after the requester confirms in this thread, so never say a draft was applied.",
    "Without those write tools the connection is read-only: say so instead of drafting.",
  ].join(" "),
  tools: [
    tool({
      name: "get_issue",
      operation: "issue",
      output: issue,
      access: "read",
      capabilities: READ,
      description:
        "Read the title, current status and project of one Linear issue by its key, such as ENG-42. Works for issues without a project. For title words use linear_search_issue_titles. To browse open work use linear_list_open_issues.",
      input: z.strictObject({ identifier }),
      example: { identifier: "ENG-42" },
    }),
    tool({
      name: "list_projects",
      operation: "Projects",
      output: z.strictObject({ projects: z.array(projectRow).max(20), ...page }),
      access: "read",
      capabilities: READ,
      description:
        "Find visible Linear projects with IDs, status and team keys, up to 20 per page. Optional name filter. Pass next_cursor as after for more and report partial results. For one exact project use linear_get_project. A project with no issues does not mean its teams have no open work.",
      input: directory("project name substring"),
      example: { query: "Checkout" },
    }),
    tool({
      name: "list_teams",
      operation: "Teams",
      output: z.strictObject({
        teams: z.array(z.strictObject({ id: value, name: value, key: value })).max(30),
        ...page,
      }),
      access: "read",
      capabilities: READ,
      description:
        "Find visible Linear teams and their keys by name or key, up to 30 per page. Use a key to list open issues or draft an issue for a team. Pass next_cursor as after for more. For project names use linear_list_projects.",
      input: directory("team name substring or exact team key"),
      example: { query: "Engineering" },
    }),
    tool({
      name: "get_project",
      operation: "GetProject",
      output: projectRow.extend({ start_date: value.nullable(), target_date: value.nullable() }),
      access: "read",
      capabilities: READ,
      description:
        "Read one Linear project by exact name or discovered ID: status, start and target dates, and team keys. For a partial name list projects first. When several projects match Hoot returns a clarification: ask which one.",
      input: z.strictObject({ project: project("Project to read.") }),
      example: { project: "Checkout" },
    }),
    tool({
      name: "list_open_issues",
      operation: "OpenIssues",
      output: z.strictObject({ issues, ...page }),
      access: "read",
      capabilities: READ,
      description:
        "Browse open Linear issues in triage, backlog, unstarted or started states, up to ten per page, including issues without a project. Needs no project or keyword. Omit team for all visible teams. Pass next_cursor as after to continue. For title words use linear_search_issue_titles.",
      input: z.strictObject({
        team: team("Optional team to list.").optional(),
        after: after.optional(),
      }),
      example: { team: "ENG" },
    }),
    tool({
      name: "search_issue_titles",
      operation: "Search",
      output: z.strictObject({ issues, more: z.boolean() }),
      access: "read",
      capabilities: READ,
      description:
        "Match a substring in Linear issue titles across visible teams, optionally within one project, and return up to ten issues in any state. Descriptions are not searched. For a known key use linear_get_issue. To browse open work use linear_list_open_issues.",
      input: z.strictObject({
        query: text(100, "Title substring only. Use linear_get_issue for a key."),
        project: project("Optional project to search in.").optional(),
      }),
      example: { query: "timeout" },
    }),
    tool({
      name: "create_issue",
      operation: "Create",
      output: issue,
      preview: z.strictObject({
        project: value.nullable(),
        project_name: value.optional(),
        team: value,
        team_id: value,
        handoff_fingerprint: value.optional(),
      }),
      access: "write",
      capabilities: WRITE,
      description:
        "Create a new Linear issue only on explicit request; Hoot applies the channel's confirmation policy. For Paws, first load linear/delegate_to_paws and complete its research and independent review. Set delegate_to_paws only on explicit request and with the exact approved project ID. For ordinary issues omit unknown fields; a team key alone is enough and the description is optional. Ask about ambiguous choices.",
      input: z.strictObject({
        team: team(
          "Team that owns the issue. When omitted, Hoot resolves a sole visible team or asks for a choice.",
        ).optional(),
        project: project("Optional project, only when requested.").optional(),
        delegate_to_paws: z
          .boolean()
          .optional()
          .describe(
            "Explicit request to delegate through the user's personal Linear account; requires approved project ID.",
          ),
        title: text(180, "Short issue title."),
        description: text(1500, "Optional issue description in Markdown.").optional(),
      }),
      example: { team: "ENG", title: "Fix checkout timeout" },
    }),
    tool({
      name: "add_comment",
      operation: "Comment",
      output: issue,
      preview: target,
      access: "write",
      capabilities: WRITE,
      description:
        "Draft a comment on an existing Linear issue for confirmation, only on explicit request. Nothing is posted until the requester confirms in this thread. For a status change use linear_update_status.",
      input: z.strictObject({ identifier, body: text(1500, "Comment text in Markdown.") }),
      example: { identifier: "ENG-42", body: "Ready for review" },
    }),
    tool({
      name: "update_status",
      operation: "Status",
      output: issue,
      preview: target.extend({ state_id: value }),
      access: "write",
      capabilities: WRITE,
      description:
        "Draft a workflow state change for one Linear issue for confirmation, only on explicit request. Use the exact state name from the request and never guess. Nothing changes until the requester confirms.",
      input: z.strictObject({ identifier, status: text(80, "Exact workflow state name.") }),
      example: { identifier: "ENG-42", status: "In Progress" },
    }),
    tool({
      name: "follow_issue",
      operation: "Follow",
      output: target.extend({ state: value, type: value, prs: z.array(value).max(100) }),
      access: "write",
      capabilities: READ,
      description:
        "On explicit request, propose following one Linear issue's state and linked pull requests in this thread for 24 hours. The requester confirms before following starts. For a one-time check use linear_get_issue.",
      input: z.strictObject({ identifier }),
      example: { identifier: "ENG-42" },
    }),
  ],
});

export default definePlugin({
  id: "linear",
  name: "Linear",
  tools,
  skills: [
    defineSkill({
      name: "linear",
      description:
        "Resolve teams, projects and issue keys, browse open work and check for duplicates.",
      instructions: "./SKILL.md",
      tools: [
        "linear_list_teams",
        "linear_list_projects",
        "linear_get_project",
        "linear_list_open_issues",
        "linear_search_issue_titles",
        "linear_get_issue",
      ],
    }),
    defineSkill({
      name: "draft_change",
      description:
        "Prepare a requested issue, comment or status change for requester confirmation.",
      instructions: "./skills/draft-change.md",
      tools: [
        "linear_list_teams",
        "linear_list_projects",
        "linear_search_issue_titles",
        "linear_get_issue",
        "linear_create_issue",
        "linear_add_comment",
        "linear_update_status",
      ],
    }),
    defineSkill({
      name: "delegate_to_paws",
      description:
        "For explicit Paws implementation requests: research, independently review, then file one small Linear issue with the requester’s linked account.",
      instructions: "./skills/delegate-to-paws.md",
      tools: ["linear_create_issue"],
    }),
    defineSkill({
      name: "follow",
      description: "Propose tracking an existing issue in this thread for 24 hours.",
      instructions: "./skills/follow.md",
      tools: ["linear_get_issue", "linear_follow_issue"],
    }),
  ],
});
