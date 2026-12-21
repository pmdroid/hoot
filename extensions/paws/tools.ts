import { definePlugin, defineSkill } from "@pmdroid/hoot";
import { decimalPattern, defineTools, tool, utf8, z } from "@pmdroid/hoot/tools";
import plugin, { statuses } from "./index.js";

const identifier = z
  .string()
  .regex(new RegExp(`^[A-Z][A-Z0-9_]{0,31}-${decimalPattern("2147483647")}$`))
  .describe("Exact Linear issue key such as DEMO-41.");
const issue = z.strictObject({
  identifier: z.string().max(43),
  status: z.enum(statuses),
  url: z.string().max(169).nullable(),
});
// Keep even quote-heavy, non-ASCII briefs small enough for Hoot's exact Slack
// confirmation. The wire endpoint independently validates its own limits.
const line = (limit: number) =>
  utf8(
    z
      .string()
      .min(1)
      // oxlint-disable-next-line no-control-regex -- Allow LF for Markdown, never other controls.
      .regex(/^(?=[\s\S]*\S)[^\u0000-\u0009\u000B-\u001F\u007F-\u009F]*$/),
    limit,
  );

const tools = defineTools({
  plugin,
  displayName: "Paws",
  description: "Delegate implementation to Paws and read its current issue status.",
  instructions:
    "Start work only on explicit request. Research and independently review one bounded, testable change before filing; if review is unavailable, report the blocker without filing. Keep meaningful progress visible in the request thread. Include current and expected behavior and a concrete acceptance check. Propose slices before filing oversized work. Never include private thread history or secrets. Hoot uses the requester’s personal authorization and channel approval policy. Delegated is not running, completion is not merge, and only report an observed status. After an uncertain start, reconcile in Paws instead of retrying.",
  tools: [
    tool({
      name: "issue_status",
      operation: "status",
      access: "read",
      capabilities: ["inspect"],
      description: "Read the latest Paws status of a known Linear issue key, such as DEMO-41.",
      input: z.strictObject({ identifier }),
      example: { identifier: "DEMO-41" },
      output: issue,
    }),
    tool({
      name: "start_work",
      operation: "create",
      access: "write",
      capabilities: ["delegate"],
      description:
        "Create a new Linear issue in this channel's connected Paws project and delegate it for implementation. Hoot uses the requester’s linked account and channel approval policy.",
      input: z.strictObject({
        title: line(100).describe("Short implementation title, at most 100 UTF-8 bytes."),
        description: line(480).describe(
          "One bounded change: current and expected behavior, verified technical context if known, and a concrete acceptance check. At most 480 UTF-8 bytes.",
        ),
      }),
      example: {
        title: "Show the empty search state",
        description: "In `src/search/results.tsx`, a successful search with zero hits renders a blank panel. Show 'No results' for zero hits only; leave loading and error states unchanged. Add a UI regression test for an empty response.",
      },
      output: issue,
    }),
  ],
});

export default definePlugin({
  id: "paws",
  name: "Paws",
  tools,
  skills: [
    defineSkill({
      name: "implementation",
      description: "Start and track explicitly requested implementation work in Paws.",
      instructions: "./SKILL.md",
      tools: ["paws_issue_status", "paws_start_work"],
    }),
  ],
});
